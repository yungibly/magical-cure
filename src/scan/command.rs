//! Runs git so that it reads and nothing else: no lock files, no network, no
//! prompts, no pager, no programs from the repo's settings except filters (it
//! cannot compare files without), and never for longer than we are willing to
//! wait.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// No single question to git should take longer than this, even in a huge
/// checkout that is not in the cache yet.
const LONGEST: Duration = Duration::from_secs(20);

/// cure may itself have been started by git (a hook, an alias), which tells its
/// children which repo and index they are about. Not ours: only variables that say
/// where git finds its settings and its programs stay.
pub fn forget_caller(command: &mut Command) {
    const STAY: [&str; 5] =
        ["GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM", "GIT_CONFIG_NOSYSTEM", "GIT_EXEC_PATH", "GIT_PAGER"];
    for (name, _) in std::env::vars_os() {
        if name.as_bytes().starts_with(b"GIT_") && !STAY.iter().any(|stays| name == *stays) {
            command.env_remove(name);
        }
    }
}

/// A place to run git in.
#[derive(Clone, Debug)]
pub struct Git {
    dir: PathBuf,
    options: Vec<OsString>,
    env: Vec<(&'static str, OsString)>,
    /// Everything has to be answered by then.
    until: Instant,
}

/// Why git gave no answer, in words for the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trouble(pub String);

impl Trouble {
    pub fn too_slow() -> Self {
        Trouble("git took too long to answer".into())
    }
}

pub type Answer<T> = Result<T, Trouble>;

impl Git {
    /// In a checkout. Looks at this folder only, never at a repo further up.
    pub fn checkout(dir: &Path, scratch: &Scratch, until: Instant) -> Self {
        let mut git = Git::plain(dir, until);
        if let Some(parent) = dir.parent() {
            git.env.push(("GIT_CEILING_DIRECTORIES", parent.into()));
        }
        // To compare a large file, git-lfs stores a copy of it: not in the repo, please.
        git.option("-c").option(joined("lfs.storage=", &scratch.path.join("lfs")));
        git
    }

    /// In another checkout, with the same patience.
    pub fn elsewhere(&self, dir: &Path, scratch: &Scratch) -> Self {
        Git::checkout(dir, scratch, self.until)
    }

    /// In a git dir, for questions about refs and the list of worktrees.
    pub fn git_dir(dir: &Path, until: Instant) -> Self {
        let mut git = Git::plain(dir, until);
        git.option(joined("--git-dir=", dir));
        git
    }

    fn plain(dir: &Path, until: Instant) -> Self {
        let mut git = Git {
            dir: dir.to_path_buf(),
            options: vec![],
            env: vec![
                ("GIT_OPTIONAL_LOCKS", "0".into()),
                ("GIT_TERMINAL_PROMPT", "0".into()),
                ("GIT_NO_LAZY_FETCH", "1".into()),
                ("LC_ALL", "C".into()),
            ],
            until,
        };
        git.option("--no-pager");
        for setting in ["core.fsmonitor=false", "core.hooksPath=/dev/null", "submodule.recurse=false"] {
            git.option("-c").option(setting);
        }
        git
    }

    fn option(&mut self, option: impl Into<OsString>) -> &mut Self {
        self.options.push(option.into());
        self
    }

    pub fn env(mut self, name: &'static str, value: impl Into<OsString>) -> Self {
        self.env.push((name, value.into()));
        self
    }

    pub fn is_late(&self) -> bool {
        Instant::now() >= self.until
    }

    /// What git printed, if it succeeded.
    pub fn read<S: AsRef<OsStr>>(&self, args: impl IntoIterator<Item = S>) -> Answer<Vec<u8>> {
        self.ask(args, b"")
    }

    /// Like `read`, with something to read on its standard input.
    pub fn ask<S: AsRef<OsStr>>(&self, args: impl IntoIterator<Item = S>, input: &[u8]) -> Answer<Vec<u8>> {
        self.run(args, input, &[0])
    }

    /// Like `ask`, for a command that also ends with another of the codes in `fine`.
    pub fn run<S: AsRef<OsStr>>(&self, args: impl IntoIterator<Item = S>, input: &[u8], fine: &[i32]) -> Answer<Vec<u8>> {
        let until = self.until.min(Instant::now() + LONGEST);
        if Instant::now() >= until {
            return Err(Trouble::too_slow());
        }
        let mut command = Command::new("git");
        command.current_dir(&self.dir).args(&self.options).args(args);
        forget_caller(&mut command);
        command.envs(self.env.iter().map(|(k, v)| (k, v)));
        command.stdin(match input {
            b"" => Stdio::null(),
            _ => Stdio::from(in_memory(input).map_err(|e| Trouble(format!("git could not be asked: {e}")))?),
        });
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        // Its own group, so that its helpers can be stopped with it.
        command.process_group(0);
        let mut child = command.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound if self.dir.is_dir() => Trouble("git is not installed".into()),
            std::io::ErrorKind::NotFound => Trouble("its folder is gone".into()),
            _ => Trouble(format!("git could not be started: {e}")),
        })?;
        match listen(&mut child, until) {
            Some((code, out, _)) if fine.contains(&code) => Ok(out),
            Some((.., err)) => Err(complaint(&err)),
            None => {
                // SAFETY: a plain signal to the group we made for this child, which
                // has not been waited for, so the number cannot belong to anyone else.
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                // On a dead network drive even this can take forever.
                std::thread::spawn(move || child.wait());
                Err(Trouble::too_slow())
            }
        }
    }
}

/// Read both outputs to their end and wait for the exit. None if time ran out.
fn listen(child: &mut Child, until: Instant) -> Option<(i32, Vec<u8>, Vec<u8>)> {
    let pipes = [child.stdout.take().map(OwnedFd::from), child.stderr.take().map(OwnedFd::from)];
    let mut pipes = pipes.map(|pipe| (pipe.map(File::from), vec![]));
    let mut buffer = vec![0u8; 64 * 1024];
    while pipes.iter().any(|(pipe, _)| pipe.is_some()) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        let mut waiting = [0, 1].map(|i| libc::pollfd {
            fd: pipes[i].0.as_ref().map_or(-1, |p| p.as_raw_fd()),
            events: libc::POLLIN,
            revents: 0,
        });
        // SAFETY: the array lives through the call and its length is given.
        unsafe { libc::poll(waiting.as_mut_ptr(), 2, left.as_millis().clamp(1, 1000) as i32) };
        for (ready, (pipe, text)) in waiting.iter().zip(&mut pipes) {
            if ready.revents == 0 {
                continue;
            }
            match pipe.as_mut().map(|p| p.read(&mut buffer)) {
                Some(Ok(n)) if n > 0 => text.extend_from_slice(&buffer[..n]),
                Some(Err(e)) if e.kind() == std::io::ErrorKind::Interrupted => {}
                _ => *pipe = None,
            }
        }
    }
    let mut nap = Duration::from_micros(50);
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            let [(_, out), (_, err)] = pipes;
            // Ended by a signal counts as a failure like any other.
            return Some((status.code().unwrap_or(-1), out, err));
        }
        if Instant::now() >= until {
            return None;
        }
        std::thread::sleep(nap);
        nap = (nap * 2).min(Duration::from_millis(5));
    }
}

/// A file that exists only in memory (or an unlinked private temp file elsewhere).
/// Unlike a pipe it takes any amount before git starts to read.
fn in_memory(content: &[u8]) -> std::io::Result<File> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::FromRawFd;
        // SAFETY: the name is a C string; the descriptor is checked and has no other owner.
        let mut file = unsafe {
            let fd = libc::memfd_create(c"cure".as_ptr(), libc::MFD_CLOEXEC);
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            File::from_raw_fd(fd)
        };
        file.write_all(content)?;
        file.seek(SeekFrom::Start(0))?;
        Ok(file)
    }
    #[cfg(not(target_os = "linux"))]
    {
        unlinked_temp(content)
    }
}

#[cfg(any(not(target_os = "linux"), test))]
fn unlinked_temp(content: &[u8]) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir();
    let mut tries = 0;
    let mut file = loop {
        tries += 1;
        let name = format!(".cure-in-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let path = dir.join(name);
        match std::fs::OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&path) {
            Ok(file) => {
                if let Err(e) = std::fs::remove_file(&path) {
                    drop(file);
                    let _ = std::fs::remove_file(&path);
                    return Err(e);
                }
                break file;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tries < 64 => continue,
            Err(e) => return Err(e),
        }
    };
    file.write_all(content)?;
    file.seek(SeekFrom::Start(0))?;
    Ok(file)
}

/// A folder of our own that disappears with us.
pub struct Scratch {
    pub path: PathBuf,
}

impl Scratch {
    pub fn new() -> Answer<Self> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        static SWEEP: std::sync::Once = std::sync::Once::new();
        SWEEP.call_once(|| sweep(&std::env::temp_dir()));
        let mut problem = String::new();
        // A few tries: a cure that crashed may have left one with our number.
        for _ in 0..20 {
            let name = format!("cure-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
            let path = std::env::temp_dir().join(name);
            match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Scratch { path }),
                Err(e) => problem = e.to_string(),
            }
        }
        Err(Trouble(format!("no room to work in {}: {problem}", std::env::temp_dir().display())))
    }
}

/// Remove what a cure left behind that was closed in the middle of looking: only
/// folders with our kind of name, of the same user, over an hour old, whose
/// process is gone.
pub(super) fn sweep(temp: &Path) {
    for entry in std::fs::read_dir(temp).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let numbers = name.to_str().and_then(|n| n.strip_prefix("cure-")).and_then(|n| n.split_once('-'));
        let Some((Ok(pid), Ok(_))) = numbers.map(|(pid, n)| (pid.parse::<u32>(), n.parse::<u64>())) else {
            continue;
        };
        // Of the link itself, if it is one.
        let Ok(about) = entry.metadata() else {
            continue;
        };
        let is_old = about.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age.as_secs() > 3600);
        // SAFETY: a plain question that cannot fail.
        let is_ours = about.is_dir() && about.uid() == unsafe { libc::geteuid() };
        if is_ours && is_old && !pid_exists(pid) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn pid_exists(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new("/proc").join(pid.to_string()).exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        kill_exists(pid)
    }
}

#[cfg(any(not(target_os = "linux"), test))]
fn kill_exists(pid: u32) -> bool {
    libc::pid_t::try_from(pid).is_ok_and(|p| {
        p > 0 && {
            // SAFETY: signal 0 checks existence without sending a signal.
            let r = unsafe { libc::kill(p, 0) };
            r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        }
    })
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn complaint(err: &[u8]) -> Trouble {
    let text = String::from_utf8_lossy(err);
    let line = text
        .lines()
        .find(|l| l.starts_with("fatal: ") || l.starts_with("error: "))
        .or(text.lines().next())
        .unwrap_or("it failed without saying why");
    let line = line.trim_start_matches("fatal: ").trim_start_matches("error: ");
    Trouble(format!("git says: {}", line.trim_end_matches('.')))
}

fn joined(option: &str, path: &Path) -> OsString {
    OsString::from_vec([option.as_bytes(), path.as_os_str().as_bytes()].concat())
}

/// Major and minor. (0, 0) if there is no git.
pub fn version() -> (u32, u32) {
    static VERSION: OnceLock<(u32, u32)> = OnceLock::new();
    *VERSION.get_or_init(|| {
        let git = Git::plain(Path::new("/"), Instant::now() + LONGEST);
        let text = git.read(["version"]).unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        let mut numbers = text.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok());
        (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlinked_temp_reads_back_written_bytes() {
        let mut file = unlinked_temp(b"hello\0world").unwrap();
        let mut got = Vec::new();
        file.read_to_end(&mut got).unwrap();
        assert_eq!(got, b"hello\0world");
    }

    #[test]
    fn kill_exists_checks_pid_safely() {
        assert!(!kill_exists(0));
        assert!(!kill_exists(4_294_967_290));
        assert!(kill_exists(std::process::id()));
    }
}
