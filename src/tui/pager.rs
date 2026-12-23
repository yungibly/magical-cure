//! Showing a diff in the user's own pager.

use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::scan::forget_caller;

/// Everything in `worktree` that is not in `base`: commits, edits and new files.
/// Err says why there was nothing to see.
pub fn show_diff(worktree: &Path, base: &str) -> Result<(), String> {
    if !worktree.is_dir() {
        return Err("There is no such folder to look into.".into());
    }
    let from = git(worktree, &["merge-base", "HEAD", base]).or_else(|| git(worktree, &["rev-parse", "HEAD"]));
    let from = from.ok_or("Git cannot read that worktree.")?;
    let scratch = std::env::temp_dir().join(format!("cure-diff-{}", std::process::id()));
    let result = diff(worktree, &from, &scratch);
    let _ = std::fs::remove_dir_all(&scratch);
    result.map_err(|e| format!("The diff could not be shown: {e}."))
}

fn diff(worktree: &Path, from: &str, scratch: &Path) -> io::Result<()> {
    let mut command = everything_since(worktree, from, scratch)?;
    // Pagers like to leave at once if everything fits on the screen; the diff
    // would be gone before it was read.
    let less = std::env::var("LESS").unwrap_or_else(|_| "R".into());
    let begun = Instant::now();
    let status = command.env("LESS", format!("{less} -+F -+X")).status()?;
    if begun.elapsed() < Duration::from_millis(200) || !status.success() {
        print!("\nenter goes back to cure ");
        io::stdout().flush()?;
        io::stdin().read_line(&mut String::new())?;
    }
    Ok(())
}

/// The git command that shows it. New files only show up in a diff if the index
/// knows of them; that goes into a copy, because looking changes nothing.
fn everything_since(worktree: &Path, from: &str, scratch: &Path) -> io::Result<Command> {
    let path = |what: &str| git(worktree, &["rev-parse", "--path-format=absolute", "--git-path", what]);
    let objects = path("objects").ok_or_else(|| io::Error::other("no object folder"))?;
    std::fs::create_dir_all(scratch.join("objects"))?;
    let index = scratch.join("index");
    if let Some(real) = path("index") {
        let _ = std::fs::copy(real, &index);
    }
    let command = || {
        let mut c = git_in(worktree);
        c.env("GIT_INDEX_FILE", &index)
            .env("GIT_OBJECT_DIRECTORY", scratch.join("objects"))
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &objects);
        c
    };
    command().args(["add", "--intent-to-add", "."]).stdout(Stdio::null()).stderr(Stdio::null()).status()?;
    let mut show = command();
    show.args(["--paginate", "diff", from]);
    Ok(show)
}

fn git_in(dir: &Path) -> Command {
    let mut command = Command::new("git");
    forget_caller(&mut command);
    command.current_dir(dir);
    command
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = git_in(dir).args(args).stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_commits_edits_and_new_files_and_writes_nothing() {
        let dir = std::env::temp_dir().join(format!("cure-pager-test-{}", std::process::id()));
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let run = |args: &[&str]| {
            let who = ["-c", "user.name=t", "-c", "user.email=t@example.test", "-c", "commit.gpgsign=false"];
            let done = Command::new("git").current_dir(&repo).args(who).args(args).output().unwrap();
            assert!(done.status.success(), "{args:?}: {}", String::from_utf8_lossy(&done.stderr));
        };
        let write = |name: &str, text: &str| std::fs::write(repo.join(name), text).unwrap();
        run(&["init", "-q", "-b", "main"]);
        write("old", "one\n");
        write("same", "same\n");
        run(&["add", "."]);
        run(&["commit", "-qm", "first"]);
        run(&["switch", "-qc", "work"]);
        write("committed", "in a commit\n");
        run(&["add", "."]);
        run(&["commit", "-qm", "second"]);
        write("old", "edited\n");
        write("new", "never added\n");

        let state = || {
            let index = std::fs::read(repo.join(".git/index")).unwrap();
            (index, git(&repo, &["count-objects", "-v"]))
        };
        let before = state();
        let from = git(&repo, &["merge-base", "HEAD", "main"]).unwrap();
        let mut show = everything_since(&repo, &from, &dir.join("scratch")).unwrap();
        let text = String::from_utf8(show.output().unwrap().stdout).unwrap();
        for line in ["+in a commit", "+edited", "-one", "+never added"] {
            assert!(text.contains(line), "{line} is not in\n{text}");
        }
        assert!(!text.contains("same"));
        assert_eq!(before, state());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
