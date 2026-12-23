//! Real repos in a temporary folder, in every state we claim to tell apart.

use super::git::{inspect, inspect_worktree, is_unplugged};
use crate::model::{Branch, Epoch, Landed, Repo, Worktree};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

/// Time in these repos: starts here, one minute per git command.
const START: Epoch = 1_700_000_000;

/// A folder with a repo `shop` in it, gone when the test is over.
pub struct Kit {
    pub dir: PathBuf,
    pub shop: PathBuf,
    clock: AtomicI64,
}

impl Drop for Kit {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Kit {
    pub fn empty() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        // Settings of whoever runs the tests must not matter.
        std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
        let name = format!("cure-test-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        Kit { shop: dir.join("shop"), dir, clock: AtomicI64::new(START) }
    }

    pub fn new() -> Self {
        let kit = Kit::empty();
        kit.git(&kit.dir, &["init", "-q", "-b", "main", "shop"]);
        write(&kit.shop, ".gitignore", "node_modules/\ntarget/\n.env*\n*.db\n*.log\ndata/\n");
        write(&kit.shop, "cart.txt", &numbered(1..=30, "cart"));
        write(&kit.shop, "tax.txt", &numbered(1..=30, "tax"));
        kit.commit(&kit.shop, "start");
        kit
    }

    pub fn now(&self) -> Epoch {
        self.clock.load(Ordering::Relaxed)
    }

    pub fn try_git(&self, dir: &Path, args: &[&str]) -> Result<String, String> {
        let time = format!("{} +0000", self.clock.fetch_add(60, Ordering::Relaxed));
        let mut command = Command::new("git");
        for (name, _) in std::env::vars_os().filter(|(n, _)| n.to_string_lossy().starts_with("GIT_")) {
            command.env_remove(name);
        }
        let out = command
            .args(["-c", "protocol.file.allow=always", "-c", "advice.detachedHead=false"])
            .args(args)
            .current_dir(dir)
            .env("HOME", &self.dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "someone")
            .env("GIT_AUTHOR_EMAIL", "someone@example.test")
            .env("GIT_COMMITTER_NAME", "someone")
            .env("GIT_COMMITTER_EMAIL", "someone@example.test")
            .env("GIT_AUTHOR_DATE", &time)
            .env("GIT_COMMITTER_DATE", &time)
            .env("GIT_EDITOR", "true")
            .output()
            .unwrap();
        match out.status.success() {
            true => Ok(String::from_utf8_lossy(&out.stdout).trim().to_string()),
            false => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        }
    }

    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        self.try_git(dir, args).unwrap_or_else(|e| panic!("git {args:?}: {e}"))
    }

    pub fn commit(&self, dir: &Path, message: &str) -> String {
        self.git(dir, &["add", "-A"]);
        self.git(dir, &["commit", "-q", "--allow-empty", "-m", message]);
        self.git(dir, &["rev-parse", "HEAD"])
    }

    /// A worktree next to the repo, on a new branch of the same name.
    pub fn worktree(&self, name: &str) -> PathBuf {
        let path = self.dir.join(name);
        self.git(&self.shop, &["worktree", "add", "-q", "-b", name, path.to_str().unwrap()]);
        path
    }

    /// A worktree in which somebody changed one line and committed that.
    fn worktree_with_change(&self, name: &str) -> PathBuf {
        let path = self.worktree(name);
        change(&path, "cart.txt", 10, "rounded");
        self.commit(&path, "round the cart");
        path
    }

    /// The way GitHub does it.
    fn squash(&self, branch: &str) -> String {
        self.git(&self.shop, &["merge", "-q", "--squash", branch]);
        self.commit(&self.shop, &format!("{branch} (#12)"))
    }

    pub fn inspect(&self) -> (Repo, Vec<Worktree>) {
        inspect(&self.shop.join(".git"), self.now()).unwrap()
    }

    /// Both ways to read a worktree, which have to agree.
    fn look(&self, name: &str) -> Worktree {
        let (repo, worktrees) = self.inspect();
        let worktree = worktrees.into_iter().find(|w| w.name == name).unwrap();
        let again = inspect_worktree(&repo, &worktree.path, self.now()).unwrap();
        assert_eq!(format!("{worktree:?}"), format!("{again:?}"));
        worktree
    }

    fn landed(&self, name: &str) -> Landed {
        let worktree = self.look(name);
        assert_eq!(worktree.trouble, None);
        worktree.landed
    }

    fn branch(&self, name: &str) -> Branch {
        self.inspect().0.branches.into_iter().find(|b| b.name == name).unwrap()
    }
}

pub fn write(dir: &Path, file: &str, content: &str) {
    let path = dir.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn numbered(lines: std::ops::RangeInclusive<usize>, what: &str) -> String {
    lines.map(|i| format!("{what} {i}\n")).collect()
}

/// Replace a line (counted from 1).
fn change(dir: &Path, file: &str, line: usize, with: &str) {
    let text = fs::read_to_string(dir.join(file)).unwrap();
    let lines: Vec<&str> = text.lines().enumerate().map(|(i, l)| if i + 1 == line { with } else { l }).collect();
    fs::write(dir.join(file), lines.join("\n") + "\n").unwrap();
}

const fn open(ahead: usize) -> Landed {
    Landed::Open { ahead }
}

// ------------------------------------------------------------------- landed

#[test]
fn merged_with_a_merge_commit() {
    let kit = Kit::new();
    kit.worktree_with_change("fix");
    kit.git(&kit.shop, &["merge", "-q", "--no-ff", "fix"]);
    assert_eq!(kit.landed("fix"), Landed::Merged);
}

#[test]
fn merged_by_fast_forward_is_not_nothing() {
    let kit = Kit::new();
    kit.worktree_with_change("fix");
    kit.git(&kit.shop, &["merge", "-q", "--ff-only", "fix"]);
    assert_eq!(kit.landed("fix"), Landed::Merged);
    let worktree = kit.look("fix");
    assert_eq!((worktree.behind, worktree.commits.len()), (0, 0));
}

#[test]
fn nothing_was_ever_committed() {
    let kit = Kit::new();
    let fresh = kit.worktree("fresh");
    assert_eq!(kit.landed("fresh"), Landed::Nothing);
    write(&kit.shop, "more.txt", "more\n");
    kit.commit(&kit.shop, "more");
    assert_eq!(kit.landed("fresh"), Landed::Nothing);
    assert_eq!(kit.look("fresh").behind, 1);
    kit.git(&fresh, &["merge", "-q", "main"]);
    assert_eq!(kit.landed("fresh"), Landed::Nothing);
    // Also without a reflog, as in worktrees of a bare repo.
    fs::remove_file(kit.shop.join(".git/logs/refs/heads/fresh")).unwrap();
    assert_eq!(kit.landed("fresh"), Landed::Nothing);
}

#[test]
fn squash_merged() {
    let kit = Kit::new();
    let path = kit.worktree_with_change("feature");
    write(&path, "new.txt", "new\n");
    kit.commit(&path, "second");
    change(&path, "cart.txt", 10, "rounded better");
    kit.commit(&path, "third");
    assert_eq!(kit.landed("feature"), open(3));
    kit.squash("feature");
    assert_eq!(kit.landed("feature"), Landed::Squashed);
    // Something else happens elsewhere, then in the same file.
    change(&kit.shop, "tax.txt", 5, "other");
    kit.commit(&kit.shop, "other");
    assert_eq!(kit.landed("feature"), Landed::Squashed);
    change(&kit.shop, "cart.txt", 25, "other");
    kit.commit(&kit.shop, "same file");
    assert_eq!(kit.landed("feature"), Landed::Squashed);
}

#[test]
fn squash_merged_and_then_changed_again() {
    let kit = Kit::new();
    let path = kit.worktree_with_change("feature");
    write(&path, "new.txt", "new\n");
    kit.commit(&path, "second");
    kit.squash("feature");
    for i in 0..12 {
        change(&kit.shop, "cart.txt", 10, &format!("rounded {i}"));
        write(&kit.shop, "new.txt", &format!("newer {i}\n"));
        kit.commit(&kit.shop, "same lines");
        assert_eq!(kit.landed("feature"), Landed::Squashed, "after {i} more commits");
    }
}

#[test]
fn squash_merged_and_reverted() {
    let kit = Kit::new();
    kit.worktree_with_change("feature");
    let squash = kit.squash("feature");
    kit.git(&kit.shop, &["revert", "--no-edit", &squash]);
    assert_eq!(kit.landed("feature"), open(1));
    // The same lines change once more, so merging it now would be a conflict.
    change(&kit.shop, "cart.txt", 10, "something else");
    kit.commit(&kit.shop, "same line");
    assert_eq!(kit.landed("feature"), open(1));
    // And landed after all.
    let revert = kit.git(&kit.shop, &["rev-parse", "HEAD~1"]);
    kit.git(&kit.shop, &["revert", "--no-edit", "HEAD"]);
    kit.git(&kit.shop, &["revert", "--no-edit", &revert]);
    assert_eq!(kit.landed("feature"), Landed::Squashed);
}

#[test]
fn squash_merged_and_reverted_by_hand_among_other_things() {
    let kit = Kit::new();
    let path = kit.worktree_with_change("feature");
    change(&path, "tax.txt", 3, "less");
    kit.commit(&path, "tax");
    kit.squash("feature");
    change(&kit.shop, "cart.txt", 10, "cart 10");
    change(&kit.shop, "cart.txt", 20, "unrelated");
    kit.commit(&kit.shop, "half of it back");
    change(&kit.shop, "tax.txt", 3, "tax 3");
    write(&kit.shop, "unrelated.txt", "x\n");
    kit.commit(&kit.shop, "the other half");
    assert_eq!(kit.landed("feature"), open(2));
}

#[test]
fn reverted_with_the_line_next_to_it_changed() {
    // To git both are in dispute with the branch, as if somebody had built on it.
    let kit = Kit::new();
    kit.worktree_with_change("at-once");
    kit.squash("at-once");
    change(&kit.shop, "cart.txt", 10, "cart 10");
    change(&kit.shop, "cart.txt", 11, "next to it");
    kit.commit(&kit.shop, "differently");
    assert_eq!(kit.landed("at-once"), open(1));

    let kit = Kit::new();
    let path = kit.worktree("in-steps");
    for line in [5, 10, 15] {
        change(&path, "cart.txt", line, "better");
    }
    kit.commit(&path, "better");
    kit.squash("in-steps");
    for line in [5, 10, 15] {
        change(&kit.shop, "cart.txt", line, &format!("cart {line}"));
        change(&kit.shop, "cart.txt", line + 1, "next to it");
        kit.commit(&kit.shop, "one step back");
    }
    assert_eq!(kit.landed("in-steps"), open(1));

    // Under another name, and then the file went as well.
    let kit = Kit::new();
    kit.worktree_with_change("renamed");
    kit.squash("renamed");
    kit.git(&kit.shop, &["mv", "cart.txt", "basket.txt"]);
    kit.commit(&kit.shop, "rename");
    assert_eq!(kit.landed("renamed"), Landed::Squashed);
    change(&kit.shop, "basket.txt", 10, "cart 10");
    kit.commit(&kit.shop, "take it back");
    kit.git(&kit.shop, &["rm", "-q", "basket.txt"]);
    kit.commit(&kit.shop, "no more baskets");
    assert_eq!(kit.landed("renamed"), open(1));

    // Working on what has landed is no revert, and neither is removing the file.
    let kit = Kit::new();
    kit.worktree_with_change("feature");
    kit.squash("feature");
    change(&kit.shop, "cart.txt", 10, "even better");
    change(&kit.shop, "cart.txt", 11, "next to it");
    kit.commit(&kit.shop, "polish");
    assert_eq!(kit.landed("feature"), Landed::Squashed);
    let path = kit.worktree("more");
    write(&path, "tax.txt", &(numbered(1..=30, "tax") + "one more\n"));
    kit.commit(&path, "one more");
    kit.squash("more");
    kit.git(&kit.shop, &["rm", "-q", "tax.txt"]);
    kit.commit(&kit.shop, "no more taxes");
    assert_eq!(kit.landed("more"), Landed::Squashed);
}

/// Many commits on `main`, each to another line of the same file.
fn busy_file(kit: &Kit, commits: usize) {
    let head = kit.git(&kit.shop, &["rev-parse", "HEAD"]);
    let text = fs::read_to_string(kit.shop.join("cart.txt")).unwrap();
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let mut input = String::new();
    for i in 0..commits {
        lines[14 + i % 16] = format!("busy {i}");
        let text = lines.join("\n") + "\n";
        input += &format!("commit refs/heads/main\ncommitter a <a@x> {} +0000\ndata 4\nbusy\n", kit.now());
        if i == 0 {
            input += &format!("from {head}\n");
        }
        input += &format!("M 100644 inline cart.txt\ndata {}\n{text}\n", text.len());
    }
    write(&kit.dir, "busy", &input);
    let mut import = Command::new("git");
    import.args(["fast-import", "--quiet"]).current_dir(&kit.shop).stdin(fs::File::open(kit.dir.join("busy")).unwrap());
    assert!(import.status().unwrap().success());
    kit.git(&kit.shop, &["reset", "-q", "--hard"]);
}

#[test]
fn a_file_that_everybody_edits() {
    let kit = Kit::new();
    kit.worktree_with_change("landed");
    let path = kit.worktree_with_change("open");
    change(&path, "cart.txt", 11, "also here");
    kit.commit(&path, "more");
    busy_file(&kit, 40);
    let squash = kit.squash("landed");
    busy_file(&kit, 600);
    // Now merging any of them would be a conflict.
    change(&kit.shop, "cart.txt", 10, "rounded and more");
    kit.commit(&kit.shop, "same line");
    assert_eq!(kit.landed("landed"), Landed::Squashed);
    assert_eq!(kit.look("open").commits[0].subject, "more");
    kit.git(&kit.shop, &["revert", "--no-edit", "HEAD"]);
    kit.git(&kit.shop, &["revert", "--no-edit", &squash]);
    busy_file(&kit, 100);
    change(&kit.shop, "cart.txt", 9, "next to it");
    kit.commit(&kit.shop, "same place");
    assert_eq!(kit.landed("landed"), open(1));
}

#[test]
fn landed_files_that_moved_are_not_gone() {
    let kit = Kit::new();
    let path = kit.worktree("feature");
    write(&path, "pages/new.txt", &numbered(1..=40, "page"));
    change(&path, "cart.txt", 1, "link to the page");
    kit.commit(&path, "a page");
    kit.squash("feature");
    fs::create_dir_all(kit.shop.join("views")).unwrap();
    kit.git(&kit.shop, &["mv", "pages/new.txt", "views/page.txt"]);
    change(&kit.shop, "views/page.txt", 3, "moved and edited");
    kit.commit(&kit.shop, "move");
    assert_eq!(kit.landed("feature"), Landed::Squashed);
    // Deleting it is another matter.
    kit.git(&kit.shop, &["rm", "-q", "views/page.txt"]);
    kit.commit(&kit.shop, "delete");
    assert_eq!(kit.landed("feature"), open(1));
}

#[test]
fn a_change_to_a_file_that_was_renamed_and_then_reverted() {
    let kit = Kit::new();
    kit.worktree_with_change("feature");
    kit.squash("feature");
    kit.git(&kit.shop, &["mv", "cart.txt", "basket.txt"]);
    kit.commit(&kit.shop, "rename");
    assert_eq!(kit.landed("feature"), Landed::Squashed);
    change(&kit.shop, "basket.txt", 10, "cart 10");
    kit.commit(&kit.shop, "take it back");
    assert_eq!(kit.landed("feature"), open(1));
    change(&kit.shop, "basket.txt", 10, "something else");
    kit.commit(&kit.shop, "and change it");
    assert_eq!(kit.landed("feature"), open(1));
}

#[test]
fn a_branch_that_took_everything_back() {
    let kit = Kit::new();
    let path = kit.worktree_with_change("tried");
    kit.git(&path, &["revert", "--no-edit", "HEAD"]);
    assert_eq!(kit.landed("tried"), open(2));
    let empty = kit.worktree("empty");
    kit.commit(&empty, "only words");
    assert_eq!(kit.landed("empty"), open(1));
}

#[test]
fn no_common_history() {
    let kit = Kit::new();
    let path = kit.worktree("pages");
    kit.git(&path, &["checkout", "-q", "--orphan", "other"]);
    kit.commit(&path, "from nowhere");
    assert_eq!(kit.landed("pages"), open(1));
    assert_eq!(kit.look("pages").commits[0].subject, "from nowhere");
}

#[test]
fn small_edits_that_look_alike() {
    let kit = Kit::new();
    let block = "if ready {\n    a();\n    b();\n    return false;\n    c();\n    d();\n}\n";
    write(&kit.shop, "same.txt", &block.repeat(5));
    kit.commit(&kit.shop, "repetitive");
    let path = kit.worktree("flip");
    change(&path, "same.txt", 4, "    return true;");
    kit.commit(&path, "flip the first");
    // The base does the same to the fourth, and something else to the first.
    change(&kit.shop, "same.txt", 25, "    return true;");
    kit.commit(&kit.shop, "flip the fourth");
    change(&kit.shop, "same.txt", 4, "    return maybe;");
    kit.commit(&kit.shop, "not sure about the first");
    assert_eq!(kit.landed("flip"), open(1));
}

#[test]
fn attributes_do_not_decide() {
    let kit = Kit::new();
    write(&kit.shop, ".gitattributes", "*.txt merge=ours\n");
    kit.commit(&kit.shop, "attributes");
    kit.git(&kit.shop, &["config", "merge.ours.driver", "true"]);
    kit.worktree_with_change("feature");
    change(&kit.shop, "cart.txt", 20, "other");
    kit.commit(&kit.shop, "same file");
    assert_eq!(kit.landed("feature"), open(1));
}

#[test]
fn rebased_and_merged() {
    let kit = Kit::new();
    let path = kit.worktree_with_change("feature");
    change(&path, "tax.txt", 3, "less");
    kit.commit(&path, "tax");
    let commits = [kit.git(&path, &["rev-parse", "HEAD~1"]), kit.git(&path, &["rev-parse", "HEAD"])];
    change(&kit.shop, "cart.txt", 28, "other");
    kit.commit(&kit.shop, "other");
    // One of them is on the base, and built upon, before the second gets there.
    kit.git(&kit.shop, &["cherry-pick", &commits[0]]);
    let worktree = kit.look("feature");
    assert_eq!(worktree.landed, open(1));
    assert_eq!(worktree.commits[0].subject, "tax");
    change(&kit.shop, "cart.txt", 10, "rounded and more");
    kit.commit(&kit.shop, "same line");
    assert!(!kit.landed("feature").is_safe());
    kit.git(&kit.shop, &["cherry-pick", &commits[1]]);
    assert_eq!(kit.landed("feature"), Landed::Squashed);
    // Taking one of the two back opens it again.
    kit.git(&kit.shop, &["revert", "--no-edit", "HEAD"]);
    assert!(!kit.landed("feature").is_safe());
}

#[test]
fn work_that_went_on_after_landing() {
    let kit = Kit::new();
    let path = kit.worktree_with_change("feature");
    change(&path, "cart.txt", 12, "also");
    kit.commit(&path, "second");
    kit.squash("feature");
    change(&path, "tax.txt", 3, "less");
    kit.commit(&path, "follow-up");
    let worktree = kit.look("feature");
    assert_eq!(worktree.landed, open(1));
    assert_eq!(worktree.commits.len(), 1);
    assert_eq!(worktree.commits[0].subject, "follow-up");
}

#[test]
fn brought_up_to_date_after_landing() {
    let kit = Kit::new();
    let path = kit.worktree_with_change("feature");
    kit.squash("feature");
    change(&kit.shop, "tax.txt", 5, "other");
    kit.commit(&kit.shop, "other");
    kit.git(&path, &["merge", "-q", "--no-edit", "main"]);
    assert_eq!(kit.landed("feature"), Landed::Squashed);
    change(&kit.shop, "cart.txt", 10, "rounded and more");
    kit.commit(&kit.shop, "same line");
    assert_eq!(kit.landed("feature"), Landed::Squashed);
    change(&path, "tax.txt", 20, "new");
    kit.commit(&path, "and on");
    let worktree = kit.look("feature");
    assert_eq!((worktree.landed, worktree.commits.len()), (open(1), 1));
}

#[test]
fn a_branch_on_top_of_another() {
    let kit = Kit::new();
    kit.worktree_with_change("one");
    let two = kit.dir.join("two");
    kit.git(&kit.shop, &["worktree", "add", "-q", "-b", "two", two.to_str().unwrap(), "one"]);
    change(&two, "tax.txt", 3, "less");
    kit.commit(&two, "on top");
    assert_eq!(kit.landed("two"), open(2));
    kit.squash("one");
    assert_eq!(kit.landed("one"), Landed::Squashed);
    assert_eq!(kit.landed("two"), open(1));
}

/// `shop` becomes a clone of `origin.git`.
fn with_remote(kit: &Kit) {
    kit.git(&kit.dir, &["clone", "-q", "--bare", "shop", "origin.git"]);
    kit.git(&kit.shop, &["remote", "add", "origin", "../origin.git"]);
    kit.git(&kit.shop, &["fetch", "-q", "origin"]);
    kit.git(&kit.shop, &["remote", "set-head", "origin", "main"]);
    kit.git(&kit.shop, &["branch", "-q", "--set-upstream-to=origin/main", "main"]);
}

#[test]
fn landed_at_the_remote_or_only_here() {
    let kit = Kit::new();
    with_remote(&kit);
    kit.worktree_with_change("theirs");
    kit.worktree("ours");
    let ours = kit.dir.join("ours");
    change(&ours, "tax.txt", 3, "less");
    kit.commit(&ours, "tax");
    // Landed at the remote, and the main checkout has not been updated since.
    kit.squash("theirs");
    kit.git(&kit.shop, &["push", "-q", "origin", "main"]);
    kit.git(&kit.shop, &["reset", "-q", "--hard", "HEAD~1"]);
    assert_eq!(kit.landed("theirs"), Landed::Squashed);
    assert_eq!(kit.landed("ours"), open(1));
    let (repo, worktrees) = kit.inspect();
    assert_eq!((repo.base.as_str(), worktrees[0].behind), ("main", 1));
    assert_eq!(worktrees[0].landed, Landed::Base);
    // Landed here and not pushed: both sides now have something of their own.
    kit.squash("ours");
    assert_eq!(kit.landed("ours"), Landed::Squashed);
    assert_eq!(kit.landed("theirs"), Landed::Squashed);
}

#[test]
fn an_old_local_base_does_not_hide_a_revert() {
    let kit = Kit::new();
    with_remote(&kit);
    kit.worktree_with_change("feature");
    let squash = kit.squash("feature");
    kit.git(&kit.shop, &["revert", "--no-edit", &squash]);
    kit.git(&kit.shop, &["push", "-q", "origin", "main"]);
    kit.git(&kit.shop, &["reset", "-q", "--hard", &squash]);
    assert_eq!(kit.landed("feature"), open(1));
}

#[test]
fn no_commits_yet() {
    let kit = Kit::empty();
    kit.git(&kit.dir, &["init", "-q", "-b", "main", "shop"]);
    write(&kit.shop, "a.txt", "a");
    let (repo, worktrees) = kit.inspect();
    assert_eq!((repo.base.as_str(), repo.branches.len()), ("main", 0));
    assert_eq!(worktrees[0].landed, Landed::Unborn);
    assert_eq!(worktrees[0].changes.len(), 1);
    assert_eq!(worktrees[0].trouble, None);
}

#[test]
fn a_missing_commit_is_trouble_for_that_branch_alone() {
    let kit = Kit::new();
    kit.worktree_with_change("whole");
    let path = kit.worktree_with_change("broken");
    change(&path, "cart.txt", 11, "more");
    kit.commit(&path, "more");
    let lost = kit.git(&path, &["rev-parse", "HEAD~1"]);
    fs::remove_file(kit.shop.join(".git/objects").join(&lost[..2]).join(&lost[2..])).unwrap();
    let (_, worktrees) = kit.inspect();
    let find = |name: &str| worktrees.iter().find(|w| w.name == name).unwrap();
    assert_eq!(find("broken").landed, Landed::Unknown);
    assert!(find("broken").trouble.is_some());
    assert_eq!((find("whole").landed.clone(), find("whole").trouble.clone()), (open(1), None));
}

#[test]
fn a_shallow_clone() {
    let kit = Kit::new();
    for i in 0..5 {
        write(&kit.shop, "more.txt", &format!("{i}\n"));
        kit.commit(&kit.shop, "more");
    }
    let url = format!("file://{}", kit.shop.display());
    kit.git(&kit.dir, &["clone", "-q", "--depth=2", &url, "copy"]);
    let path = kit.dir.join("work");
    kit.git(&kit.dir.join("copy"), &["worktree", "add", "-q", "-b", "work", path.to_str().unwrap()]);
    change(&path, "cart.txt", 10, "rounded");
    kit.commit(&path, "round");
    let (_, worktrees) = inspect(&kit.dir.join("copy/.git"), kit.now()).unwrap();
    assert_eq!((&worktrees[1].landed, &worktrees[1].trouble), (&open(1), &None));
}

// ------------------------------------------------------- without `merge-tree`

#[test]
fn an_older_git() {
    use super::bench::Bench;
    use super::command::Scratch;
    use super::landed::{fates, Fate};
    use std::time::{Duration, Instant};

    let kit = Kit::new();
    let fate = |name: &str| {
        let scratch = Scratch::new().unwrap_or_else(|t| panic!("{}", t.0));
        let head = kit.git(&kit.shop, &["rev-parse", name]);
        let base = kit.git(&kit.shop, &["rev-parse", "main"]);
        let until = Instant::now() + Duration::from_secs(20);
        let mut bench = Bench::new(&kit.shop.join(".git"), &scratch, &head, until).unwrap();
        (bench.merges, bench.picks) = (false, false);
        match fates(&bench, &[base], std::slice::from_ref(&head), until).remove(&head).unwrap().unwrap() {
            Fate::Merged => Landed::Merged,
            Fate::Squashed => Landed::Squashed,
            Fate::Open(commits) => open(commits.len()),
        }
    };
    let path = kit.worktree_with_change("feature");
    write(&path, "new.txt", "new\n");
    kit.commit(&path, "second");
    assert_eq!(fate("feature"), open(2));
    let squash = kit.squash("feature");
    assert_eq!(fate("feature"), Landed::Squashed);
    change(&kit.shop, "cart.txt", 10, "rounded and more");
    kit.commit(&kit.shop, "same line");
    assert_eq!(fate("feature"), Landed::Squashed);
    kit.git(&kit.shop, &["revert", "--no-edit", "HEAD"]);
    kit.git(&kit.shop, &["revert", "--no-edit", &squash]);
    assert_eq!(fate("feature"), open(2));
    // Taken back by hand, among other things.
    kit.squash("feature");
    change(&kit.shop, "cart.txt", 10, "cart 10");
    change(&kit.shop, "cart.txt", 20, "unrelated");
    fs::remove_file(kit.shop.join("new.txt")).unwrap();
    kit.commit(&kit.shop, "back");
    assert_eq!(fate("feature"), open(2));
    // One commit after the other, and the file goes on changing.
    for commit in ["feature~1", "feature"] {
        kit.git(&kit.shop, &["cherry-pick", commit]);
        change(&kit.shop, "cart.txt", 25, commit);
        kit.commit(&kit.shop, "and more");
    }
    assert_eq!(fate("feature"), Landed::Squashed);
}

// ---------------------------------------------------------- the rest of a worktree

#[test]
fn changes_are_complete_and_leave_out_other_worktrees() {
    let kit = Kit::new();
    let inside = kit.shop.join(".claude/worktrees/inside");
    kit.git(&kit.shop, &["worktree", "add", "-q", "-b", "inside", inside.to_str().unwrap()]);
    let odd = "odd \"name\"\twith\nbreaks and ünicode.txt";
    write(&inside, odd, "x");
    change(&inside, "cart.txt", 1, "edited");
    fs::remove_file(inside.join("tax.txt")).unwrap();
    for i in 0..30 {
        write(&inside, &format!("notes/{i}.txt"), "x");
    }
    let (_, worktrees) = kit.inspect();
    assert_eq!((worktrees[0].is_main, worktrees[0].changes.len()), (true, 0));
    let changes = &worktrees[1].changes;
    assert_eq!(changes.len(), 33);
    let code = |path: &str| changes.iter().find(|c| c.path == path).unwrap().code.as_str();
    assert_eq!((code(odd), code("cart.txt"), code("tax.txt")), ("??", " M", " D"));
}

#[test]
fn hand_made_files_that_git_ignores() {
    let kit = Kit::new();
    write(&kit.shop, "mix.exs", "defmodule Shop.MixProject do");
    write(&kit.shop, ".git/info/exclude", "/deps/\n");
    kit.commit(&kit.shop, "mix");
    write(&kit.shop, ".env", "KEY=1\n");
    write(&kit.shop, ".env.local", "KEY=1\n");
    let path = kit.worktree("feature");
    assert!(kit.look("feature").local_files.is_empty());
    write(&path, ".env", "KEY=1\n");
    write(&path, ".env.local", "KEY=2\n");
    write(&path, ".env.test", "");
    write(&path, "dev.db", "rows");
    write(&path, "npm-debug.log", "noise");
    write(&path, "node_modules/a/.env", "noise");
    write(&path, "target/debug/x.db", "noise");
    write(&path, "data/import.csv", "1;2");
    write(&path, "data/__pycache__/x.db", "noise");
    write(&path, "data/run", "\u{7f}ELF....");
    write(&path, "data/env/pyvenv.cfg", "noise");
    write(&path, "data/env/lib/x.py", "noise");
    write(&path, "data/debug/CMakeCache.txt", "noise");
    write(&path, "data/debug/Makefile", "noise");
    write(&path, "deps/jason/mix.exs", "noise");
    // Made with `python -m venv .`, right next to the work.
    write(&path, "data/tool/pyvenv.cfg", "");
    write(&path, "data/tool/main.py", "work");
    // A download is not.
    for place in ["data/download", "download"] {
        kit.git(&kit.dir, &["clone", "-q", "shop", path.join(place).to_str().unwrap()]);
    }
    let clone = path.join("data/clone");
    kit.git(&path, &["init", "-q", clone.to_str().unwrap()]);
    let feature = kit.look("feature");
    assert_eq!(feature.changes, []);
    let found = feature.local_files;
    let expected = [".env.local", "data/clone", "data/import.csv", "data/tool/main.py", "dev.db"].map(PathBuf::from);
    assert_eq!(found, expected);
    for i in 0..2500 {
        write(&path, &format!("data/{i}.json"), "{}");
    }
    assert_eq!(kit.look("feature").local_files, [".env.local", "data", "dev.db"].map(PathBuf::from));
}

#[test]
fn a_build_folder_that_the_project_has_files_in_is_not_generated() {
    let kit = Kit::new();
    write(&kit.shop, ".gitignore", ".env*\n*.js\nnode_modules/\ndist/*\n!dist/.gitkeep\n");
    write(&kit.shop, "build/release.sh", "make\n");
    write(&kit.shop, "vendor/lib/lib.go", "package lib\n");
    write(&kit.shop, "dist/.gitkeep", "");
    kit.commit(&kit.shop, "scripts");
    let path = kit.worktree("feature");
    write(&path, "build/.env.release", "KEY=1\n");
    write(&path, "build/node_modules/a/.env", "noise");
    write(&path, "vendor/lib/.env", "KEY=1\n");
    // This one is only kept so that it exists.
    write(&path, "dist/bundle.js", "noise");
    assert_eq!(kit.look("feature").local_files, ["build/.env.release", "vendor/lib/.env"].map(PathBuf::from));
}

#[test]
fn edits_that_git_was_told_not_to_mention() {
    let kit = Kit::new();
    let path = kit.worktree("feature");
    kit.git(&path, &["update-index", "--skip-worktree", "cart.txt"]);
    kit.git(&path, &["update-index", "--assume-unchanged", "tax.txt"]);
    assert!(kit.look("feature").local_files.is_empty());
    change(&path, "cart.txt", 3, "only here");
    change(&path, "tax.txt", 3, "only here");
    let worktree = kit.look("feature");
    assert_eq!(worktree.changes.len(), 0);
    assert_eq!(worktree.local_files, ["cart.txt", "tax.txt"].map(PathBuf::from));
}

#[test]
fn edits_that_a_filter_hides() {
    let kit = Kit::new();
    let set = |name: &str, clean: &str, smudge: &str| {
        kit.git(&kit.shop, &["config", &format!("filter.{name}.clean"), clean]);
        kit.git(&kit.shop, &["config", &format!("filter.{name}.smudge"), smudge]);
    };
    set("strip", "sed -e /output/d", "cat");
    set("crypt", "tr a-z b-za", "tr b-za a-z");
    kit.git(&kit.shop, &["config", "filter.crypt.required", "true"]);
    // Would fetch it.
    set("annex", "sed -e /output/d", "touch fetched; cat");
    write(&kit.shop, ".gitattributes", "*.nb text filter=strip\n*.key filter=crypt\n*.bin filter=annex\n*.none filter=other\n");
    for file in ["my books/a b.nb", "ü.nb", "windows.nb", "same.nb", "secret.key", "large.bin", "x.none"] {
        write(&kit.shop, file, "code\n");
    }
    kit.commit(&kit.shop, "books");
    let path = kit.worktree("feature");
    assert_eq!(fs::read_to_string(path.join("secret.key")).unwrap(), "code\n");
    fs::remove_file(path.join("fetched")).unwrap();
    let nothing = kit.look("feature");
    assert_eq!((nothing.local_files, nothing.trouble), (vec![], None));

    write(&path, "my books/a b.nb", "code\noutput that took an hour\n");
    write(&path, "ü.nb", "output\ncode\n");
    write(&path, "windows.nb", "code\r\n");
    write(&path, "large.bin", "code\noutput\n");
    write(&path, "same.nb", "code\noutput\n");
    write(&kit.shop, "same.nb", "code\noutput\n");
    kit.git(&path, &["add", "-A"]);
    let found = kit.look("feature");
    assert_eq!((found.changes, found.trouble), (vec![], None));
    assert_eq!(found.local_files, ["my books/a b.nb", "ü.nb"].map(PathBuf::from));
    assert!(!path.join("fetched").exists());

    // One that has changed is named once. And in doubt, it is only here.
    write(&path, "ü.nb", "more code\noutput\n");
    set("crypt", "tr a-z b-za", "false");
    write(&kit.shop, "secret.key", "another\n");
    let found = kit.look("feature");
    assert_eq!((found.changes.len(), found.trouble), (1, None));
    assert_eq!(found.local_files, ["my books/a b.nb", "secret.key"].map(PathBuf::from));

    // Only this worktree has the filter.
    kit.git(&kit.shop, &["config", "extensions.worktreeConfig", "true"]);
    kit.git(&path, &["config", "--worktree", "filter.other.clean", "sed -e /output/d"]);
    write(&path, "x.none", "code\noutput\n");
    kit.git(&path, &["add", "x.none"]);
    assert_eq!(kit.look("feature").local_files, ["my books/a b.nb", "secret.key", "x.none"].map(PathBuf::from));
}

#[test]
fn commits_in_a_submodule_that_exist_nowhere_else() {
    let kit = Kit::new();
    kit.git(&kit.dir, &["clone", "-q", "--bare", "shop", "library.git"]);
    kit.git(&kit.shop, &["submodule", "add", "-q", "../library.git", "library"]);
    kit.commit(&kit.shop, "use the library");
    let path = kit.worktree("feature");
    kit.git(&path, &["submodule", "update", "-q", "--init"]);
    assert_eq!(kit.look("feature").trouble, None);
    let inner = path.join("library");
    write(&inner, "a.txt", "a");
    assert_eq!(kit.look("feature").changes.len(), 1);
    // Git says nothing about these two.
    write(&inner, ".env", "KEY=1");
    kit.git(&inner, &["update-index", "--assume-unchanged", "tax.txt"]);
    change(&inner, "tax.txt", 3, "only here");
    assert_eq!(kit.look("feature").local_files, ["library/.env", "library/tax.txt"].map(PathBuf::from));
    kit.commit(&inner, "in the library");
    kit.commit(&path, "newer library");
    kit.git(&kit.shop, &["merge", "-q", "feature"]);
    let worktree = kit.look("feature");
    assert_eq!((worktree.changes.len(), worktree.landed), (0, Landed::Unknown));
    assert_eq!(worktree.trouble.unwrap(), "commits in library that were never pushed");
    // The submodule is a repo as well, with its own idea of where its files are.
    let id = kit.shop.join(".git/modules/library");
    let (repo, worktrees) = inspect(&id, kit.now()).unwrap();
    assert_eq!((repo.name.as_str(), &worktrees[0].path), ("library", &kit.shop.join("library")));
}

#[test]
fn nothing_checked_out_by_name() {
    let kit = Kit::new();
    let path = kit.dir.join("loose");
    kit.git(&kit.shop, &["worktree", "add", "-q", "--detach", path.to_str().unwrap()]);
    let worktree = kit.look("loose");
    assert_eq!((worktree.branch, worktree.landed), (None, Landed::Nothing));
    change(&path, "cart.txt", 10, "rounded");
    kit.commit(&path, "round");
    assert_eq!(kit.landed("loose"), open(1));
    // Once a branch has it, it is not lost with the worktree.
    kit.git(&path, &["branch", "keep"]);
    assert_eq!(kit.landed("loose"), Landed::Nothing);
    assert_eq!(kit.branch("keep").landed, open(1));
}

#[test]
fn in_the_middle_of_something() {
    let kit = Kit::new();
    let path = kit.worktree_with_change("feature");
    change(&path, "tax.txt", 3, "less");
    kit.commit(&path, "tax");
    change(&kit.shop, "tax.txt", 3, "more");
    kit.commit(&kit.shop, "more tax");
    assert_eq!(kit.look("feature").midway, None);
    kit.try_git(&path, &["rebase", "main"]).unwrap_err();
    let worktree = kit.look("feature");
    assert_eq!((worktree.midway.as_deref(), worktree.branch.as_deref()), (Some("rebase"), Some("feature")));
    assert!(matches!(worktree.landed, Landed::Open { .. }));
    assert!(kit.inspect().0.branches.is_empty());
    kit.git(&path, &["rebase", "--abort"]);
    kit.try_git(&path, &["merge", "main"]).unwrap_err();
    assert_eq!(kit.look("feature").midway.as_deref(), Some("merge"));
    kit.git(&path, &["merge", "--abort"]);
    // The first of two is done, the other one is still to come.
    change(&kit.shop, "cart.txt", 3, "more");
    kit.commit(&kit.shop, "more cart");
    kit.try_git(&path, &["cherry-pick", "main~", "main"]).unwrap_err();
    kit.commit(&path, "both");
    assert_eq!(kit.look("feature").midway.as_deref(), Some("cherry-pick"));
}

#[test]
fn a_folder_that_is_gone_or_not_what_it_was() {
    let kit = Kit::new();
    let path = kit.shop.join("inside");
    kit.git(&kit.shop, &["worktree", "add", "-q", "-b", "inside", path.to_str().unwrap()]);
    change(&path, "cart.txt", 10, "rounded");
    kit.commit(&path, "round");
    let made = kit.look("inside").touched;
    fs::remove_dir_all(&path).unwrap();
    let ghost = kit.look("inside");
    assert_eq!((ghost.exists, &ghost.landed, &ghost.trouble), (false, &open(1), &None));
    assert_eq!((ghost.touched, ghost.path.as_path()), (made, path.as_path()));
    // Something else is there now, inside the main checkout: git would happily
    // answer for that.
    write(&path, "notes.txt", "mine");
    let stranger = kit.look("inside");
    assert_eq!((stranger.exists, stranger.landed), (true, Landed::Unknown));
    assert!(stranger.trouble.is_some());
    // A pinned one on a drive that is not there.
    fs::remove_dir_all(&path).unwrap();
    kit.git(&kit.shop, &["worktree", "lock", "--reason", "on a stick", "inside"]);
    assert_eq!(kit.look("inside").pinned.as_deref(), Some("on a stick"));
}

#[test]
fn a_disk_that_is_not_connected() {
    let kit = Kit::new();
    let root = kit.shop.join("root");
    write(&root, "mnt/usb/other/file", "");
    write(&root, "media/data/other/file", "");
    write(&root, "media/me/stick/other/file", "");
    fs::create_dir_all(root.join("mnt/empty")).unwrap();
    for (path, is) in [
        ("mnt/usb/wt/x", false), ("mnt/empty/wt/x", true), ("mnt/none/wt/x", true),
        ("media/data/x", false), ("media/none/x", true),
        ("media/me/stick/wt/x", false), ("media/me/none/wt/x", true), ("run/media/me/stick/x", true),
        ("home/me/none/wt/x", false),
    ] {
        assert_eq!(is_unplugged(&root.join(path), &root), is, "{path}");
    }
    // Git remembers where it was.
    kit.worktree("feature");
    assert!(!kit.look("feature").unplugged);
    write(&kit.shop, ".git/worktrees/feature/gitdir", "/mnt/no-such-disk/feature/.git\n");
    let away = kit.look("feature");
    assert_eq!((away.exists, away.unplugged), (false, true));
}

#[test]
fn when_it_was_last_touched() {
    let kit = Kit::new();
    let before = kit.now();
    let path = kit.worktree("feature");
    let made = kit.look("feature").touched;
    assert!((before..before + 120).contains(&made), "{made} {before}");
    change(&path, "cart.txt", 10, "rounded");
    let edited = made + 5000;
    set_time(&path.join("cart.txt"), edited);
    kit.clock.store(edited + 100, Ordering::Relaxed);
    assert_eq!(kit.look("feature").touched, edited);
    let file = path.join("cart.txt");
    set_time(&file, edited + 1_000_000);
    assert_eq!(kit.look("feature").touched, kit.now());
}

#[test]
fn an_agent_that_only_talks_is_a_sign_of_life() {
    let kit = Kit::new();
    let projects = kit.dir.join("projects");
    let path = Path::new("/home/me/shop/.claude/worktrees/fix_it");
    assert_eq!(super::git::last_conversation_in(&projects, path), 0);
    let folder = projects.join("-home-me-shop--claude-worktrees-fix-it");
    write(&folder, "old.jsonl", "");
    write(&folder, "new.jsonl", "");
    write(&folder, "notes.txt", "");
    set_time(&folder.join("old.jsonl"), 1000);
    set_time(&folder.join("new.jsonl"), 2000);
    assert_eq!(super::git::last_conversation_in(&projects, path), 2000);
}

#[test]
fn a_git_that_hangs_is_given_up_on() {
    use super::command::{Git, Scratch};
    let kit = Kit::new();
    let scratch = Scratch::new().unwrap();
    let start = std::time::Instant::now();
    let git = Git::checkout(&kit.shop, &scratch, start + std::time::Duration::from_millis(200));
    assert!(git.read(["-c", "alias.nap=!sleep 30", "nap"]).is_err());
    assert!(git.is_late());
    assert!(git.read(["status"]).is_err());
    assert!(start.elapsed().as_secs() < 5);
}

#[test]
fn what_an_earlier_cure_left_behind_is_removed() {
    let kit = Kit::empty();
    let temp = kit.dir.join("temp");
    let alive = format!("cure-{}-7", std::process::id());
    // No process has a number this high.
    let names = ["cure-4294967290-0", "cure-4294967290-1", "cure-4294967290-x", "cure-notes", "other-4294967290-0", &alive];
    for name in names {
        write(&temp.join(name), "file", "");
        let when = if name.ends_with("-1") { std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() as Epoch } else { 1_600_000_000 };
        set_time(&temp.join(name), when);
    }
    super::command::sweep(&temp);
    let mut left: Vec<String> =
        fs::read_dir(&temp).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    left.sort();
    let mut expected = names[1..].to_vec();
    expected.sort();
    assert_eq!(left, expected);
}

fn set_time(path: &Path, when: Epoch) {
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(when as u64);
    fs::File::open(path).unwrap().set_modified(time).unwrap();
}

// ------------------------------------------------------------ the whole repo

#[test]
fn branches_that_are_not_checked_out() {
    let kit = Kit::new();
    for (name, land) in [("merged", "merge"), ("squashed", "squash"), ("open", "")] {
        let path = kit.worktree(name);
        write(&path, &format!("{name}.txt"), name);
        kit.commit(&path, name);
        match land {
            "merge" => drop(kit.git(&kit.shop, &["merge", "-q", "--no-ff", name])),
            "squash" => drop(kit.squash(name)),
            _ => {}
        }
        kit.git(&kit.shop, &["worktree", "remove", path.to_str().unwrap()]);
    }
    kit.git(&kit.shop, &["branch", "unused"]);
    kit.worktree("in-use");
    let (repo, _) = kit.inspect();
    let mut found: Vec<_> = repo.branches.iter().map(|b| (b.name.as_str(), b.landed.clone())).collect();
    found.sort_by_key(|(name, _)| name.to_string());
    let expected =
        [("merged", Landed::Merged), ("open", open(1)), ("squashed", Landed::Squashed), ("unused", Landed::Nothing)];
    assert_eq!(found, expected);
    assert!(repo.branches.iter().all(|b| b.last_commit > START && b.sha.len() == 40));
}

#[test]
fn a_bare_repo_with_worktrees() {
    let kit = Kit::new();
    kit.git(&kit.dir, &["clone", "-q", "--bare", "shop", "store/.bare"]);
    let id = kit.dir.join("store/.bare");
    for (name, args) in [("main", &["main"][..]), ("feature", &["-b", "feature"][..])] {
        let path = kit.dir.join("store").join(name);
        kit.git(&id, &[&["worktree", "add", "-q", path.to_str().unwrap()], args].concat());
    }
    write(&kit.dir.join("store/main"), ".env", "KEY=1\n");
    write(&kit.dir.join("store/feature"), ".env", "KEY=1\n");
    let (repo, worktrees) = inspect(&id, kit.now()).unwrap();
    assert_eq!((repo.name.as_str(), repo.bare, &repo.main), ("store", true, &id));
    assert_eq!(worktrees.len(), 2);
    let find = |name: &str| worktrees.iter().find(|w| w.name == name).unwrap();
    assert_eq!(find("main").landed, Landed::Base);
    assert_eq!(find("feature").landed, Landed::Nothing);
    // There is no main checkout that could have the same file.
    assert_eq!(find("feature").local_files, [PathBuf::from(".env")]);
    assert!(worktrees.iter().all(|w| !w.is_main));
}

#[test]
fn the_base_may_have_another_name() {
    let kit = Kit::new();
    kit.git(&kit.shop, &["branch", "-m", "main", "hauptzweig"]);
    kit.worktree("feature");
    let (repo, worktrees) = kit.inspect();
    assert_eq!((repo.base.as_str(), &worktrees[0].landed), ("hauptzweig", &Landed::Base));
    // The remote knows better than the usual names.
    kit.git(&kit.shop, &["branch", "main"]);
    kit.git(&kit.dir, &["clone", "-q", "--bare", "shop", "origin.git"]);
    kit.git(&kit.shop, &["remote", "add", "origin", "../origin.git"]);
    kit.git(&kit.shop, &["fetch", "-q"]);
    kit.git(&kit.shop, &["remote", "set-head", "origin", "hauptzweig"]);
    assert_eq!(kit.inspect().0.base, "hauptzweig");
}

#[test]
fn not_a_repo() {
    let kit = Kit::empty();
    assert!(inspect(&kit.dir, 0).is_none());
    assert!(inspect(&kit.dir.join("nowhere"), 0).is_none());
    // Looks like one, but git does not agree.
    fs::create_dir_all(kit.dir.join("shop/.git/objects")).unwrap();
    write(&kit.shop, ".git/HEAD", "nonsense");
    let (repo, worktrees) = kit.inspect();
    assert_eq!(repo.name, "shop");
    assert_eq!(worktrees[0].landed, Landed::Unknown);
    assert!(worktrees[0].trouble.is_some());
}

// ---------------------------------------------------------------- promises

/// Every file and folder with its size, its time to the nanosecond, and its content.
/// Without the times inside .git: git dates an object anew when it comes across it
/// again, which harms nobody.
fn listing(dir: &Path) -> Vec<String> {
    use std::os::unix::fs::MetadataExt;
    let mut found = vec![];
    let mut open = vec![dir.to_path_buf()];
    while let Some(dir) = open.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let (path, meta) = (entry.path(), entry.metadata().unwrap());
            let content = if meta.is_file() { fs::read(&path).unwrap() } else { vec![] };
            let is_git = path.components().any(|c| c.as_os_str() == ".git");
            let time = if is_git { (0, 0) } else { (meta.mtime(), meta.mtime_nsec()) };
            let line = (path.display(), meta.size(), time, meta.ino(), content);
            found.push(format!("{line:?}"));
            if meta.is_dir() {
                open.push(path);
            }
        }
    }
    found.sort();
    found
}

#[test]
fn looking_changes_nothing() {
    let kit = Kit::new();
    with_remote(&kit);
    let path = kit.worktree_with_change("conflict");
    write(&path, "new.txt", "new\n");
    kit.commit(&path, "new");
    kit.worktree_with_change("open");
    kit.squash("conflict");
    change(&kit.shop, "cart.txt", 10, "again");
    kit.commit(&kit.shop, "again");
    change(&path, "tax.txt", 3, "dirty");
    write(&path, ".env", "KEY=1");
    // A file that has only been touched makes git want to refresh its index.
    set_time(&path.join("cart.txt"), START);
    set_time(&kit.shop.join("cart.txt"), START);

    write(&path, "target/CACHEDIR.TAG", &"x".repeat(2 << 20));
    let inner = path.join("target/inner");
    kit.git(&kit.dir, &["clone", "-q", "shop", inner.to_str().unwrap()]);
    set_time(&inner.join("cart.txt"), START);
    write(&kit.shop, ".git/info/attributes", "notes.nb filter=strip\n");
    kit.git(&kit.shop, &["config", "filter.strip.clean", "sed -e /output/d"]);
    write(&path, "notes.nb", "code\n");
    kit.commit(&path, "notes");
    write(&path, "notes.nb", "code\noutput\n");

    let look = || {
        let before = listing(&kit.dir);
        let (repo, worktrees) = kit.inspect();
        for worktree in &worktrees {
            assert_eq!(worktree.trouble, None);
            inspect_worktree(&repo, &worktree.path, kit.now());
            assert_eq!(super::disk::measure(&worktree.path, &[]).builds.len(), (worktree.name == "conflict") as usize);
        }
        let after = listing(&kit.dir);
        let differences: Vec<&String> = after.iter().filter(|l| !before.contains(l)).collect();
        assert!(before == after, "{differences:#?}");
    };
    look();
    // The same once more with other kinds of files in .git.
    kit.git(&path, &["update-index", "--split-index"]);
    kit.commit(&kit.shop, "another state, so that nothing is known already");
    kit.git(&kit.shop, &["gc", "-q"]);
    look();
}

#[test]
fn what_we_inherit_does_not_matter() {
    // Started from a git hook, say. Run a few tests again in such a place.
    let again = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "scan::tests::squash_merged_and_reverted", "scan::tests::changes_are_complete_and_leave_out_other_worktrees"])
        .env("GIT_DIR", "/nowhere")
        .env("GIT_INDEX_FILE", "/nowhere/index")
        .env("GIT_WORK_TREE", "/nowhere")
        .env("GIT_OBJECT_DIRECTORY", "/nowhere/objects")
        .env("LC_ALL", "de_DE.UTF-8")
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&again.stdout);
    assert!(again.status.success() && out.contains("2 passed"), "{out}");
}

/// For people: CURE_LOOK_AT=~/code/shop cargo test look_at -- --ignored --nocapture
#[test]
#[ignore]
fn look_at() {
    let scope = match std::env::var_os("CURE_LOOK_AT") {
        Some(path) => super::repos::Scope::Only(vec![path.into()]),
        None => super::repos::Scope::Everywhere,
    };
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() as Epoch;
    let mut ids = vec![];
    let start = std::time::Instant::now();
    super::repos::discover(&scope, &[], &mut |id| ids.push(id));
    println!("{} repos  ({:.2?})", ids.len(), start.elapsed());
    for id in ids {
        let start = std::time::Instant::now();
        let Some((repo, worktrees)) = inspect(&id, now) else {
            continue;
        };
        println!("\n{}  base {:?}  {}  ({:.2?})", repo.name, repo.base, id.display(), start.elapsed());
        let all: Vec<PathBuf> = worktrees.iter().map(|w| w.path.clone()).collect();
        for w in &worktrees {
            println!(
                "  {}  [{}]  {:?}  behind {}  touched {:.1}h ago{}{}{}{}",
                w.name,
                w.branch.as_deref().unwrap_or("-"),
                w.landed,
                w.behind,
                (now - w.touched) as f64 / 3600.0,
                if w.exists { "" } else { "  GONE" },
                w.pinned.as_ref().map(|p| format!("  pinned: {p}")).unwrap_or_default(),
                w.midway.as_ref().map(|m| format!("  midway: {m}")).unwrap_or_default(),
                w.trouble.as_ref().map(|t| format!("  TROUBLE: {t}")).unwrap_or_default(),
            );
            w.commits.iter().for_each(|c| println!("      {} {}", &c.sha[..7], c.subject));
            w.changes.iter().take(10).for_each(|c| println!("      {} {}", c.code, c.path));
            if !w.local_files.is_empty() {
                println!("      ignored, hand-made: {:?}", w.local_files);
            }
            let start = std::time::Instant::now();
            let nested: Vec<PathBuf> = all.iter().filter(|p| **p != w.path && p.starts_with(&w.path)).cloned().collect();
            let disk = super::disk::measure(&w.path, &nested);
            let builds: Vec<String> = disk.builds.iter().map(|b| format!("{} {} MB", b.name, b.bytes >> 20)).collect();
            println!("      {} MB  {builds:?}  ({:.0?})", disk.total >> 20, start.elapsed());
        }
        for b in &repo.branches {
            println!("  branch {}  {:?}", b.name, b.landed);
        }
    }
}
