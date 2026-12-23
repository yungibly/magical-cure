//! Calling git so that it does the same thing on every machine.

use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Settings that would run somebody else's program, or have git write more than
/// we asked for. What the user ignores (`core.excludesFile`) is left as it is.
const SETTINGS: &[&str] = &[
    "core.hooksPath=/dev/null",
    "core.fsmonitor=false",
    "core.untrackedCache=false",
    "core.splitIndex=false",
    "commit.gpgSign=false",
    "submodule.recurse=false",
    "gc.auto=0",
    "maintenance.auto=false",
];

/// Variables that say where git finds its settings and itself. All others that
/// begin with `GIT_` come from whoever started us (a hook, an agent) and are
/// about their repository, not ours.
const INHERITED: &[&str] = &[
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_EXEC_PATH",
];

/// One git command, started in a certain folder.
pub struct Git {
    command: Command,
    dir: PathBuf,
    input: Vec<u8>,
}

impl Git {
    /// In a checkout; git finds the repository from there.
    pub fn at(dir: &Path) -> Git {
        let mut command = Command::new("git");
        for (name, _) in std::env::vars_os() {
            let ours = INHERITED.iter().any(|k| name == *k);
            if name.as_bytes().starts_with(b"GIT_") && !ours {
                command.env_remove(name);
            }
        }
        command
            .current_dir(dir)
            .env("LC_ALL", "C")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_LITERAL_PATHSPECS", "1")
            .env("GIT_AUTHOR_NAME", "cure")
            .env("GIT_AUTHOR_EMAIL", "cure@localhost")
            .env("GIT_COMMITTER_NAME", "cure")
            .env("GIT_COMMITTER_EMAIL", "cure@localhost");
        for setting in SETTINGS {
            command.args(["-c", setting]);
        }
        Git { command, dir: dir.to_owned(), input: Vec::new() }
    }

    /// In a git folder itself: the common one of a repo, or that of a worktree.
    pub fn inside(git_dir: &Path) -> Git {
        Git::at(git_dir).env("GIT_DIR", git_dir)
    }

    pub fn env(mut self, name: &str, value: impl AsRef<OsStr>) -> Git {
        self.command.env(name, value);
        self
    }

    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Git {
        self.command.arg(arg);
        self
    }

    pub fn args<S: AsRef<OsStr>>(mut self, args: impl IntoIterator<Item = S>) -> Git {
        self.command.args(args);
        self
    }

    /// What it reads from standard input.
    pub fn input(mut self, input: Vec<u8>) -> Git {
        self.input = input;
        self
    }

    /// For commands that are talked to while they run.
    pub fn command(self) -> Command {
        self.command
    }

    /// Its output, or what it had to say about failing.
    pub fn run(mut self) -> Result<Vec<u8>, String> {
        let input = std::mem::take(&mut self.input);
        let child = self
            .command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = child.map_err(|e| match self.dir.is_dir() {
            true => format!("git could not be started: {e}"),
            false => format!("{} is gone", self.dir.display()),
        })?;
        let mut stdin = child.stdin.take().expect("piped");
        let output = std::thread::scope(|s| {
            // Written from the side: git may already be answering, and would
            // wait for us to read. If it stops reading, its exit code tells.
            s.spawn(move || {
                let _ = stdin.write_all(&input);
            });
            child.wait_with_output()
        });
        let output = output.map_err(|e| format!("git could not be read: {e}"))?;
        match output.status.success() {
            true => Ok(output.stdout),
            false => Err(complaint(&output.stderr)),
        }
    }

    /// Its output as one line.
    pub fn line(self) -> Result<String, String> {
        let out = self.run()?;
        Ok(String::from_utf8_lossy(&out).trim_end_matches('\n').to_owned())
    }

    /// Its output as one path.
    pub fn path(self) -> Result<PathBuf, String> {
        let out = self.run()?;
        Ok(path(out.strip_suffix(b"\n").unwrap_or(&out)))
    }

    /// Its output as NUL-separated paths.
    pub fn paths(self) -> Result<Vec<PathBuf>, String> {
        Ok(self.run()?.split(|b| *b == 0).filter(|p| !p.is_empty()).map(path).collect())
    }
}

/// The first thing git said, without its prefix.
fn complaint(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .find(|l| l.starts_with("fatal: ") || l.starts_with("error: "))
        .or_else(|| text.lines().find(|l| !l.trim().is_empty()))
        .unwrap_or("git failed without a word");
    line.trim_start_matches("fatal: ").trim_start_matches("error: ").to_owned()
}

pub fn path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(OsString::from_vec(bytes.to_vec()))
}

/// Paths as git reads them with `-z --stdin`.
pub fn list<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Vec<u8> {
    let mut out = Vec::new();
    for p in paths {
        out.extend_from_slice(p.as_os_str().as_bytes());
        out.push(0);
    }
    out
}

/// A linked worktree as the repo has it on record. The folder may be gone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Linked {
    pub path: PathBuf,
    /// Its own git folder: `<repo>/worktrees/<name>`.
    pub admin: PathBuf,
}

/// All linked worktrees of a repo.
pub fn linked(repo: &Path) -> io::Result<Vec<Linked>> {
    let entries = match std::fs::read_dir(repo.join("worktrees")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        other => other?,
    };
    let mut all = Vec::new();
    for entry in entries {
        let admin = entry?.path();
        let Ok(text) = std::fs::read(admin.join("gitdir")) else { continue };
        let text = text.strip_suffix(b"\n").unwrap_or(&text);
        // Relative to the git folder if `worktree.useRelativePaths` is set.
        let dot_git = plain(&admin.join(path(text)));
        if let Some(folder) = dot_git.parent() {
            all.push(Linked { path: folder.to_owned(), admin });
        }
    }
    Ok(all)
}

/// Without `.` and `..`. The path need not exist.
fn plain(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in p.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

pub fn full(branch: &str) -> String {
    format!("refs/heads/{branch}")
}

/// The commit a ref is at. None if there is no such ref.
pub fn sha(repo: &Path, full_ref: &str) -> Option<String> {
    Git::inside(repo)
        .args(["rev-parse", "--verify", "--quiet"])
        .arg(full_ref)
        .line()
        .ok()
        .filter(|s| !s.is_empty())
}

/// The checkouts that are on a branch, or in the middle of an operation that
/// will come back to it.
pub fn users_of(repo: &Path, branch: &str) -> Result<Vec<PathBuf>, String> {
    let wanted = full(branch);
    let list = Git::inside(repo).args(["worktree", "list", "--porcelain"]).run()?;
    let mut users = Vec::new();
    let mut folder = PathBuf::new();
    for line in list.split(|b| *b == b'\n') {
        if let Some(p) = line.strip_prefix(b"worktree ") {
            folder = path(p);
        } else if line == b"bare" {
            // The list leaves out what the HEAD of a bare repo is.
            let head = Git::inside(repo).args(["symbolic-ref", "--quiet", "HEAD"]).line();
            if head.as_deref() == Ok(&wanted) {
                users.push(folder.clone());
            }
        } else if line.strip_prefix(b"branch ") == Some(wanted.as_bytes()) {
            users.push(folder.clone());
        }
    }
    // Nor does it say that a branch is being rebased or bisected.
    let mut places = vec![(repo.to_owned(), repo.to_owned())];
    let linked = linked(repo).map_err(|e| format!("{}: {e}", repo.display()))?;
    places.extend(linked.into_iter().map(|l| (l.admin, l.path)));
    for (admin, folder) in places {
        let marks = ["rebase-merge/head-name", "rebase-apply/head-name", "BISECT_START"];
        for mark in marks {
            let text = std::fs::read_to_string(admin.join(mark)).unwrap_or_default();
            let text = text.trim_end();
            if text == wanted || text == branch {
                users.push(folder.clone());
            }
        }
    }
    users.dedup();
    Ok(users)
}

/// Delete branches that are still where they are expected; all of them or none.
/// Takes their settings along, as `git branch -D` does.
pub fn delete_branches(repo: &Path, branches: &[(String, String)]) -> Result<(), String> {
    let mut input = Vec::new();
    for (name, sha) in branches {
        input.extend_from_slice(format!("delete {}\0{sha}\0", full(name)).as_bytes());
    }
    Git::inside(repo)
        .args(["update-ref", "--no-deref", "-m", "cure: cleared", "-z", "--stdin"])
        .input(input)
        .run()?;
    for (name, _) in branches {
        // Fails if there are no settings, which is fine.
        let _ = Git::inside(repo)
            .args(["config", "--local", "--remove-section"])
            .arg(format!("branch.{name}"))
            .run();
    }
    Ok(())
}

/// Make a branch that does not exist yet, with its settings.
pub fn make_branch(repo: &Path, name: &str, sha: &str, settings: &[(String, String)]) -> Result<(), String> {
    Git::inside(repo)
        .args(["update-ref", "--no-deref", "-m", "cure: brought back"])
        .arg(full(name))
        // The empty value: only if there is none.
        .args([sha, ""])
        .run()?;
    for (key, value) in settings {
        let _ = Git::inside(repo)
            .args(["config", "--local", "--add"])
            .arg(format!("branch.{name}.{key}"))
            .arg(value)
            .run();
    }
    Ok(())
}

/// The settings of a branch, such as where it is pushed to: (name, value).
pub fn branch_settings(repo: &Path, branch: &str) -> Vec<(String, String)> {
    let prefix = format!("branch.{branch}.");
    let all = Git::inside(repo).args(["config", "--local", "-z", "--list"]).run().unwrap_or_default();
    all.split(|b| *b == 0)
        .filter_map(|entry| {
            let entry = String::from_utf8_lossy(entry);
            let (key, value) = entry.split_once('\n')?;
            let name = key.strip_prefix(&prefix)?;
            // `branch.a.b.merge` also starts with `branch.a.`.
            (!name.contains('.')).then(|| (name.to_owned(), value.to_owned()))
        })
        .collect()
}
