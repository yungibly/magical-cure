//! The commands from outside, on a real repo in a folder of its own.

use serde_json::Value;
use std::cell::RefCell;
use std::net::{TcpListener, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The real python3 binary and its `PYTHONHOME`, so changing `argv[0]` or
/// running with a cleared environment works even when `/usr/bin/python3` is an
/// `xcrun` shim or Homebrew's `bin/python3` is a `pythonw` framework stub that
/// re-execs and overwrites `argv[0]`.
fn python() -> &'static (String, String) {
    static PYTHON: OnceLock<(String, String)> = OnceLock::new();
    PYTHON.get_or_init(|| {
        #[cfg(target_os = "macos")]
        const PROBE: &str = "import ctypes, os, sys
b = ctypes.create_string_buffer(4096)
n = ctypes.c_uint32(len(b))
f = ctypes.CDLL(None)._NSGetExecutablePath
f.argtypes = [ctypes.c_char_p, ctypes.POINTER(ctypes.c_uint32)]
f.restype = ctypes.c_int
p = os.fsdecode(b.value) if f(b, ctypes.byref(n)) == 0 else sys.executable
print(os.path.realpath(p))
print(sys.base_prefix)";
        #[cfg(not(target_os = "macos"))]
        const PROBE: &str = "import os, sys; print(os.path.realpath(sys.executable)); print(sys.base_prefix)";
        let out = Command::new("python3").args(["-c", PROBE]).output().unwrap();
        assert!(out.status.success(), "python3: {}", String::from_utf8_lossy(&out.stderr));
        let text = String::from_utf8(out.stdout).unwrap();
        let mut lines = text.lines();
        (lines.next().unwrap().to_owned(), lines.next().unwrap().to_owned())
    })
}

struct Home(PathBuf, RefCell<Vec<u32>>);

impl Home {
    /// `shop` with four worktrees: `done` is merged, `open` has a commit of its
    /// own, `draft` an unsaved file, `gone` no folder.
    fn new(name: &str) -> Home {
        let home = std::env::temp_dir().join(format!("cure-commands-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("shop")).unwrap();
        let home = Home(home.canonicalize().unwrap(), RefCell::new(Vec::new()));
        let shop = home.0.join("shop");
        home.git(&shop, &["init", "-b", "main"]);
        std::fs::write(shop.join(".gitignore"), ".claude\n").unwrap();
        home.commit(&shop, "readme");
        for name in ["done", "open", "draft", "gone"] {
            let (branch, path) = (format!("claude/{name}"), home.worktree(name));
            home.git(&shop, &["worktree", "add", "-b", &branch, path.to_str().unwrap()]);
            home.commit(&path, name);
            if name != "open" {
                home.git(&shop, &["merge", "--no-ff", "-m", "merge", &branch]);
            }
        }
        std::fs::write(home.worktree("draft").join("notes.txt"), "keep me").unwrap();
        std::fs::remove_dir_all(home.worktree("gone")).unwrap();
        home
    }

    fn track(&self, pid: u32) {
        self.1.borrow_mut().push(pid);
    }

    fn untrack(&self, pid: u32) {
        self.1.borrow_mut().retain(|&p| p != pid);
    }

    fn worktree(&self, name: &str) -> PathBuf {
        self.0.join("shop/.claude/worktrees").join(name)
    }

    fn env(&self, command: &mut Command) {
        command
            .env("HOME", &self.0)
            .env("XDG_STATE_HOME", self.0.join("state"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        for who in ["AUTHOR", "COMMITTER"] {
            command.env(format!("GIT_{who}_NAME"), "t").env(format!("GIT_{who}_EMAIL"), "t@example.test");
        }
    }

    fn git(&self, folder: &Path, args: &[&str]) -> String {
        let mut git = Command::new("git");
        self.env(git.current_dir(folder).args(args));
        let out = git.output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    fn commit(&self, folder: &Path, name: &str) {
        std::fs::write(folder.join(name), name).unwrap();
        self.git(folder, &["add", "-A"]);
        self.git(folder, &["commit", "-m", name]);
    }

    /// Exit code and everything it said. Always limited to the repo, so that it
    /// cannot touch anything else on this machine.
    fn cure(&self, args: &[&str]) -> (i32, String) {
        let mut cure = Command::new(env!("CARGO_BIN_EXE_cure"));
        self.env(cure.current_dir(&self.0).args(args));
        let out = cure.output().unwrap();
        let said = [out.stdout, out.stderr].concat();
        (out.status.code().unwrap(), String::from_utf8(said).unwrap())
    }

    /// `can-go: done`, sorted.
    fn list(&self) -> Vec<String> {
        let (code, text) = self.cure(&["ls", "--json", "shop"]);
        assert_eq!(code, 0, "{text}");
        let rows: Vec<Value> = serde_json::from_str(&text).unwrap();
        let text = |v: &Value, key: &str| v[key].as_str().unwrap().to_string();
        let mut rows: Vec<String> = rows
            .iter()
            .filter(|r| r["kind"] == "worktree")
            .map(|r| format!("{}: {}, {}", text(r, "group"), text(r, "name"), text(r, "reason")))
            .collect();
        rows.sort();
        rows
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        // What a failed test has left running in there.
        for &pid in self.1.borrow().iter() {
            if let Ok(raw) = libc::pid_t::try_from(pid) {
                if raw > 1 && is_our_worker(pid, &self.0) {
                    // SAFETY: confirmed to be a worker started by this test.
                    unsafe { libc::kill(raw, libc::SIGKILL) };
                }
            }
        }
        #[cfg(target_os = "linux")]
        for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else { continue };
            if std::fs::read_link(entry.path().join("cwd")).is_ok_and(|c| c.starts_with(&self.0)) {
                // SAFETY: a process that this test started, in a folder of its own.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn is_our_worker(pid: u32, home: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/cwd")).is_ok_and(|c| c.starts_with(home))
            && std::fs::read(format!("/proc/{pid}/cmdline"))
                .is_ok_and(|cmd| String::from_utf8_lossy(&cmd).contains("worker"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = home;
        Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "command="])
            .output()
            .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("worker.py"))
    }
}

/// Ensures a spawned child is killed and reaped if a test panics, and never
/// signals an already-reaped PID.
struct Guard(Option<Child>);

impl Guard {
    fn new(child: Child) -> Self {
        Guard(Some(child))
    }

    fn id(&self) -> u32 {
        self.0.as_ref().unwrap().id()
    }

    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        let Some(child) = self.0.as_mut() else {
            return Ok(None);
        };
        let status = child.try_wait()?;
        if status.is_some() {
            self.0 = None;
        }
        Ok(status)
    }

    fn wait(mut self) -> std::io::Result<std::process::ExitStatus> {
        self.0.take().unwrap().wait()
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// `python3 -m http.server` on a port of its own.
struct Server {
    port: u16,
    child: RefCell<Child>,
}

impl Server {
    fn new(folder: &Path) -> Server {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (exe, py_home) = python();
        let mut python = Command::new(exe);
        python.env("PYTHONHOME", py_home).args(["-m", "http.server", "--bind", "127.0.0.1", &port.to_string()]);
        let child = python.current_dir(folder).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(Instant::now() < end, "it does not listen");
            std::thread::sleep(Duration::from_millis(10));
        }
        Server { port, child: child.into() }
    }

    fn runs(&self) -> bool {
        self.child.borrow_mut().try_wait().unwrap().is_none()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let mut child = self.child.borrow_mut();
        let _ = child.kill().and_then(|()| child.wait());
    }
}

#[test]
fn sweep_takes_what_can_go_and_undo_brings_it_back() {
    let home = Home::new("sweep");
    let before = home.list();
    assert_eq!(
        before,
        [
            "can-go: done, merged",
            "can-go: gone, folder is gone",
            "in-progress: draft, merged, but 1 unsaved file",
            "in-progress: open, 1 commit",
        ]
    );
    let refs = || home.git(&home.0.join("shop"), &["for-each-ref", "refs/heads"]);
    let branches = refs();

    let (code, said) = home.cure(&["sweep", "shop", "-n"]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("delete  branch claude/done") && said.contains("Nothing was done."), "{said}");
    let (code, said) = home.cure(&["sweep", "shop"]);
    assert_eq!(code, 2, "{said}");
    assert!(said.contains("Add -y"), "{said}");
    assert_eq!((home.list(), refs()), (before.clone(), branches.clone()));

    let (code, said) = home.cure(&["sweep", "shop", "-y"]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("cleared done\n") && said.contains("`cure undo` brings them back."), "{said}");
    assert_eq!(home.list(), before[2..]);
    assert!(!home.worktree("done").exists());
    assert!(!refs().contains("claude/done"));
    assert_eq!(home.cure(&["sweep", "shop", "-y"]).0, 0);

    let (code, said) = home.cure(&["undo"]);
    assert_eq!(code, 0, "{said}");
    assert_eq!(refs(), branches);
    assert!(home.worktree("done").join("done").exists());
}

/// It is found only when the sizes are.
#[test]
fn a_sweep_that_finds_another_repo_inside_has_nothing_to_do() {
    let home = Home::new("inside");
    home.git(&home.0.join("shop"), &["worktree", "prune"]);
    std::fs::write(home.0.join("shop/.git/info/exclude"), "node_modules\n").unwrap();
    let fork = home.worktree("done").join("node_modules/fork");
    std::fs::create_dir_all(&fork).unwrap();
    home.git(&fork, &["init", "-b", "main"]);
    home.commit(&fork, "patch");
    let (code, said) = home.cure(&["sweep", "shop", "-y"]);
    assert!(code == 0 && !said.contains("Nothing was done"), "{code} {said}");
    assert!(fork.join("patch").exists());
}

#[test]
fn a_home_folder_that_is_a_repo() {
    let home = Home::new("home");
    std::fs::write(home.0.join(".gitignore"), "/shop\n/state\n").unwrap();
    home.git(&home.0, &["init", "-b", "main"]);
    home.git(&home.0, &["add", ".gitignore"]);
    home.git(&home.0, &["commit", "-m", "settings"]);
    // Not a build of the settings, but a program that is in use.
    let program = home.0.join(".editor/extensions/tool/node_modules");
    std::fs::create_dir_all(&program).unwrap();
    std::fs::write(program.join("tool.js"), vec![1; 3 << 20]).unwrap();
    let (code, text) = home.cure(&["ls", "--all", "--json", "."]);
    assert_eq!(code, 0, "{text}");
    let rows: Vec<Value> = serde_json::from_str(&text).unwrap();
    let row = rows.iter().find(|r| r["path"] == home.0.to_str().unwrap()).unwrap();
    assert_eq!((&row["kind"], &row["disk"]), (&"checkout".into(), &0.into()));
}

#[test]
fn work_that_is_only_here_needs_force() {
    let home = Home::new("force");
    let draft = home.worktree("draft");
    let path = draft.to_str().unwrap();
    for args in [&["clear", path][..], &["clear", path, "-y"]] {
        let (code, said) = home.cure(args);
        assert_eq!(code, 2, "{said}");
        assert!(said.contains("1 unsaved file") && said.contains("Add --force"), "{said}");
        assert!(draft.exists());
    }
    let (code, said) = home.cure(&["clear", path, "--force"]);
    assert_eq!((code, draft.exists()), (0, false), "{said}");
    assert_eq!(home.cure(&["undo"]).0, 0);
    assert_eq!(std::fs::read_to_string(draft.join("notes.txt")).unwrap(), "keep me");

    // A branch that stays holds its commits.
    let open = home.worktree("open");
    let (code, said) = home.cure(&["clear", open.to_str().unwrap(), "-y", "--keep-branch"]);
    assert_eq!((code, open.exists()), (0, false), "{said}");
    assert!(home.git(&home.0.join("shop"), &["branch"]).contains("claude/open"));
}

#[test]
fn an_agent_in_the_main_checkout() {
    let home = Home::new("agent");
    let shop = home.0.join("shop");
    let (exe, py_home) = python();
    let mut agent = Command::new(exe);
    agent
        .arg0("claude")
        .env("PYTHONHOME", py_home)
        .args(["-c", "import time; time.sleep(60)"])
        .current_dir(&shop);
    let mut agent = Guard::new(agent.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let path = shop.to_str().unwrap();
    let (code, said) = home.cure(&["clear", path, "-y"]);
    assert!(code == 2 && said.contains("claude is an agent."), "{said}");
    // Undo would not start it again.
    assert!(said.contains("Add --force to do it anyway.") && !said.contains("undo"), "{said}");
    assert!(agent.try_wait().unwrap().is_none());
    let (code, said) = home.cure(&["clear", path, "--force"]);
    assert!(code == 0 && said.starts_with("Stopped claude") && shop.exists(), "{said}");
    agent.wait().unwrap();
}

#[test]
fn a_pinned_worktree_is_left_alone() {
    let home = Home::new("pin");
    let done = home.worktree("done");
    let path = done.to_str().unwrap();
    assert_eq!(home.cure(&["pin", path]).0, 0);
    assert!(home.list().contains(&"kept: done, merged".into()));
    let (code, said) = home.cure(&["clear", path, "--force"]);
    assert_eq!((code, done.exists()), (2, true), "{said}");
    assert_eq!(home.cure(&["unpin", path]).0, 0);
    assert!(home.list().contains(&"can-go: done, merged".into()));
}

#[test]
fn a_removal_is_not_cut_in_the_middle() {
    let home = Home::new("cut");
    let folder = home.0.join("shop/.claude/worktrees");
    std::fs::write(home.0.join("shop/.git/info/exclude"), "node_modules\n").unwrap();
    for name in ["one", "two", "three"] {
        home.git(&home.0.join("shop"), &["worktree", "add", "-b", name, home.worktree(name).to_str().unwrap()]);
        home.commit(&home.worktree(name), name);
        home.git(&home.0.join("shop"), &["merge", "--no-ff", "-m", "merge", name]);
        std::fs::create_dir(home.worktree(name).join("node_modules")).unwrap();
        for i in 0..3000 {
            std::fs::write(home.worktree(name).join(format!("node_modules/{i}")), "x").unwrap();
        }
    }
    let mut cure = Command::new(env!("CARGO_BIN_EXE_cure"));
    home.env(cure.current_dir(&home.0).args(["sweep", "-y", "shop"]).stdout(Stdio::null()));
    let mut cure = Guard::new(cure.spawn().unwrap());
    let names = || -> Vec<String> {
        std::fs::read_dir(&folder).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()
    };
    let is_half_way = || names().iter().any(|n| n.starts_with(".cure-trash") && folder.join(n).join("node_modules").exists());
    let mut exited = None;
    while !is_half_way() {
        if let Some(status) = cure.try_wait().unwrap() {
            exited = Some(status);
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let status = match exited {
        Some(status) => status,
        None => {
            if let Some(status) = cure.try_wait().unwrap() {
                status
            } else {
                // SAFETY: a program of ours that has not been waited for.
                unsafe { libc::kill(cure.id() as libc::pid_t, libc::SIGTERM) };
                cure.wait().unwrap()
            }
        }
    };
    assert_eq!(status.code(), Some(1));
    let left = names();
    assert!(!left.iter().any(|n| n.starts_with(".cure-trash")), "{left:?}");
    assert!(left.len() > 2, "{left:?}");
}

#[test]
fn closing_the_terminal_ends_it() {
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let (mut ours, mut theirs) = (0, 0);
    #[cfg(target_os = "macos")]
    let mut size = libc::winsize { ws_row: 30, ws_col: 100, ws_xpixel: 0, ws_ypixel: 0 };
    #[cfg(not(target_os = "macos"))]
    let size = libc::winsize { ws_row: 30, ws_col: 100, ws_xpixel: 0, ws_ypixel: 0 };
    let none = std::ptr::null_mut();
    // SAFETY: two places for two descriptors, which then belong to us.
    let (mut ours, theirs) = unsafe {
        #[cfg(target_os = "macos")]
        let rc = libc::openpty(&mut ours, &mut theirs, none, none.cast(), &mut size);
        #[cfg(not(target_os = "macos"))]
        let rc = libc::openpty(&mut ours, &mut theirs, none, none.cast(), &size);
        assert_eq!(rc, 0, "openpty failed: {}", std::io::Error::last_os_error());
        let ours = std::fs::File::from_raw_fd(ours);
        let theirs = OwnedFd::from_raw_fd(theirs);
        assert_eq!(
            libc::fcntl(ours.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC),
            0,
            "fcntl(ours) failed: {}",
            std::io::Error::last_os_error()
        );
        assert_eq!(
            libc::fcntl(theirs.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC),
            0,
            "fcntl(theirs) failed: {}",
            std::io::Error::last_os_error()
        );
        (ours, theirs)
    };
    let slave_ctl = theirs.try_clone().unwrap();
    let mut cure = Command::new(env!("CARGO_BIN_EXE_cure"));
    cure.args(["--demo", "--calm"]).env("TERM", "xterm-256color");
    cure.stdin(theirs.try_clone().unwrap()).stdout(theirs.try_clone().unwrap()).stderr(theirs);
    // SAFETY: `setsid` and `ioctl(TIOCSCTTY)` are async-signal-safe and give
    // the child a real controlling terminal on macOS as well as Linux.
    unsafe {
        cure.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            #[allow(clippy::unnecessary_cast)]
            if libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut cure = Guard::new(cure.spawn().map(|child| (child, drop(cure))).unwrap().0);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seen = String::new();
    while !seen.contains("Can go") {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "timed out waiting for TUI output: {seen:?}");
        let mut pfd = libc::pollfd { fd: ours.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let timeout = left.as_millis().min(100) as libc::c_int;
        // SAFETY: `pfd` lives for the duration of the `poll` call.
        let ready = unsafe { libc::poll(&mut pfd, 1, timeout) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            panic!("poll failed: {err}");
        }
        if ready == 0 {
            if let Some(status) = cure.try_wait().unwrap() {
                panic!("cure exited before drawing ({status}): {seen:?}");
            }
            continue;
        }
        if pfd.revents & libc::POLLIN != 0 {
            let mut some = [0; 4096];
            match ours.read(&mut some) {
                Ok(0) => panic!("pty closed before drawing: {seen:?}"),
                Ok(n) => seen += &String::from_utf8_lossy(&some[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => panic!("pty read failed: {e}; seen: {seen:?}"),
            }
        } else if pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
            panic!("pty hung up before drawing (revents={}): {seen:?}", pfd.revents);
        }
    }
    // Before that it is stopped from outside, and the shell makes the terminal its own.
    // macOS/BSD requires termios ioctls on the slave side of the pty, and its
    // 1 KiB pty buffer stalls `write(1, ...)` unless the master keeps draining.
    let mut drain = |wait_ms: libc::c_int| {
        let mut timeout = wait_ms;
        let mut buf = [0u8; 4096];
        loop {
            let mut pfd = libc::pollfd { fd: ours.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: `pfd` lives for the duration of the `poll` call.
            let ready = unsafe { libc::poll(&mut pfd, 1, timeout) };
            if ready <= 0 || pfd.revents & libc::POLLIN == 0 {
                break;
            }
            match ours.read(&mut buf) {
                Ok(n) if n > 0 => timeout = 0,
                _ => break,
            }
        }
    };
    drain(0);
    let mut mode: libc::termios = unsafe { std::mem::zeroed() };
    let (pid, fd) = (cure.id() as libc::pid_t, slave_ctl.as_raw_fd());
    let mut is_raw = || unsafe { libc::tcgetattr(fd, &mut mode) == 0 && mode.c_lflag & libc::ICANON == 0 };
    assert!(is_raw());
    // SAFETY: a program and a terminal of ours.
    unsafe {
        assert_eq!(libc::kill(pid, libc::SIGSTOP), 0);
        let stop_deadline = Instant::now() + Duration::from_secs(5);
        let mut stopped = false;
        while Instant::now() < stop_deadline {
            let mut status: libc::c_int = 0;
            let got = libc::waitpid(pid, &mut status, libc::WUNTRACED | libc::WNOHANG);
            if got == pid {
                if libc::WIFSTOPPED(status) {
                    stopped = true;
                    break;
                }
                let _ = cure.0.take();
                panic!("cure exited instead of stopping: status={status}");
            }
            if got < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                panic!("waitpid failed: {}", std::io::Error::last_os_error());
            }
            drain(10);
        }
        assert!(stopped, "cure did not stop after SIGSTOP");
        let mut usual: libc::termios = std::mem::zeroed();
        assert_eq!(libc::tcgetattr(fd, &mut usual), 0);
        usual.c_lflag |= libc::ICANON | libc::ECHO;
        assert_eq!(libc::tcsetattr(fd, libc::TCSANOW, &usual), 0);
        assert_eq!(libc::kill(pid, libc::SIGCONT), 0);
    }
    let raw_deadline = Instant::now() + Duration::from_secs(5);
    let mut takes_keys = false;
    while Instant::now() < raw_deadline {
        drain(20);
        if is_raw() {
            takes_keys = true;
            break;
        }
    }
    drop(slave_ctl);
    ours.write_all(b"j").unwrap();
    drop(ours);
    let ended = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(50));
        cure.try_wait().unwrap().is_some()
    });
    assert!(takes_keys && ended, "{takes_keys} {ended}");
}

#[test]
fn stopping_what_is_on_a_port() {
    let home = Home::new("stop");
    let (done, open) = (home.worktree("done"), home.worktree("open"));
    let (first, second, third) = (Server::new(&done), Server::new(&done), Server::new(&open));
    let (code, said) = home.cure(&["stop", &format!(":{}", first.port), "-n"]);
    assert_eq!((code, first.runs()), (0, true), "{said}");
    let (code, said) = home.cure(&["stop", &format!(":{}", first.port), "-y"]);
    assert_eq!((code, first.runs(), second.runs()), (0, false, true), "{said}");
    assert!(said.starts_with(&format!("Stopped http.server :{}", first.port)), "{said}");
    assert_eq!(home.cure(&["stop", &format!(":{}", first.port), "-y"]).0, 3);
    let (code, said) = home.cure(&["stop", done.to_str().unwrap(), "-y"]);
    assert_eq!((code, second.runs(), third.runs()), (0, false, true), "{said}");
}

/// What an agent has started in the background and left there.
#[test]
fn a_worker_goes_with_its_worktree() {
    let home = Home::new("worker");
    let (done, open) = (home.worktree("done"), home.worktree("open"));
    let (exe, py_home) = python();
    let start = |folder: &Path| -> u32 {
        std::fs::write(home.0.join("worker.py"), "import time; time.sleep(60)").unwrap();
        let mut shell = Command::new("sh");
        // An agent that runs this test would count as its owner. This one has ended.
        shell
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap())
            .env("PYTHONHOME", py_home)
            .env("CLAUDE_PID", "4194303")
            .args(["-c", r#""$1" ../../../../worker.py >/dev/null 2>&1 & echo $!"#, "_", exe])
            .current_dir(folder);
        // SAFETY: `setsid` is async-signal-safe.
        unsafe {
            shell.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let out = shell.output().unwrap();
        let pid = String::from_utf8(out.stdout).unwrap().trim().parse().unwrap();
        home.track(pid);
        pid
    };
    let (pid, other) = (start(&done), start(&open));
    let runs = |pid: u32| -> bool {
        #[cfg(target_os = "linux")]
        {
            std::fs::read_to_string(format!("/proc/{pid}/cmdline")).is_ok_and(|c| c.contains("worker"))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let alive = libc::pid_t::try_from(pid).is_ok_and(|p| p > 0 && unsafe { libc::kill(p, 0) } == 0);
            alive
                && Command::new("ps")
                    .args(["-p", &pid.to_string(), "-o", "command="])
                    .output()
                    .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("worker"))
        }
    };
    let end = Instant::now() + Duration::from_secs(10);
    while !(runs(pid) && runs(other)) {
        assert!(Instant::now() < end, "it does not start");
        std::thread::sleep(Duration::from_millis(10));
    }

    let list = home.list();
    assert!(list.contains(&"in-progress: done, merged, but worker.py is in use".into()), "{list:?}");
    assert_eq!((home.cure(&["clear", done.to_str().unwrap(), "-y"]).0, runs(pid)), (2, true));
    let (code, said) = home.cure(&["clear", done.to_str().unwrap(), "--force"]);
    assert_eq!((code, done.exists(), runs(pid), runs(other)), (0, false, false, true), "{said}");
    home.untrack(pid);
    assert_eq!(home.cure(&["stop", open.to_str().unwrap(), "-y"]).0, 0);
    assert!(!runs(other) && open.exists());
    home.untrack(other);
}

#[test]
fn a_wrong_word_does_nothing() {
    let home = std::env::temp_dir();
    let cure = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_cure")).args(args).current_dir(&home).output().unwrap();
        (out.status.code().unwrap(), String::from_utf8(out.stderr).unwrap())
    };
    let (code, said) = cure(&["sweep", "--dry"]);
    assert_eq!(code, 2);
    assert!(said.starts_with("cure: cure sweep has no option --dry."), "{said}");
    assert_eq!(cure(&["sweeep"]).0, 2);
    assert_eq!(cure(&["clear"]).0, 2);
    assert_eq!(cure(&["help"]).0, 0);
    // Without a home folder it would write its notes into whatever folder this is.
    let lost = Command::new(env!("CARGO_BIN_EXE_cure")).arg("ls").current_dir(&home).env_remove("HOME").output().unwrap();
    assert_eq!((lost.status.code(), lost.stdout.len()), (Some(1), 0));
    let alone = Command::new(env!("CARGO_BIN_EXE_cure")).arg("ls").current_dir(&home).env("PATH", "/nowhere").output().unwrap();
    assert_eq!((alone.status.code(), alone.stdout.len()), (Some(1), 0));
}
