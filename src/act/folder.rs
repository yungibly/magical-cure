//! Deleting folders, and looking into them first.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Why `folder` could not be deleted completely, if we can tell. Half a folder
/// is worse than a whole one, so ask before starting.
pub fn obstacle(folder: &Path) -> Option<String> {
    if let Some(mount) = mounts_in(folder).first() {
        return Some(format!("another disk is attached at {}", mount.display()));
    }
    // SAFETY: always succeeds, touches no memory.
    let me = unsafe { libc::geteuid() };
    if me == 0 {
        return None;
    }
    let mut foreign = None;
    let walked = each_folder(folder, &mut |dir| {
        let about = fs::symlink_metadata(dir)?;
        if about.uid() == me {
            // We can delete everything in a folder of our own, whoever made it.
            // If it is closed, it is opened while deleting.
            return Ok(about.permissions().mode() & 0o500 == 0o500);
        }
        let empty = fs::read_dir(dir).is_ok_and(|mut d| d.next().is_none());
        if !empty && !writable(dir) && foreign.is_none() {
            foreign = Some(dir.to_owned());
        }
        Ok(foreign.is_none())
    });
    if let Some(dir) = foreign {
        return Some(format!("{} belongs to another user", within(folder, &dir)));
    }
    let (dir, e) = walked.err()?;
    Some(format!("{} cannot be read: {e}", within(folder, &dir)))
}

/// Every `.git` below `folder` except its own. Fails if there is a folder it
/// cannot look into.
pub fn nested_git(folder: &Path) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    each_folder(folder, &mut |dir| {
        let git = dir.join(".git");
        if dir != folder && fs::symlink_metadata(&git).is_ok() {
            found.push(git);
        }
        Ok(dir.file_name().is_none_or(|n| n != ".git"))
    })
    .map_err(|(dir, e)| format!("{} cannot be read: {e}", within(folder, &dir)))?;
    Ok(found)
}

/// Why the repository `name` cannot go, and what to do about it.
pub fn has_work(name: &Path) -> String {
    format!("{} is a git repository with work that may be only there. Push it or move it elsewhere", name.display())
}

/// The time as the kernel writes it down for files, which is some milliseconds
/// behind that of `SystemTime::now`.
pub fn clock() -> Duration {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: writes to the struct, which outlives the call. Cannot fail.
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME_COARSE, &mut time) };
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

/// Has anything in `folder` been written, made or renamed since? Leaves out the
/// folders in `skip`.
pub fn is_any_written(folder: &Path, since: Duration, skip: &[PathBuf]) -> Result<bool, String> {
    let mut any = false;
    each_folder(folder, &mut |dir| {
        if any || skip.iter().any(|s| s == dir) {
            return Ok(false);
        }
        for entry in fs::read_dir(dir)? {
            any |= is_written(&entry?.path(), since);
        }
        Ok(true)
    })
    .map_err(|(dir, e)| format!("{} cannot be read: {e}", within(folder, &dir)))?;
    Ok(any)
}

pub fn is_written(file: &Path, since: Duration) -> bool {
    // Unlike the time of the last change, nobody can set this one back.
    let when = |about: fs::Metadata| Duration::new(about.ctime().max(0) as u64, about.ctime_nsec() as u32);
    fs::symlink_metadata(file).is_ok_and(|about| when(about) >= since)
}

/// Delete a folder and all that is in it. Never follows a link. Read-only
/// folders (as in Go's module cache) are made writable first.
pub fn delete(folder: &Path) -> io::Result<()> {
    let mut tries = 0;
    loop {
        tries += 1;
        let error = match fs::remove_dir_all(folder) {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        match error.kind() {
            io::ErrorKind::NotFound if fs::symlink_metadata(folder).is_err() => return Ok(()),
            _ if tries == 3 => return Err(error),
            io::ErrorKind::PermissionDenied => open_up(folder),
            // Something was still being written; it is gone or done by now.
            io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound => {}
            _ => return Err(error),
        }
    }
}

/// Make every folder in here one that we can empty. Best effort.
fn open_up(folder: &Path) {
    let _ = each_folder(folder, &mut |dir| {
        let mode = fs::symlink_metadata(dir)?.permissions().mode();
        if mode & 0o700 != 0o700 {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(mode | 0o700));
        }
        Ok(true)
    });
}

/// Call `visit` for `top` and each folder below it, parents first. Links are
/// not folders. If `visit` says false, what is inside is left out.
fn each_folder(
    top: &Path,
    visit: &mut dyn FnMut(&Path) -> io::Result<bool>,
) -> Result<(), (PathBuf, io::Error)> {
    let mut todo = vec![top.to_owned()];
    while let Some(dir) = todo.pop() {
        let mut look = || -> io::Result<()> {
            if !visit(&dir)? {
                return Ok(());
            }
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    todo.push(entry.path());
                }
            }
            Ok(())
        };
        if let Err(e) = look() {
            // Deleted while we were looking: nothing to see, nothing to report.
            if e.kind() != io::ErrorKind::NotFound || dir == top {
                return Err((dir, e));
            }
        }
    }
    Ok(())
}

fn writable(dir: &Path) -> bool {
    let Ok(name) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else { return false };
    // SAFETY: `name` is a valid C string that outlives the call.
    let answer = unsafe {
        libc::faccessat(libc::AT_FDCWD, name.as_ptr(), libc::W_OK | libc::X_OK, libc::AT_EACCESS)
    };
    answer == 0
}

/// Where something else is mounted in `folder`, or on it. Deleting would go
/// right through into it.
fn mounts_in(folder: &Path) -> Vec<PathBuf> {
    let list = fs::read("/proc/self/mountinfo").unwrap_or_default();
    list.split(|b| *b == b'\n')
        .filter_map(|line| line.split(|b| *b == b' ').nth(4))
        .map(unescape)
        .filter(|mount| mount.starts_with(folder))
        .collect()
}

/// The kernel writes a space as `\040`, and so on.
fn unescape(name: &[u8]) -> PathBuf {
    let mut out = Vec::with_capacity(name.len());
    let mut rest = name;
    while let Some((&first, tail)) = rest.split_first() {
        let code = (first == b'\\' && tail.len() >= 3)
            .then(|| std::str::from_utf8(&tail[..3]).ok().and_then(|t| u8::from_str_radix(t, 8).ok()))
            .flatten();
        out.push(code.unwrap_or(first));
        rest = if code.is_some() { &tail[3..] } else { tail };
    }
    PathBuf::from(OsString::from_vec(out))
}

/// `path` as it is called from inside `folder`.
pub fn within(folder: &Path, path: &Path) -> String {
    match path.strip_prefix(folder) {
        Ok(rest) if !rest.as_os_str().is_empty() => rest.display().to_string(),
        _ => path.display().to_string(),
    }
}

/// Wait until everything written to the disk that holds `path` is really there.
/// One call covers git's objects and refs as well as our own copies.
pub fn flush(path: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let disk = fs::File::open(path)?;
    // SAFETY: the descriptor is open for as long as `disk` lives.
    match unsafe { libc::syncfs(disk.as_raw_fd()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}
