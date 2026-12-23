//! Showing a diff in the user's own pager.

use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Everything in `worktree` that is not in `base`: commits, edits and new files.
/// Err says why there was nothing to see.
pub fn show_diff(worktree: &Path, base: &str) -> Result<(), String> {
    if !worktree.is_dir() {
        return Err("There is no such folder to look into.".into());
    }
    let from = git(worktree, &["merge-base", "HEAD", base]).or_else(|| git(worktree, &["rev-parse", "HEAD"]));
    let from = from.ok_or("Git cannot read that worktree.")?;
    // New files only show up in a diff if the index knows of them. That goes
    // into a copy: looking changes nothing.
    let scratch = std::env::temp_dir().join(format!("cure-diff-{}", std::process::id()));
    let result = diff(worktree, &from, &scratch);
    let _ = std::fs::remove_dir_all(&scratch);
    result.map_err(|e| format!("The diff could not be shown: {e}."))
}

fn diff(worktree: &Path, from: &str, scratch: &Path) -> io::Result<()> {
    let path = |what: &str| git(worktree, &["rev-parse", "--path-format=absolute", "--git-path", what]);
    let objects = path("objects").ok_or_else(|| io::Error::other("no object folder"))?;
    std::fs::create_dir_all(scratch.join("objects"))?;
    let index = scratch.join("index");
    if let Some(real) = path("index") {
        let _ = std::fs::copy(real, &index);
    }
    let command = || {
        let mut c = Command::new("git");
        c.current_dir(worktree)
            .env("GIT_INDEX_FILE", &index)
            .env("GIT_OBJECT_DIRECTORY", scratch.join("objects"))
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &objects);
        c
    };
    command().args(["add", "--intent-to-add", "--all"]).stdout(Stdio::null()).stderr(Stdio::null()).status()?;
    // Pagers like to leave at once if everything fits on the screen; the diff
    // would be gone before it was read.
    let less = std::env::var("LESS").unwrap_or_else(|_| "R".into());
    let begun = Instant::now();
    let status = command().args(["--paginate", "diff", from]).env("LESS", format!("{less} -+F -+X")).status()?;
    if begun.elapsed() < Duration::from_millis(400) || !status.success() {
        print!("\nenter goes back to cure ");
        io::stdout().flush()?;
        io::stdin().read_line(&mut String::new())?;
    }
    Ok(())
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").current_dir(dir).args(args).stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}
