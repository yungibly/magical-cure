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
    match mount_in(folder) {
        Ok(Some(mount)) => return Some(format!("another disk is attached at {}", mount.display())),
        Err(why) => return Some(why),
        Ok(None) => {}
    }
    let top_dev = match fs::symlink_metadata(folder) {
        Ok(about) => about.dev(),
        Err(e) => return Some(format!("{} cannot be read: {e}", folder.display())),
    };
    if let Some(parent) = folder.parent() {
        let parent = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
        match fs::symlink_metadata(parent) {
            Ok(parent_about) if parent_about.dev() != top_dev => {
                return Some(format!("another disk is attached at {}", folder.display()));
            }
            Ok(_) => {}
            Err(e) => return Some(format!("{} cannot be read: {e}", parent.display())),
        }
    }
    // SAFETY: always succeeds, touches no memory.
    let me = unsafe { libc::geteuid() };
    let mut attached = None;
    let mut foreign = None;
    let walked = each_folder(folder, &mut |dir| {
        if attached.is_some() {
            return Ok(false);
        }
        let about = fs::symlink_metadata(dir)?;
        if about.dev() != top_dev {
            attached = Some(dir.to_owned());
            return Ok(false);
        }
        if me == 0 {
            return Ok(true);
        }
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
    attached
        .map(|dir| format!("another disk is attached at {}", dir.display()))
        .or_else(|| foreign.map(|dir| format!("{} belongs to another user", within(folder, &dir))))
        .or(walked.err())
}

/// The folder of every repository below `folder`, except its own. Fails if there
/// is a folder it cannot look into.
pub fn nested_repos(folder: &Path) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    each_folder(folder, &mut |dir| {
        if dir != folder && fs::symlink_metadata(dir.join(".git")).is_ok() {
            found.push(dir.to_owned());
        }
        Ok(dir.file_name().is_none_or(|n| n != ".git"))
    })?;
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
    #[cfg(target_os = "linux")]
    let id = libc::CLOCK_REALTIME_COARSE;
    #[cfg(not(target_os = "linux"))]
    let id = libc::CLOCK_REALTIME;
    // SAFETY: writes to the struct, which outlives the call. Cannot fail.
    unsafe { libc::clock_gettime(id, &mut time) };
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
    })?;
    Ok(any)
}

pub fn is_written(file: &Path, since: Duration) -> bool {
    // Unlike the time of the last change, nobody can set this one back.
    let when = |about: fs::Metadata| Duration::new(about.ctime().max(0) as u64, about.ctime_nsec() as u32);
    fs::symlink_metadata(file).is_ok_and(|about| when(about) >= since)
}

/// Delete a folder and all that is in it. Never follows a link, and never
/// crosses onto another mounted filesystem. Read-only folders (as in Go's
/// module cache) are made writable first.
pub fn delete(folder: &Path) -> io::Result<()> {
    let mut tries = 0;
    loop {
        tries += 1;
        let error = match delete_once(folder) {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        match error.kind() {
            io::ErrorKind::NotFound if fs::symlink_metadata(folder).is_err() => return Ok(()),
            _ if tries == 3 => return Err(error),
            // Something was still being written; it is gone or done by now.
            io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound => {}
            _ => return Err(error),
        }
    }
}

fn delete_once(folder: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(folder) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let top_dev = meta.dev();
    if let Some(parent) = folder.parent() {
        let parent = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
        if fs::symlink_metadata(parent)?.dev() != top_dev {
            return Err(io::Error::other(format!("another disk is attached at {}", folder.display())));
        }
    }
    if !meta.is_dir() {
        return if_there(fs::remove_file(folder));
    }
    delete_tree(folder, top_dev)
}

fn delete_tree(top: &Path, top_dev: u64) -> io::Result<()> {
    // Post-order traversal: `(dir_path, children_listed)`.
    let mut stack: Vec<(PathBuf, bool)> = vec![(top.to_path_buf(), false)];
    while let Some((dir, listed)) = stack.pop() {
        if listed {
            remove_dir_checked(&dir, top, top_dev)?;
            continue;
        }
        let entries = match read_dir_checked(&dir, top_dev) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        stack.push((dir.clone(), true));
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            let child = entry.path();
            let meta = match fs::symlink_metadata(&child) {
                Ok(meta) => meta,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if meta.dev() != top_dev {
                return Err(io::Error::other(format!("another disk is attached at {}", child.display())));
            }
            if meta.is_dir() {
                stack.push((child, false));
            } else {
                remove_file_checked(&dir, &child, top_dev)?;
            }
        }
    }
    Ok(())
}

fn read_dir_checked(dir: &Path, top_dev: u64) -> io::Result<fs::ReadDir> {
    match fs::read_dir(dir) {
        Ok(entries) => Ok(entries),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied && make_writable(dir, top_dev) => {
            fs::read_dir(dir)
        }
        Err(e) => Err(e),
    }
}

fn remove_file_checked(parent: &Path, child: &Path, top_dev: u64) -> io::Result<()> {
    match fs::remove_file(child) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied && make_writable(parent, top_dev) => {
            if_there(fs::remove_file(child))
        }
        Err(e) => Err(e),
    }
}

fn remove_dir_checked(dir: &Path, top: &Path, top_dev: u64) -> io::Result<()> {
    match fs::remove_dir(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied && dir != top => {
            if dir.parent().is_some_and(|p| make_writable(p, top_dev)) {
                if_there(fs::remove_dir(dir))
            } else {
                Err(e)
            }
        }
        Err(e) => Err(e),
    }
}

/// Grant owner rwx on a real directory on the same filesystem so we can empty it.
fn make_writable(dir: &Path, top_dev: u64) -> bool {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return false;
    };
    if !meta.is_dir() || meta.dev() != top_dev {
        return false;
    }
    let mode = meta.permissions().mode();
    if mode & 0o700 == 0o700 {
        return false;
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(mode | 0o700)).is_ok()
}

/// Nothing there is as good as done.
pub fn if_there<T>(done: io::Result<T>) -> io::Result<()> {
    match done {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Call `visit` for `top` and each folder below it, parents first. Links are
/// not folders. If `visit` says false, what is inside is left out. An error says
/// which one could not be read.
fn each_folder(top: &Path, visit: &mut dyn FnMut(&Path) -> io::Result<bool>) -> Result<(), String> {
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
                return Err(format!("{} cannot be read: {e}", within(top, &dir)));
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
/// right through into it. Fails closed if mounts cannot be read.
#[cfg(target_os = "linux")]
fn mount_in(folder: &Path) -> Result<Option<PathBuf>, String> {
    let folder = crate::scan::canonical(folder);
    let list = fs::read("/proc/self/mountinfo")
        .map_err(|e| format!("attached disks cannot be checked: {e}"))?;
    Ok(list
        .split(|b| *b == b'\n')
        .filter_map(|line| line.split(|b| *b == b' ').nth(4))
        .map(unescape)
        .find(|mount| mount.starts_with(&folder)))
}

#[cfg(target_os = "macos")]
fn mount_in(folder: &Path) -> Result<Option<PathBuf>, String> {
    let folder = crate::scan::canonical(folder);
    Ok(find_mount(&folder, mounted_paths()?))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn mount_in(_folder: &Path) -> Result<Option<PathBuf>, String> {
    Ok(None)
}

#[cfg(target_os = "macos")]
fn mounted_paths() -> Result<Vec<(PathBuf, bool)>, String> {
    // SAFETY: null buffer asks for the current count of mounted filesystems.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if count < 0 {
        return Err(format!("attached disks cannot be checked: {}", io::Error::last_os_error()));
    }
    if count == 0 {
        return Err("attached disks cannot be checked: no mounts reported".into());
    }
    let mut cap = (count as usize).saturating_add(16);
    for _ in 0..8 {
        let mut buf: Vec<libc::statfs> = (0..cap).map(|_| unsafe { std::mem::zeroed() }).collect();
        let bytes = libc::c_int::try_from(cap.saturating_mul(std::mem::size_of::<libc::statfs>()))
            .map_err(|_| "attached disks cannot be checked: too many mounts".to_owned())?;
        // SAFETY: `buf` holds `cap` entries (`bytes` bytes) and outlives the call.
        let got = unsafe { libc::getfsstat(buf.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
        if got < 0 {
            return Err(format!("attached disks cannot be checked: {}", io::Error::last_os_error()));
        }
        if got == 0 {
            return Err("attached disks cannot be checked: no mounts reported".into());
        }
        let got = got as usize;
        if got < cap {
            buf.truncate(got);
            return Ok(buf
                .iter()
                .map(|entry| {
                    let raw = c_bytes(&entry.f_mntonname);
                    let path = PathBuf::from(OsString::from_vec(raw));
                    let local = entry.f_flags & (libc::MNT_LOCAL as u32) != 0;
                    (path, local)
                })
                .collect());
        }
        cap = cap.saturating_mul(2);
    }
    Err("attached disks cannot be checked: mount list kept growing".into())
}

#[cfg(any(target_os = "macos", test))]
fn c_bytes(buf: &[libc::c_char]) -> Vec<u8> {
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    #[allow(clippy::unnecessary_cast)]
    buf[..len].iter().map(|&b| b as u8).collect()
}

#[cfg(any(target_os = "macos", test))]
fn normalize_macos_path(path: &Path) -> PathBuf {
    let stripped = match path.strip_prefix("/System/Volumes/Data") {
        Ok(rest) if !rest.as_os_str().is_empty() => Path::new("/").join(rest),
        _ => path.to_path_buf(),
    };
    if let Ok(rest) = stripped.strip_prefix("/") {
        if rest.starts_with("tmp") || rest.starts_with("var") || rest.starts_with("etc") {
            return Path::new("/private").join(rest);
        }
    }
    stripped
}

#[cfg(any(target_os = "macos", test))]
fn find_mount(folder: &Path, mounts: impl IntoIterator<Item = (PathBuf, bool)>) -> Option<PathBuf> {
    let norm_folder = normalize_macos_path(folder);
    let folder_id = fs::symlink_metadata(folder).ok().map(|m| (m.dev(), m.ino()));
    for (raw, is_local) in mounts {
        let norm_mount = normalize_macos_path(&raw);
        if raw.starts_with(folder) || norm_mount.starts_with(&norm_folder) {
            return Some(norm_mount);
        }
        if is_local {
            let real = crate::scan::canonical(&raw);
            let norm_real = normalize_macos_path(&real);
            if real.starts_with(folder) || norm_real.starts_with(&norm_folder) {
                return Some(norm_real);
            }
            if let Some(target_id) = folder_id {
                if raw
                    .ancestors()
                    .any(|a| fs::symlink_metadata(a).is_ok_and(|m| (m.dev(), m.ino()) == target_id))
                {
                    return Some(norm_mount);
                }
            }
        }
    }
    None
}

/// The kernel writes a space as `\040`, and so on.
#[cfg(any(target_os = "linux", test))]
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

/// Flush one open file or directory to durable storage.
pub fn sync_file(file: &fs::File) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        let fd = file.as_raw_fd();
        // SAFETY: the descriptor is open for as long as `file` lives.
        if unsafe { libc::fcntl(fd, libc::F_FULLFSYNC) } == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(libc::ENOTTY | libc::ENOTSUP | libc::EINVAL)) {
            // SAFETY: the descriptor is open for as long as `file` lives.
            match unsafe { libc::fsync(fd) } {
                0 => Ok(()),
                _ => Err(io::Error::last_os_error()),
            }
        } else {
            Err(err)
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        file.sync_all()
    }
}

/// Flush a directory's metadata and entries to durable storage.
pub fn sync_dir(path: &Path) -> io::Result<()> {
    sync_file(&fs::File::open(path)?)
}

/// Wait until everything written to the disk that holds `path` is really there.
/// One call covers git's objects and refs as well as our own copies.
pub fn flush(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let disk = fs::File::open(path)?;
        // SAFETY: the descriptor is open for as long as `disk` lives.
        match unsafe { libc::syncfs(disk.as_raw_fd()) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        // SAFETY: schedules dirty buffers for writeback; cannot fail.
        unsafe { libc::sync() };
        sync_file(&fs::File::open(path)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_mount_matching_handles_data_volume_and_private_links() {
        let folder = Path::new("/Users/me/shop/wt");
        // Root and data volumes contain `folder`, so they are not inside or on it.
        let parent_only = [
            (PathBuf::from("/"), true),
            (PathBuf::from("/System/Volumes/Data"), true),
            (PathBuf::from("/System/Volumes/Data/Users/me"), true),
            (PathBuf::from("/Volumes/External"), true),
        ];
        assert_eq!(find_mount(folder, parent_only), None);

        // Mounted inside `folder` under `/System/Volumes/Data`.
        let inside = [(PathBuf::from("/System/Volumes/Data/Users/me/shop/wt/disk"), false)];
        assert_eq!(find_mount(folder, inside), Some(PathBuf::from("/Users/me/shop/wt/disk")));

        // Mounted directly on `folder`.
        let on = [(PathBuf::from("/System/Volumes/Data/Users/me/shop/wt"), false)];
        assert_eq!(find_mount(folder, on), Some(PathBuf::from("/Users/me/shop/wt")));

        // Folder itself under `/System/Volumes/Data` matches mount without that prefix.
        let data_folder = Path::new("/System/Volumes/Data/Users/me/shop/wt");
        let plain_mount = [(PathBuf::from("/Users/me/shop/wt/disk"), false)];
        assert_eq!(find_mount(data_folder, plain_mount), Some(PathBuf::from("/Users/me/shop/wt/disk")));

        // `/tmp/...` mount matches canonical `/private/tmp/...` folder and vice versa.
        let tmp_folder = Path::new("/private/tmp/wt");
        let tmp_mount = [(PathBuf::from("/tmp/wt/mnt"), false)];
        assert_eq!(find_mount(tmp_folder, tmp_mount), Some(PathBuf::from("/private/tmp/wt/mnt")));
        let short_tmp_folder = Path::new("/tmp/wt");
        let data_private_mount = [(PathBuf::from("/System/Volumes/Data/private/tmp/wt/mnt"), false)];
        assert_eq!(
            find_mount(short_tmp_folder, data_private_mount),
            Some(PathBuf::from("/private/tmp/wt/mnt"))
        );

        // Sibling prefix does not match.
        let sibling = [(PathBuf::from("/Users/me/shop/wt2"), false)];
        assert_eq!(find_mount(folder, sibling), None);
    }

    #[test]
    fn bounded_c_bytes_handles_nul_and_full_buffers() {
        let nul_term: [libc::c_char; 5] = [b'a' as _, b'p' as _, b'f' as _, b's' as _, 0];
        assert_eq!(c_bytes(&nul_term), b"apfs");
        let full: [libc::c_char; 4] = [b'a' as _, b'p' as _, b'f' as _, b's' as _];
        assert_eq!(c_bytes(&full), b"apfs");
    }

    #[test]
    fn unescapes_octal_mount_paths() {
        assert_eq!(unescape(br"/mnt/my\040disk"), PathBuf::from("/mnt/my disk"));
    }

    #[test]
    fn delete_handles_missing_files_symlinks_and_nested_read_only_dirs() {
        let base = std::env::temp_dir().join(format!("cure-folder-del-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        // Nonexistent path succeeds.
        delete(&base.join("missing")).unwrap();

        // Single regular file succeeds.
        let single = base.join("file.txt");
        fs::write(&single, "hi").unwrap();
        delete(&single).unwrap();
        assert!(!single.exists());

        // Symlink to a directory is unlinked without touching its target.
        let keep = base.join("keep");
        fs::create_dir_all(&keep).unwrap();
        fs::write(keep.join("precious"), "stay").unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&keep, &link).unwrap();
        delete(&link).unwrap();
        assert!(fs::symlink_metadata(&link).is_err());
        assert_eq!(fs::read_to_string(keep.join("precious")).unwrap(), "stay");

        // Local `(dev, ino)` match in `find_mount` detects a mount on an existing directory.
        let sub = keep.join("sub");
        fs::create_dir_all(&sub).unwrap();
        assert_eq!(find_mount(&keep, [(sub.clone(), true)]), Some(normalize_macos_path(&sub)));

        // Nested read-only directory tree is removed cleanly.
        let tree = base.join("tree");
        fs::create_dir_all(tree.join("a/b")).unwrap();
        fs::write(tree.join("a/b/f"), "x").unwrap();
        fs::set_permissions(tree.join("a/b/f"), fs::Permissions::from_mode(0o444)).unwrap();
        fs::set_permissions(tree.join("a/b"), fs::Permissions::from_mode(0o555)).unwrap();
        fs::set_permissions(tree.join("a"), fs::Permissions::from_mode(0o000)).unwrap();
        delete(&tree).unwrap();
        assert!(!tree.exists());

        delete(&base).unwrap();
        assert!(!base.exists());
    }
}
