//! Repos inside a checkout: work, or something a tool has downloaded.
//!
//! CMake, Terraform, SwiftPM and Mix clone what a project needs into it. That is
//! as good as any other build output. A clone somebody works in is not, and
//! would be gone for good: undo cannot bring back a repo.

use super::command::{Answer, Git, Scratch};
use super::git::{commits_made, midway, path_from, unsaved};
use super::canonical;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

const PATIENCE: Duration = Duration::from_secs(20);

/// Does the repo at `repo` hold nothing but what is elsewhere as well, so that it
/// can go with `top`, the folder it is in? If git does not say so, it does not.
///
/// Other repos in it that git ignores are not part of the answer. Ask for each.
pub fn is_download(repo: &Path, top: &Path) -> bool {
    let ask = || -> Answer<bool> {
        let scratch = Scratch::new()?;
        let git = Git::checkout(repo, &scratch, Instant::now() + PATIENCE);
        let places = git.read(["rev-parse", "--show-toplevel", "--git-common-dir"])?;
        let places: Vec<_> = places.trim_ascii_end().split(|b| *b == b'\n').map(|p| canonical(&repo.join(path_from(p)))).collect();
        let [root, git_dir] = &places[..] else {
            return Ok(false);
        };
        // Its git dir would stay behind, or there are more checkouts that need it.
        let is_whole = *root == canonical(repo) && git_dir.starts_with(canonical(top)) && !git_dir.join("worktrees").exists();
        if !is_whole || midway(git_dir).is_some() || has_own_commits(git_dir) {
            return Ok(false);
        }
        let mut files = unsaved(repo, &git, None, &[], &HashSet::new(), &scratch)?;
        // Mix marks what it has downloaded with an empty `.fetch`.
        let is_empty = |path: &str| fs::symlink_metadata(repo.join(path)).is_ok_and(|m| m.is_file() && m.len() == 0);
        files.changes.retain(|change| change.code != "??" || !is_empty(&change.path));
        Ok(files.changes.is_empty() && files.local.is_empty() && files.trouble.is_none())
    };
    ask().unwrap_or(false)
}

/// Is there a commit or a stash in this git dir that may be nowhere else? If git
/// does not answer, there is.
pub fn has_own_commits(git_dir: &Path) -> bool {
    let ask = || -> Answer<bool> {
        let git = Git::git_dir(git_dir, Instant::now() + PATIENCE);
        // With `--depth`, a commit can come from a remote and be on no branch of it.
        // But then git has noted that its parents are missing.
        let cut = fs::read(git_dir.join("shallow")).unwrap_or_default();
        let cut = cut.split(|b| *b == b'\n').filter(|sha| !sha.is_empty()).flat_map(|sha| [b"^", sha, b"\n"].concat());
        let not_pushed = ["rev-list", "HEAD", "--all", "--stdin", "--not", "--remotes"];
        let not_tagged = not_pushed.iter().chain(&["--tags", "--max-count=1"]);
        if !git.ask(not_tagged, &cut.collect::<Vec<u8>>())?.is_empty() {
            return Ok(true);
        }
        // Tags come from the remote as well, but not one on a commit made here.
        let made = commits_made(&git_dir.join("logs/HEAD"));
        Ok(!made.is_empty() && git.read(not_pushed)?.split(|b| *b == b'\n').any(|sha| made.contains(sha)))
    };
    ask().unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{write, Kit};
    use super::*;
    use std::path::PathBuf;

    /// A repo with a tag, a submodule, and a branch besides `main`.
    fn library(kit: &Kit) -> PathBuf {
        let library = kit.dir.join("library");
        kit.git(&kit.dir, &["clone", "-q", "shop", "library"]);
        kit.git(&library, &["submodule", "add", "-q", "../shop", "deep"]);
        kit.commit(&library, "deep");
        kit.git(&library, &["checkout", "-q", "-b", "side"]);
        kit.commit(&library, "release");
        kit.git(&library, &["tag", "v1"]);
        kit.commit(&library, "later");
        kit.git(&library, &["checkout", "-q", "main"]);
        // Now v1 is on no branch.
        kit.git(&library, &["branch", "-q", "-D", "side"]);
        for (name, file) in [("one", "cart.txt"), ("two", "tax.txt")] {
            kit.git(&library, &["checkout", "-q", "-b", name, "main"]);
            write(&library, file, name);
            kit.commit(&library, name);
        }
        kit.git(&library, &["checkout", "-q", "main"]);
        library
    }

    #[test]
    fn what_a_tool_has_cloned_is_a_download() {
        let kit = Kit::new();
        let library = library(&kit);
        let url = format!("file://{}", library.display());
        let top = kit.dir.join("top");
        let tools: [(&str, &[&[&str]]); 6] = [
            ("cmake", &[&["clone", "-q", "-n", &url, "."], &["checkout", "-q", "v1"], &["submodule", "-q", "update", "--init"]]),
            // Its submodule is at a commit that no branch leads to.
            ("terraform", &[&["clone", "-q", "--depth=1", "-b", "v1", &url, "."], &["submodule", "-q", "update", "--init", "--depth=1"]]),
            ("swift", &[&["clone", "-q", "-s", library.to_str().unwrap(), "."], &["checkout", "-q", "origin/one"]]),
            ("mix", &[&["init", "-q"], &["remote", "add", "origin", &url], &["fetch", "-q", "--tags"], &["checkout", "-q", "v1"]]),
            // Phoenix does this for its icons. Then there is not even a ref.
            ("mix-depth", &[&["init", "-q"], &["fetch", "-q", "--depth=1", &url, "refs/heads/two"], &["checkout", "-q", "FETCH_HEAD"]]),
            ("branch", &[&["clone", "-q", &url, "."], &["checkout", "-q", "two"], &["merge", "-q", "--ff-only", "origin/two"]]),
        ];
        // So that the commit in it is not the last one.
        kit.commit(&kit.shop, "later");
        for (tool, steps) in tools {
            let repo = top.join(tool);
            fs::create_dir_all(&repo).unwrap();
            for step in steps {
                kit.git(&repo, step);
            }
            write(&repo, ".fetch", "");
            write(&repo, "target/debug/x", "built");
            write(&repo, "x.log", "built");
            assert!(is_download(&repo, &top), "{tool}");
        }
        assert!(top.join("terraform/deep/.git").exists() && is_download(&top.join("terraform/deep"), &top));
        // And one in it, whether git ignores it there or not.
        for place in ["cmake/data/inner", "cmake/inner"] {
            kit.git(&top, &["clone", "-q", &url, place]);
            assert!(is_download(&top.join("cmake"), &top));
        }
        write(&top, "cmake/inner/x", "work");
        assert!(!is_download(&top.join("cmake"), &top));
    }

    #[test]
    fn a_clone_somebody_works_in_is_none() {
        let kit = Kit::new();
        library(&kit);
        kit.git(&kit.dir, &["clone", "-q", "library", "clean"]);
        let top = kit.dir.join("top");
        let clone = |name: &str| {
            let repo = top.join(name);
            kit.git(&kit.dir, &["clone", "-q", "library", repo.to_str().unwrap()]);
            if name.starts_with("submodule") {
                kit.git(&repo, &["submodule", "-q", "update", "--init"]);
            }
            assert!(is_download(&repo, &top));
            repo
        };
        let git = |repo: &Path, all: &[&[&str]]| all.iter().for_each(|args| drop(kit.git(repo, args)));
        type Work<'a> = (&'a str, &'a dyn Fn(&Path));
        let works: [Work; 20] = [
            ("commit", &|r| drop(kit.commit(r, "work"))),
            ("detached", &|r| {
                git(r, &[&["checkout", "-q", "--detach"]]);
                kit.commit(r, "work");
            }),
            ("branch", &|r| {
                git(r, &[&["checkout", "-q", "-b", "fix"]]);
                kit.commit(r, "work");
                git(r, &[&["checkout", "-q", "main"]]);
            }),
            // A tag alone does not say where a commit is from.
            ("tag", &|r| {
                kit.commit(r, "work");
                git(r, &[&["tag", "fix"], &["reset", "-q", "--hard", "origin/main"]]);
            }),
            ("stash", &|r| {
                write(r, "cart.txt", "work");
                git(r, &[&["stash", "-q"]]);
            }),
            ("undo", &|r| {
                let sha = kit.commit(r, "work");
                git(r, &[&["update-ref", "refs/cure/1/1/head", &sha], &["reset", "-q", "--hard", "origin/main"]]);
            }),
            ("edit", &|r| write(r, "cart.txt", "work")),
            ("staged", &|r| {
                write(r, "cart.txt", "work");
                git(r, &[&["add", "."]]);
            }),
            ("deleted", &|r| fs::remove_file(r.join("cart.txt")).unwrap()),
            ("new", &|r| write(r, "notes.txt", "work")),
            ("ignored", &|r| write(r, ".env", "KEY=1")),
            ("hidden", &|r| {
                git(r, &[&["update-index", "--assume-unchanged", "cart.txt"]]);
                write(r, "cart.txt", "work");
            }),
            ("submodule", &|r| write(r, "deep/.env", "KEY=1")),
            ("submodule-branch", &|r| {
                git(&r.join("deep"), &[&["checkout", "-q", "-b", "fix"]]);
                kit.commit(&r.join("deep"), "work");
                git(&r.join("deep"), &[&["checkout", "-q", "origin/main"]]);
            }),
            ("merge", &|r| write(r, ".git/MERGE_HEAD", &kit.git(r, &["rev-parse", "origin/one"]))),
            ("worktree", &|r| git(r, &[&["worktree", "add", "-q", "--detach", "../../elsewhere"]])),
            ("looks-elsewhere", &|r| {
                write(r, "cart.txt", "work");
                git(r, &[&["config", "core.worktree", "../../../clean"]]);
            }),
            ("git-dir", &|r| git(r, &[&["init", "-q", "--separate-git-dir", "../../store"]])),
            ("no-remote", &|r| git(r, &[&["tag", "-d", "v1"], &["remote", "remove", "origin"]])),
            ("broken", &|r| fs::remove_file(r.join(".git/HEAD")).unwrap()),
        ];
        for (name, work) in works {
            let repo = clone(name);
            work(&repo);
            assert!(!is_download(&repo, &top), "{name}");
        }
        for new in ["empty", "own"] {
            kit.git(&top, &["init", "-q", new]);
            assert!(!is_download(&top.join(new), &top));
        }

        // Once it is pushed, it is no work any more, and neither is what was amended.
        let repo = clone("pushed");
        write(&repo, "cart.txt", "work");
        kit.commit(&repo, "work");
        kit.git(&repo, &["commit", "-q", "--amend", "-m", "better"]);
        assert!(!is_download(&repo, &top));
        kit.git(&repo, &["push", "-q", "origin", "HEAD:refs/heads/fix"]);
        assert!(is_download(&repo, &top));
    }
}
