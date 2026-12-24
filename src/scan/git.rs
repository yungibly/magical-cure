//! What git knows about a repo, its worktrees and its branches.

use super::workbench::Bench;
use super::command::{version, Answer, Git, Scratch, Trouble};
use super::landed::{fates, Fate};
use super::nested::{has_own_commits, is_download};
use super::{canonical, each, filters, holds_home, local};
use crate::model::{Branch, Change, Commit, Epoch, Landed, Repo, Worktree};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A repo that has not told us everything by then is in trouble.
const PATIENCE: Duration = Duration::from_secs(60);
/// Branches nobody has checked out can wait: what is not known by then stays
/// `Unknown`, and the next look carries on from there.
const BRANCH_PATIENCE: Duration = Duration::from_secs(3);
/// Where finished work usually ends up, if the remote does not say.
const USUAL_BASES: &[&str] = &["main", "master", "trunk", "develop"];

/// Read one repo completely (disk sizes excepted). None if it is not one (any more).
pub fn inspect(repo_id: &Path, now: Epoch) -> Option<(Repo, Vec<Worktree>)> {
    if !is_git_dir(repo_id) {
        return None;
    }
    let until = Instant::now() + PATIENCE;
    let survey = match Survey::read(repo_id, until) {
        Ok(survey) => survey,
        Err(trouble) => return Some(unreadable(repo_id, trouble)),
    };
    let all: Vec<&Record> = survey.records.iter().collect();
    let (worktrees, branches) = survey.look(&Scratch::new(), &all, true, now);
    let mut repo = survey.repo;
    repo.branches = branches;
    Some((repo, worktrees))
}

/// Read one worktree again, right before acting on it.
pub fn inspect_worktree(repo: &Repo, path: &Path, now: Epoch) -> Option<Worktree> {
    if !is_git_dir(&repo.id) {
        return None;
    }
    let survey = match Survey::read(&repo.id, Instant::now() + PATIENCE) {
        Ok(survey) => survey,
        Err(trouble) => {
            let (_, mut worktrees) = unreadable(&repo.id, trouble);
            let mut worktree = worktrees.pop()?;
            worktree.is_main = path == repo.main;
            worktree.name = file_name(path);
            worktree.exists = path.exists();
            worktree.path = path.to_path_buf();
            return Some(worktree);
        }
    };
    let path = canonical(path);
    let record = survey.records.iter().find(|r| r.path == path)?;
    survey.look(&Scratch::new(), &[record], false, now).0.pop()
}

fn is_git_dir(path: &Path) -> bool {
    path.join("HEAD").symlink_metadata().is_ok() && path.join("objects").is_dir()
}

/// Git will not talk about this repo at all. Better to show that than nothing.
fn unreadable(id: &Path, trouble: Trouble) -> (Repo, Vec<Worktree>) {
    let main = match id.file_name() {
        Some(name) if name == ".git" => id.parent().unwrap_or(id).to_path_buf(),
        _ => id.to_path_buf(),
    };
    let repo = Repo { id: id.to_path_buf(), name: repo_name(&main), main: main.clone(), ..Repo::default() };
    let worktree = Worktree {
        name: repo.name.clone(),
        path: main,
        repo: repo.id.clone(),
        is_main: true,
        exists: true,
        trouble: Some(trouble.0),
        ..Worktree::default()
    };
    (repo, vec![worktree])
}

// ------------------------------------------------------------- the whole repo

/// What one quick look at the refs and the list of worktrees tells.
struct Survey {
    repo: Repo,
    records: Vec<Record>,
    /// Local branches: name, commit, date.
    heads: Vec<(String, String, Epoch)>,
    /// The commits of the base branch here and at its remotes.
    bases: Vec<String>,
    /// What [`filters::names`] says.
    filters: HashSet<Vec<u8>>,
    until: Instant,
}

/// One entry of `git worktree list`.
#[derive(Default)]
struct Record {
    path: PathBuf,
    /// The git dir of this worktree. None if it could not be found.
    git_dir: Option<PathBuf>,
    /// Empty if there is no commit yet.
    head: String,
    branch: Option<String>,
    is_main: bool,
    pinned: Option<String>,
    midway: Option<String>,
}

impl Survey {
    fn read(id: &Path, until: Instant) -> Answer<Survey> {
        let git = Git::git_dir(id, until);
        let (refs, filters, list) = std::thread::scope(|scope| {
            let refs = scope.spawn(|| read_refs(&git));
            let filters = scope.spawn(|| filters::names(&git));
            let list = read_worktree_list(&git);
            (refs.join(), filters.join(), list)
        });
        let refs = refs.map_err(|_| Trouble("its branches could not be read".into()))??;
        let filters = filters.map_err(|_| Trouble("its settings could not be read".into()))??;
        let (bare, list) = list?;
        let mut list = list.into_iter();
        let first = list.next().ok_or_else(|| Trouble("git lists no checkout for it".into()))?;
        let main = match bare {
            true => id.to_path_buf(),
            // The main checkout of a submodule is somewhere else entirely, and git
            // only says so in the settings.
            false if first.path == id => worktree_setting(&git, id).unwrap_or(first.path),
            false => first.path,
        };
        let mut records = vec![];
        if !bare && main != id {
            records.push(Record { path: main.clone(), git_dir: Some(id.to_path_buf()), is_main: true, ..first });
        }
        let git_dirs = linked_git_dirs(id);
        records.extend(list.map(|record| {
            let path = canonical(&record.path);
            Record { git_dir: git_dirs.get(&path).cloned(), path, ..record }
        }));
        for record in &mut records {
            if let Some((what, branch)) = record.git_dir.as_deref().and_then(midway) {
                record.midway = Some(what);
                // While git rebases, nothing is checked out by name.
                record.branch = record.branch.take().or(branch);
            }
        }

        let base = refs.base(id);
        let bases = refs.tips(&git, &base);
        Ok(Survey {
            repo: Repo { id: id.to_path_buf(), name: repo_name(&main), main, bare, base, branches: vec![] },
            records,
            heads: refs.heads,
            bases,
            filters,
            until,
        })
    }

    /// Read `records`, and the branches that are not checked out if `branches`.
    fn look(&self, scratch: &Answer<Scratch>, records: &[&Record], branches: bool, now: Epoch) -> (Vec<Worktree>, Vec<Branch>) {
        let checked_out: HashSet<&str> = self.records.iter().filter_map(|r| r.branch.as_deref()).collect();
        let mut loose: Vec<_> = self.heads.iter().filter(|(name, ..)| branches && !checked_out.contains(name.as_str())).collect();
        loose.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));

        let (verdicts, files) = std::thread::scope(|scope| {
            let verdicts = scope.spawn(|| self.judge(scratch, records, &loose));
            let files = each(records, |record| {
                let broken = |trouble| Files { exists: true, trouble: Some(trouble), ..Files::default() };
                self.read_files(record, scratch).unwrap_or_else(broken)
            });
            (verdicts.join().unwrap_or_else(|_| Err(Trouble("cure stumbled over its history".into()))), files)
        });
        let verdicts = verdicts.unwrap_or_else(|trouble| Verdicts { trouble: Some(trouble), ..Verdicts::default() });

        let worktrees = records.iter().zip(files).map(|(record, files)| self.worktree(record, files, &verdicts, now)).collect();
        let branches = loose
            .into_iter()
            .map(|(name, sha, date)| {
                let (landed, ..) = self.landed(&verdicts, sha, Some(name), None);
                Branch { name: name.clone(), sha: sha.clone(), landed, last_commit: *date }
            })
            .collect();
        (worktrees, branches)
    }

    fn judge(&self, scratch: &Answer<Scratch>, records: &[&Record], loose: &[&(String, String, Epoch)]) -> Answer<Verdicts> {
        let mut verdicts = Verdicts::default();
        let Some(sample) = self.bases.first() else {
            return Ok(verdicts);
        };
        let bench = Bench::new(&self.repo.id, scratch.as_ref().map_err(Clone::clone)?, sample, self.until)?;
        // In the middle of a rebase the branch still has what is being rebased.
        let started = records.iter().filter(|r| r.midway.is_some()).filter_map(|r| self.tip(r.branch.as_deref()?));
        let mut heads: Vec<String> = records.iter().map(|r| r.head.clone()).chain(started.map(String::from)).collect();
        heads.retain(|h| !h.is_empty());
        let (found, behind) = std::thread::scope(|scope| {
            let found = scope.spawn(|| fates(&bench, &self.bases, &heads, self.until));
            let behind = each(&heads, |head| Some((head.clone(), bench.behind(&self.bases, head).ok()?)));
            (found.join().unwrap_or_default(), behind)
        });
        verdicts.fates = found;
        verdicts.behind = behind.into_iter().flatten().collect();

        let heads: Vec<String> = loose.iter().map(|(_, sha, _)| sha.clone()).collect();
        verdicts.fates.extend(fates(&bench, &self.bases, &heads, self.until.min(Instant::now() + BRANCH_PATIENCE)));

        let merged: HashSet<&str> =
            verdicts.fates.iter().filter(|(_, f)| **f == Ok(Fate::Merged)).map(|(head, _)| head.as_str()).collect();
        if !merged.is_empty() {
            verdicts.base_line = bench.on_direct_line(&self.bases, &merged);
        }
        Ok(verdicts)
    }

    /// The commits that are only here come with it.
    fn landed(
        &self,
        verdicts: &Verdicts,
        head: &str,
        branch: Option<&str>,
        git_dir: Option<&Path>,
    ) -> (Landed, Vec<Commit>, Option<Trouble>) {
        if head.is_empty() {
            return (Landed::Unborn, vec![], None);
        }
        if branch.is_some_and(|b| b == self.repo.base) {
            return (Landed::Base, vec![], None);
        }
        if self.bases.is_empty() {
            return (Landed::Unknown, vec![], Some(Trouble("there is no main branch to compare it with".into())));
        }
        match verdicts.fates.get(head) {
            Some(Ok(Fate::Merged)) => {
                let log = match (branch, git_dir) {
                    (Some(branch), _) => self.repo.id.join("logs/refs/heads").join(branch),
                    (None, Some(git_dir)) => git_dir.join("logs/HEAD"),
                    (None, None) => PathBuf::new(),
                };
                let nothing = verdicts.base_line.contains(head) && commits_made(&log).is_empty();
                (if nothing { Landed::Nothing } else { Landed::Merged }, vec![], None)
            }
            Some(Ok(Fate::Squashed)) => (Landed::Squashed, vec![], None),
            Some(Ok(Fate::Open(commits))) => {
                (Landed::Open { ahead: commits.len() }, commits.iter().take(20).cloned().collect(), None)
            }
            Some(Err(trouble)) => (Landed::Unknown, vec![], Some(trouble.clone())),
            None => (Landed::Unknown, vec![], Some(verdicts.trouble.clone().unwrap_or_else(Trouble::too_slow))),
        }
    }

    fn worktree(&self, record: &Record, files: Files, verdicts: &Verdicts, now: Epoch) -> Worktree {
        let branch = record.branch.as_deref();
        let (mut landed, mut commits, mut trouble) = self.landed(verdicts, &record.head, branch, record.git_dir.as_deref());
        match (branch, &landed) {
            // Its commits belong to a branch that stays when this is removed.
            (None, Landed::Open { .. }) if self.is_on_a_branch(&record.head) => {
                (landed, commits) = (Landed::Nothing, vec![]);
            }
            (Some(name), _) if record.midway.is_some() => match self.tip(name) {
                Some(tip) if tip != record.head && landed.is_safe() => {
                    (landed, commits, trouble) = self.landed(verdicts, tip, branch, None);
                }
                _ => {}
            },
            _ => {}
        }
        if files.trouble.is_some() {
            landed = Landed::Unknown;
            trouble = files.trouble.clone();
        }
        Worktree {
            path: record.path.clone(),
            repo: self.repo.id.clone(),
            name: file_name(&record.path),
            branch: record.branch.clone(),
            head: record.head.clone(),
            is_main: record.is_main,
            exists: files.exists,
            unplugged: files.unplugged,
            pinned: record.pinned.clone(),
            landed,
            behind: verdicts.behind.get(&record.head).copied().unwrap_or(0),
            commits,
            touched: self.touched(record, &files, now),
            changes: files.changes,
            local_files: files.local,
            disk: None,
            midway: record.midway.clone(),
            trouble: trouble.map(|t| t.0),
        }
    }

    fn tip(&self, branch: &str) -> Option<&str> {
        self.heads.iter().find(|(name, ..)| name == branch).map(|(_, sha, _)| sha.as_str())
    }

    fn is_on_a_branch(&self, commit: &str) -> bool {
        let args = ["for-each-ref", "--count=1", "--contains", commit, "--format=%(refname)", "refs/heads", "refs/remotes", "refs/tags"];
        Git::git_dir(&self.repo.id, self.until).read(args).is_ok_and(|out| !out.is_empty())
    }

    // ------------------------------------------------------------ one checkout

    fn read_files(&self, record: &Record, scratch: &Answer<Scratch>) -> Answer<Files> {
        let root = &record.path;
        match root.symlink_metadata() {
            Ok(_) => {}
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
                return Ok(Files { unplugged: is_unplugged(root, Path::new("/")), ..Files::default() });
            }
            Err(e) => return Err(Trouble(format!("its folder cannot be read: {e}"))),
        }
        if !record.is_main && !is_link_to(&root.join(".git"), record.git_dir.as_deref()) {
            return Err(Trouble("its folder no longer belongs to this repo".into()));
        }
        let scratch = scratch.as_ref().map_err(Clone::clone)?;
        let git = Git::checkout(root, scratch, self.until);
        let worktrees: Vec<PathBuf> = self.records.iter().map(|r| r.path.clone()).collect();
        if !record.is_main {
            let main = (!self.repo.bare).then_some(self.repo.main.as_path());
            return unsaved(root, &git, main, &worktrees, &self.filters, scratch);
        }
        // In a home folder everything is new.
        let (mut changes, _) = status(&git, !holds_home(root))?;
        changes.retain(|change| !worktrees.contains(&root.join(path_from(change.path.as_bytes()))));
        Ok(Files { exists: true, changes, ..Files::default() })
    }

    /// The newest sign of life.
    fn touched(&self, record: &Record, files: &Files, now: Epoch) -> Epoch {
        let mut signs = vec![last_conversation(&record.path)];
        signs.extend(self.heads.iter().find(|(_, sha, _)| *sha == record.head).map(|(.., date)| *date));
        if let Some(git_dir) = &record.git_dir {
            // Without a reflog, a file that is written once, when the worktree is made.
            let made = || modified(&git_dir.join(if record.is_main { "HEAD" } else { "commondir" }));
            signs.push(last_move(&git_dir.join("logs/HEAD")).unwrap_or_else(made));
        }
        signs.extend(files.changes.iter().take(5000).map(|change| {
            let path = record.path.join(path_from(change.path.as_bytes()));
            match path.symlink_metadata() {
                Ok(meta) => meta.mtime(),
                // Deleted: the folder remembers when.
                Err(_) => path.parent().map_or(0, modified),
            }
        }));
        signs.extend(files.local.iter().map(|path| modified(&record.path.join(path))));
        let newest = signs.into_iter().max().filter(|t| *t > 0).unwrap_or_else(|| modified(&record.path));
        // Some tools date files into the future.
        newest.min(now)
    }
}

#[derive(Default)]
struct Verdicts {
    fates: HashMap<String, Answer<Fate>>,
    behind: HashMap<String, usize>,
    /// Those of the merged heads that the base branch itself has been at.
    base_line: HashSet<String>,
    trouble: Option<Trouble>,
}

/// What is in a checkout and in no commit.
#[derive(Default)]
pub(super) struct Files {
    exists: bool,
    unplugged: bool,
    pub changes: Vec<Change>,
    pub local: Vec<PathBuf>,
    pub trouble: Option<Trouble>,
}

/// Was this on a disk that is not connected? Then the folder where that belongs is empty
/// or gone too: `/mnt/usb`, `/media/usb`, `/media/me/usb`, `/run/media/me/usb`, `/Volumes/usb`.
pub(super) fn is_unplugged(path: &Path, root: &Path) -> bool {
    let is_empty = |folder: &Path| folder.read_dir().map_or(true, |mut inside| inside.next().is_none());
    // `(place, max_depth, self_at_max)`: `/media` uses depth 1 or 2, so a
    // missing worktree directly inside a mounted `/media/<disk>/<wt>` (depth 2)
    // must not be mistaken for an unplugged `/media/<user>/<disk>`.
    [("mnt", 1usize, true), ("media", 2, false), ("run/media", 2, true), ("Volumes", 1, true)]
        .iter()
        .any(|&(place, max_depth, self_at_max)| {
            let base = root.join(place);
            path.ancestors().any(|folder| {
                let depth = folder.strip_prefix(&base).map_or(0, |rest| rest.iter().count());
                let allowed =
                    (1..=max_depth).contains(&depth) && (self_at_max || depth < max_depth || folder != path);
                allowed && is_empty(folder)
            })
        })
}

/// What would be lost with the checkout at `root`: what git calls a change, the
/// files it does not mention, and what else is in the way. `main` is a checkout
/// that has some of it as well, `worktrees` are looked at by themselves.
pub(super) fn unsaved(
    root: &Path,
    git: &Git,
    main: Option<&Path>,
    worktrees: &[PathBuf],
    filters: &HashSet<Vec<u8>>,
    scratch: &Scratch,
) -> Answer<Files> {
    let (mut changes, ignored) = status(git, true)?;
    changes.retain(|change| {
        let path = root.join(path_from(change.path.as_bytes()));
        // Git looks into every folder, except into other checkouts.
        !(change.path.ends_with('/') && (worktrees.contains(&path) || is_download(&path, root)))
    });
    let index = git.read(["ls-files", "-s", "-v", "-z"])?;
    let index = indexed(&index);
    let mut found = local::hand_made(root, &ignored, main, worktrees, &folders_of(&index));
    let mut trouble = None;
    // A worktree has the settings of its repo, and rarely some of its own. Any
    // other repo in it has all of its own.
    let has_own = |dir: PathBuf| dir.join("config.worktree").exists() || dir.join("config").exists();
    let own = read_link_file(&root.join(".git")).is_none_or(has_own).then(|| filters::names(git)).transpose()?;
    let mut altered = filters::altered(root, git, &index, own.as_ref().unwrap_or(filters))?;
    altered.retain(|path| !changes.iter().any(|c| Path::new(&c.path) == path) && !local::is_same_in(main, root, path));
    found.extend(altered);
    // Files git was told to stop looking at: it would never mention a change in them.
    let (repos, files): (Vec<_>, Vec<_>) = index.iter().partition(|f| f.mode == b"160000");
    for Indexed { path, sha, .. } in files.into_iter().filter(|f| f.hidden && root.join(f.path).is_file()) {
        let now = git.read([OsStr::new("hash-object"), OsStr::new("--"), path.as_os_str()])?;
        if now.trim_ascii() != *sha && !local::is_same_in(main, root, path) && !found.iter().any(|f| f == path) {
            found.push(path.to_path_buf());
        }
    }
    // Submodules keep their own commits, and git only compares where they are with
    // where they should be. Nor does it say what they ignore.
    for path in repos.into_iter().map(|f| f.path).filter(|p| root.join(p).join(".git").exists()) {
        let there = root.join(path);
        let link = there.join(".git");
        if has_own_commits(&read_link_file(&link).unwrap_or(link)) {
            trouble = Some(Trouble(format!("commits in {} that were never pushed", path.display())));
        }
        let main = main.map(|m| m.join(path));
        let inner = unsaved(&there, &git.elsewhere(&there, scratch), main.as_deref(), &[], filters, scratch)?;
        found.extend(inner.local.iter().map(|p| path.join(p)));
        trouble = trouble.or(inner.trouble);
    }
    Ok(Files { exists: true, changes, local: found, trouble, ..Files::default() })
}

/// Changes, and what git ignores. Folders of which all is ignored are one entry.
fn status(git: &Git, new_files: bool) -> Answer<(Vec<Change>, Vec<PathBuf>)> {
    let new = if new_files { ["--untracked-files=all", "--ignored=matching"] } else { ["--untracked-files=no", "--ignored=no"] };
    let out = git.read(["status", "--porcelain=v1", "-z", new[0], new[1], "--ignore-submodules=none", "--no-renames"])?;
    let (mut changes, mut ignored) = (vec![], vec![]);
    for entry in out.split(|b| *b == 0).filter(|e| e.len() > 3) {
        let (code, path) = (&entry[..2], &entry[3..]);
        match code {
            b"!!" => ignored.push(path_from(path)),
            _ => changes.push(Change {
                code: String::from_utf8_lossy(code).into_owned(),
                path: String::from_utf8_lossy(path).into_owned(),
            }),
        }
    }
    Ok((changes, ignored))
}

// ----------------------------------------------------------------------- refs

struct Refs {
    /// Name, commit, date.
    heads: Vec<(String, String, Epoch)>,
    /// `refs/remotes/...` -> commit. Only those that may be a base.
    remotes: HashMap<String, String>,
    /// Remote -> the name of its main branch.
    defaults: HashMap<String, String>,
    /// Branch -> the ref it follows.
    upstreams: HashMap<String, String>,
}

fn read_refs(git: &Git) -> Answer<Refs> {
    let mut args: Vec<String> = [
        "for-each-ref",
        "--format=%(refname)%00%(objectname)%00%(committerdate:unix)%00%(symref)%00%(upstream)",
        "refs/heads",
        "refs/remotes/*/HEAD",
    ]
    .map(String::from)
    .to_vec();
    args.extend(USUAL_BASES.iter().map(|b| format!("refs/remotes/*/{b}")));
    let out = git.read(&args)?;
    let mut refs = Refs { heads: vec![], remotes: HashMap::new(), defaults: HashMap::new(), upstreams: HashMap::new() };
    for line in String::from_utf8_lossy(&out).lines() {
        let parts: Vec<&str> = line.split('\0').collect();
        let [name, sha, date, target, upstream] = parts[..] else {
            continue;
        };
        if let Some(branch) = name.strip_prefix("refs/heads/") {
            refs.heads.push((branch.into(), sha.into(), date.parse().unwrap_or(0)));
            if !upstream.is_empty() {
                refs.upstreams.insert(branch.into(), upstream.into());
            }
            continue;
        }
        let Some((remote, rest)) = name.strip_prefix("refs/remotes/").and_then(|n| n.split_once('/')) else {
            continue;
        };
        if rest != "HEAD" {
            refs.remotes.insert(name.into(), sha.into());
        } else if let Some(default) = target.strip_prefix(&format!("refs/remotes/{remote}/")) {
            refs.defaults.insert(remote.into(), default.into());
            refs.remotes.insert(target.into(), sha.into());
        }
    }
    Ok(refs)
}

impl Refs {
    /// The branch that finished work ends up in.
    fn base(&self, id: &Path) -> String {
        if let Some(name) = self.defaults.get("origin").or_else(|| self.defaults.values().min()) {
            return name.clone();
        }
        let here = |name: &str| self.heads.iter().any(|(head, ..)| head == name);
        let at_remote = |name: &str| self.remotes.keys().any(|r| r.ends_with(&format!("/{name}")));
        if let Some(name) = USUAL_BASES.iter().find(|b| here(b)).or(USUAL_BASES.iter().find(|b| at_remote(b))) {
            return name.to_string();
        }
        // An unusual name. Then it is what the main checkout is on.
        let head = fs::read_to_string(id.join("HEAD")).unwrap_or_default();
        head.trim().strip_prefix("ref: refs/heads/").unwrap_or_default().to_string()
    }

    /// Where the base branch is, here and at the remotes it belongs to.
    fn tips(&self, git: &Git, base: &str) -> Vec<String> {
        if base.is_empty() {
            return vec![];
        }
        let mut tips: Vec<String> = self.heads.iter().filter(|(name, ..)| name == base).map(|(_, sha, _)| sha.clone()).collect();
        let mut names: Vec<String> = ["origin", "upstream"].iter().map(|r| format!("refs/remotes/{r}/{base}")).collect();
        names.extend(self.upstreams.get(base).cloned());
        let (known, unknown): (Vec<_>, Vec<_>) = names.into_iter().partition(|n| self.remotes.contains_key(n));
        tips.extend(known.iter().map(|n| self.remotes[n].clone()));
        if !USUAL_BASES.contains(&base) {
            let args = ["for-each-ref", "--format=%(objectname)"].map(String::from).into_iter().chain(unknown);
            let out = git.read(args).unwrap_or_default();
            tips.extend(String::from_utf8_lossy(&out).lines().map(String::from));
        }
        tips.sort();
        tips.dedup();
        tips
    }
}

// ------------------------------------------------------------------ worktrees

/// Is it a bare repo? And its checkouts, the main one (or the bare repo) first.
fn read_worktree_list(git: &Git) -> Answer<(bool, Vec<Record>)> {
    let (separator, args) = match version() >= (2, 36) {
        true => (0, &["worktree", "list", "--porcelain", "-z"][..]),
        false => (b'\n', &["worktree", "list", "--porcelain"][..]),
    };
    let out = git.read(args)?;
    let (mut bare, mut records) = (false, Vec::<Record>::new());
    for line in out.split(|b| *b == separator) {
        let mut parts = line.splitn(2, |b| *b == b' ');
        let (key, value) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        if key == b"worktree" {
            records.push(Record { path: path_from(value), ..Record::default() });
            continue;
        }
        let Some(record) = records.last_mut() else {
            continue;
        };
        let value = String::from_utf8_lossy(value).into_owned();
        match key {
            // All zeros: there is no commit yet.
            b"HEAD" if value.bytes().any(|b| b != b'0') => record.head = value,
            b"branch" => record.branch = Some(value.strip_prefix("refs/heads/").unwrap_or(&value).to_string()),
            b"bare" => bare = true,
            b"locked" => record.pinned = Some(value),
            _ => {}
        }
    }
    Ok((bare, records))
}

/// Path of each linked worktree -> its git dir.
fn linked_git_dirs(id: &Path) -> HashMap<PathBuf, PathBuf> {
    let Ok(entries) = fs::read_dir(id.join("worktrees")) else {
        return HashMap::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let git_dir = entry.path();
            let link = fs::read(git_dir.join("gitdir")).ok()?;
            let link = git_dir.join(path_from(link.trim_ascii_end()));
            Some((canonical(link.parent()?), git_dir))
        })
        .collect()
}

/// True if this `.git` file leads to `git_dir`. If it does not, the folder is
/// something else by now, and git would answer for whatever repo is around it.
fn is_link_to(file: &Path, git_dir: Option<&Path>) -> bool {
    match (read_link_file(file), git_dir) {
        (Some(target), Some(git_dir)) => canonical(&target) == canonical(git_dir),
        _ => false,
    }
}

/// Where a `.git` file points: `gitdir: PATH`.
pub fn read_link_file(file: &Path) -> Option<PathBuf> {
    if !file.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let content = fs::read(file).ok()?;
    let target = content.strip_prefix(b"gitdir:")?;
    Some(file.parent()?.join(path_from(target.trim_ascii())))
}

fn worktree_setting(git: &Git, id: &Path) -> Option<PathBuf> {
    let out = git.read(["config", "-z", "--get", "core.worktree"]).ok()?;
    let path = path_from(out.strip_suffix(b"\0").unwrap_or(&out));
    id.join(path).canonicalize().ok()
}

/// What git is in the middle of, and on which branch it started.
pub(super) fn midway(git_dir: &Path) -> Option<(String, Option<String>)> {
    // What is there then, what it is, and the file with the branch.
    const SIGNS: &[(&str, &str, &str)] = &[
        ("rebase-merge", "rebase", "rebase-merge/head-name"),
        ("rebase-apply/applying", "am", ""),
        ("rebase-apply", "rebase", "rebase-apply/head-name"),
        ("MERGE_HEAD", "merge", ""),
        ("CHERRY_PICK_HEAD", "cherry-pick", ""),
        ("REVERT_HEAD", "revert", ""),
        // Between two of several.
        ("sequencer", "cherry-pick", ""),
        ("BISECT_LOG", "bisect", "BISECT_START"),
    ];
    let (_, what, file) = SIGNS.iter().find(|(sign, ..)| git_dir.join(sign).exists())?;
    let name = fs::read_to_string(git_dir.join(file)).unwrap_or_default();
    let name = name.trim();
    let branch = name.strip_prefix("refs/heads/").unwrap_or(name);
    Some((what.to_string(), Some(branch.to_string()).filter(|b| !b.is_empty() && b != "detached HEAD")))
}

/// A file as the index has it.
pub(super) struct Indexed<'a> {
    pub path: &'a Path,
    pub mode: &'a [u8],
    pub sha: &'a [u8],
    /// Git was told not to look at it: `skip-worktree`, `assume-unchanged`.
    hidden: bool,
}

/// Reads `ls-files -s -v -z`: `H 100644 HASH 0<tab>PATH`.
fn indexed(out: &[u8]) -> Vec<Indexed<'_>> {
    let files = out.split(|b| *b == 0).filter_map(|line| {
        let tab = line.iter().position(|b| *b == b'\t')?;
        let mut parts = line[..tab].split(|b| *b == b' ');
        let (tag, mode, sha) = (parts.next()?, parts.next()?, parts.next()?);
        let path = Path::new(OsStr::from_bytes(&line[tab + 1..]));
        Some(Indexed { path, mode, sha, hidden: matches!(tag, b"S" | [b'a'..=b'z']) })
    });
    files.collect()
}

/// All folders that something is in, `.gitkeep` and the like aside.
fn folders_of<'a>(index: &[Indexed<'a>]) -> HashSet<&'a Path> {
    let mut folders = HashSet::new();
    for file in index.iter().filter(|f| f.path.file_name().is_some_and(|name| !name.as_bytes().starts_with(b"."))) {
        for folder in file.path.ancestors().skip(1) {
            if !folders.insert(folder) {
                break;
            }
        }
    }
    folders
}

// ----------------------------------------------------------------- when, what

/// The commits that somebody made, according to this reflog. A branch that was only
/// ever created, moved or fast-forwarded has none of its own.
pub(super) fn commits_made(log: &Path) -> HashSet<Vec<u8>> {
    let log = fs::read(log).unwrap_or_default();
    let made = log.split(|b| *b == b'\n').filter(|line| {
        let what = line.splitn(2, |b| *b == b'\t').nth(1).unwrap_or_default();
        [&b"commit"[..], b"cherry-pick", b"revert", b"am"].iter().any(|own| what.starts_with(own))
            || what.windows(10).any(|w| w == b"Merge made")
    });
    // OLD NEW NAME <MAIL> SECONDS ZONE<tab>WHAT
    made.filter_map(|line| Some(line.split(|b| *b == b' ').nth(1)?.to_vec())).collect()
}

/// When HEAD last moved.
fn last_move(log: &Path) -> Option<Epoch> {
    let log = fs::read(log).ok()?;
    let line = log.trim_ascii_end().rsplit(|b| *b == b'\n').next()?;
    // OLD NEW NAME <MAIL> SECONDS ZONE<tab>WHAT
    let line = line.split(|b| *b == b'\t').next()?;
    let after_mail = line.rsplit(|b| *b == b'>').next()?;
    String::from_utf8_lossy(after_mail).split_whitespace().next()?.parse().ok()
}

/// When an agent last said something in this folder. Claude Code keeps one file
/// per conversation in a folder named after the path.
fn last_conversation(path: &Path) -> Epoch {
    let settings = match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".claude"),
    };
    last_conversation_in(&settings.join("projects"), path)
}

pub(super) fn last_conversation_in(projects: &Path, path: &Path) -> Epoch {
    let name = conversation_folder(path);
    let folders = if name.len() <= 200 {
        vec![projects.join(name)]
    } else {
        // Too long for a file name: cut off, and a hash we cannot guess added.
        let start = &name[..200];
        let all = fs::read_dir(projects).into_iter().flatten().flatten();
        all.filter(|e| e.file_name().to_string_lossy().starts_with(start)).map(|e| e.path()).collect()
    };
    let files = folders.iter().filter_map(|f| fs::read_dir(f).ok()).flatten().flatten();
    files
        .filter(|e| Path::new(&e.file_name()).extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| Some(e.metadata().ok()?.mtime()))
        .max()
        .unwrap_or(0)
}

/// The path with a dash for everything that is not a letter or a digit.
fn conversation_folder(path: &Path) -> String {
    let units = path.to_string_lossy();
    units.encode_utf16().map(|u| char::from_u32(u.into()).filter(char::is_ascii_alphanumeric).unwrap_or('-')).collect()
}

fn modified(path: &Path) -> Epoch {
    path.symlink_metadata().map_or(0, |m| m.mtime())
}

pub(super) fn path_from(bytes: &[u8]) -> PathBuf {
    // Folders come with a slash at the end.
    PathBuf::from(OsStr::from_bytes(bytes.strip_suffix(b"/").unwrap_or(bytes)))
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

/// Folder name of the main checkout. For a bare repo `shop.git` it is `shop`, and
/// for one hidden in `shop/.bare` as well.
fn repo_name(main: &Path) -> String {
    let name = file_name(main);
    match (name.starts_with('.'), main.parent()) {
        (true, Some(parent)) if parent.file_name().is_some() => file_name(parent),
        _ => name.strip_suffix(".git").unwrap_or(&name).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{write, Kit};
    use super::*;

    #[test]
    fn without_room_to_work_nothing_is_certain() {
        let kit = Kit::new();
        write(&kit.worktree("work"), "new.txt", "work");
        fs::remove_dir_all(kit.worktree("gone")).unwrap();
        let survey = Survey::read(&kit.shop.join(".git"), Instant::now() + PATIENCE).unwrap();
        let all: Vec<&Record> = survey.records.iter().collect();
        let no_room = Trouble("no room to work in /tmp".into());
        for worktree in &survey.look(&Err(no_room.clone()), &all, true, kit.now()).0[1..] {
            assert_eq!((&worktree.landed, worktree.trouble.as_ref()), (&Landed::Unknown, Some(&no_room.0)));
            assert_eq!(worktree.exists, worktree.name == "work");
        }
    }
}
