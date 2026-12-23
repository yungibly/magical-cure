//! The commands from outside, on a real repo in a folder of its own.

use serde_json::Value;
use std::cell::RefCell;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Home(PathBuf);

impl Home {
    /// `shop` with four worktrees: `done` is merged, `open` has a commit of its
    /// own, `draft` an unsaved file, `gone` no folder.
    fn new(name: &str) -> Home {
        let home = std::env::temp_dir().join(format!("cure-commands-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("shop")).unwrap();
        let home = Home(home.canonicalize().unwrap());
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

/// `python3 -m http.server` on a port of its own.
struct Server {
    port: u16,
    child: RefCell<Child>,
}

impl Server {
    fn new(folder: &Path) -> Server {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut python = Command::new("python3");
        python.args(["-m", "http.server", "--bind", "127.0.0.1", &port.to_string()]);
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
fn a_pinned_worktree_is_left_alone() {
    let home = Home::new("pin");
    let done = home.worktree("done");
    let path = done.to_str().unwrap();
    assert_eq!(home.cure(&["pin", path]).0, 0);
    assert!(home.list().contains(&"kept: done, pinned".into()));
    let (code, said) = home.cure(&["clear", path, "--force"]);
    assert_eq!((code, done.exists()), (2, true), "{said}");
    assert_eq!(home.cure(&["unpin", path]).0, 0);
    assert!(home.list().contains(&"can-go: done, merged".into()));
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
    let start = |folder: &Path| -> u32 {
        std::fs::write(home.0.join("worker.py"), "import time; time.sleep(60)").unwrap();
        let line = "python3 ../../../../worker.py >/dev/null 2>&1 & echo $!";
        let mut shell = Command::new("setsid");
        // An agent that runs this test would count as its owner.
        shell.env_clear().env("PATH", std::env::var("PATH").unwrap());
        let out = shell.args(["sh", "-c", line]).current_dir(folder).output().unwrap();
        String::from_utf8(out.stdout).unwrap().trim().parse().unwrap()
    };
    let (pid, other) = (start(&done), start(&open));
    let runs = |pid: u32| std::fs::read_to_string(format!("/proc/{pid}/cmdline")).is_ok_and(|c| c.contains("worker"));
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
    assert_eq!(home.cure(&["stop", open.to_str().unwrap(), "-y"]).0, 0);
    assert!(!runs(other) && open.exists());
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
}
