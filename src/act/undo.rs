//! Keeping what is about to be removed, and bringing it back.
//!
//! What one run of a plan removes is a batch: a folder in cure's state
//! directory with a record in it. Commits and unsaved files stay in their
//! repository, held by refs under `refs/cure/<batch>/`. Files that git ignores
//! or sends through a filter (git-crypt) are copied into the batch folder
//! instead: they tend to be secrets, which have no business in a repository.

use super::folder;
use super::git::{self, Git};
use super::snapshot::{Place, Snapshot, Subject, LIMIT, TOO_LARGE};
use crate::model::{Epoch, Repo, Restored, Worktree};
use serde::{Deserialize, Serialize};
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::{symlink, DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Batches older than this are removed when a new one begins.
const KEPT_FOR: Epoch = 30 * 86_400;

/// Things kept by one run of a plan; undone together.
pub struct Keeping {
    /// Folder of the batch. Its name is the name of the batch.
    dir: PathBuf,
    record: Record,
    /// Held while the plan runs, so that nobody restores half a batch.
    _lock: Lock,
}

/// What the last clearing was, for the hint next to `u`.
#[derive(Clone, Debug)]
pub struct Last {
    pub names: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Record {
    version: u32,
    when: Epoch,
    kept: Vec<Kept>,
}

const VERSION: u32 = 1;

/// One thing that was cleared.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Kept {
    /// Unique in the batch. Part of its refs, its folder and its trash.
    n: usize,
    name: String,
    /// Common git dir.
    repo: Place,
    what: Thing,
    /// Known to be gone. Written right after removing it, so a run that was cut
    /// short may not have got to it: see `never_left`.
    removed: bool,
    /// Brought back already, by a `restore` that did not get everything done.
    back: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Thing {
    Worktree(Box<KeptWorktree>),
    Branches(Vec<KeptBranch>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct KeptWorktree {
    path: Place,
    /// False if its folder was gone before we came.
    existed: bool,
    pinned: Option<String>,
    snapshot: Snapshot,
    /// Settings of its branch, if that is deleted too.
    settings: Vec<(String, String)>,
    local: Vec<Local>,
}

/// A file whose content is not in the repo. The copy is in the batch folder under the same path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Local {
    path: Place,
    /// None for a link.
    mode: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct KeptBranch {
    name: String,
    sha: String,
    settings: Vec<(String, String)>,
}

/// Files in the git folder of a worktree that have to come back: how it was set
/// up, and the log of where its HEAD has been.
const SETUP: [&str; 3] = ["config.worktree", "info/sparse-checkout", "logs/HEAD"];
/// Up to this size, all that git ignores is kept.
const LITTLE: u64 = 16 << 20;

// -------------------------------------------------------------------- keeping

impl Keeping {
    /// Start a new batch.
    pub(super) fn begin_in(root: &Path) -> Result<Self, String> {
        Keeping::start(root).map_err(|e| format!("nothing can be kept in {}: {e}", root.display()))
    }

    fn start(root: &Path) -> io::Result<Self> {
        create_private(root)?;
        // Tidy up, unless another cure is at work right now.
        if let Some(_alone) = Lock::take(root, Duration::ZERO, File::try_lock)? {
            tidy(root, now());
        }
        let lock = Lock::take(root, Duration::from_secs(10), File::try_lock_shared)?;
        let lock = lock.ok_or_else(|| io::Error::other("something is being brought back right now"))?;
        let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let mut millis = since.as_millis();
        let dir = loop {
            let dir = root.join(format!("{millis:013}-{}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&dir) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => millis += 1,
                other => break other.map(|()| dir)?,
            }
        };
        let record = Record { version: VERSION, when: now(), kept: Vec::new() };
        Ok(Keeping { dir, record, _lock: lock })
    }

    /// Keep commits, uncommitted files and local files of a worktree. After an
    /// Ok, removing it loses nothing but build folders. `branch` is the branch
    /// that will be deleted with it. Called again for the same worktree, it
    /// replaces what was kept.
    pub fn worktree(&mut self, repo: &Repo, worktree: &Worktree, branch: Option<&str>) -> Result<(), String> {
        self.forget(&worktree.path);
        let n = self.next();
        let kept = self.keep_worktree(n, repo, worktree, branch).and_then(|(thing, commits)| {
            let what = Thing::Worktree(Box::new(thing));
            let kept = Kept { n, name: worktree.name.clone(), repo: Place(repo.id.clone()), what, removed: false, back: false };
            self.add(kept, &commits)
        });
        if kept.is_err() {
            self.discard(n, &repo.id);
        }
        kept
    }

    fn keep_worktree(
        &self,
        n: usize,
        repo: &Repo,
        worktree: &Worktree,
        branch: Option<&str>,
    ) -> Result<(KeptWorktree, Vec<String>), String> {
        let admin = admin_of(repo, &worktree.path)?;
        let kept = self.look(&admin, repo, worktree, branch)?;
        let copies = self.dir.join(n.to_string());
        for local in &kept.local {
            let from = worktree.path.join(&local.path.0);
            copy(&from, &copies.join("files").join(&local.path.0), 0o600, 0o700)
                .map_err(|e| format!("{} could not be copied: {e}", local.path.0.display()))?;
        }
        for file in SETUP {
            match copy(&admin.join(file), &copies.join("setup").join(file), 0o600, 0o700) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    return Err(format!("its git settings could not be copied: {e}"));
                }
                _ => {}
            }
        }
        let mut commits = vec![kept.snapshot.files.clone()];
        commits.extend(forgotten(&repo.id, &admin, &kept.snapshot.files));
        Ok((kept, commits))
    }

    /// Everything there is to know about a worktree. Changes nothing but the
    /// object store.
    fn look(
        &self,
        admin: &Path,
        repo: &Repo,
        worktree: &Worktree,
        branch: Option<&str>,
    ) -> Result<KeptWorktree, String> {
        let builds = worktree.disk.as_ref().map(|d| d.builds.as_slice()).unwrap_or_default();
        let builds: Vec<PathBuf> = builds.iter().map(|b| b.path.clone()).collect();
        let mut room = LIMIT;
        let mut local = local_files(repo, worktree, &builds, &mut room)?;
        let subject = Subject { path: &worktree.path, admin, exists: worktree.exists, room };
        let (snapshot, filtered) = Snapshot::take(&subject, &self.dir, self.record.when)?;
        if snapshot.head.as_deref().unwrap_or_default() != worktree.head {
            return Err("its last commit is a new one since you looked".into());
        }
        // Changes that were hidden from git count as local files, but we have
        // looked behind that.
        local.retain(|l| !snapshot.has(&l.path));
        local.extend(files_in(&worktree.path, filtered, &[], &mut room)?);
        local.sort_by(|a, b| a.path.0.cmp(&b.path.0));
        local.dedup();
        // Submodules come back empty. With a file in it, one could not be filled again.
        let inside = |l: &&Local| snapshot.submodules.iter().any(|s| l.path.0.starts_with(&s.0));
        if let Some(l) = local.iter().find(inside) {
            return Err(format!("{} is in a submodule, where it cannot be kept", l.path.0.display()));
        }
        Ok(KeptWorktree {
            path: Place(worktree.path.clone()),
            existed: worktree.exists,
            // An agent's lock says that it is in there, which it will not be.
            pinned: worktree.pin().map(str::to_owned),
            snapshot,
            settings: branch.map(|b| git::branch_settings(&repo.id, b)).unwrap_or_default(),
            local,
        })
    }

    /// Is what was kept of this worktree still what is there?
    pub fn is_current(&self, repo: &Repo, worktree: &Worktree, branch: Option<&str>) -> Result<bool, String> {
        let Some((n, kept)) = self.record.kept.iter().find_map(|k| match &k.what {
            Thing::Worktree(w) if w.path.0 == worktree.path => Some((k.n, w)),
            _ => None,
        }) else {
            return Ok(false);
        };
        let now = self.look(&admin_of(repo, &worktree.path)?, repo, worktree, branch)?;
        Ok(now == **kept && same_files(&kept.local, &worktree.path, &self.copies(n)))
    }

    pub fn branches(&mut self, repo: &Repo, branches: &[(String, String)]) -> Result<(), String> {
        let n = self.next();
        let name = match branches {
            [(name, _)] => name.clone(),
            many => format!("{} branches of {}", many.len(), repo.name),
        };
        let keep = |(name, sha): &(String, String)| KeptBranch {
            name: name.clone(),
            sha: sha.clone(),
            settings: git::branch_settings(&repo.id, name),
        };
        let what = Thing::Branches(branches.iter().map(keep).collect());
        let commits: Vec<String> = branches.iter().map(|(_, sha)| sha.clone()).collect();
        let kept = self.add(Kept { n, name, repo: Place(repo.id.clone()), what, removed: false, back: false }, &commits);
        if kept.is_err() {
            self.discard(n, &repo.id);
        }
        kept
    }

    /// What was kept last is gone now.
    pub fn removed_last(&mut self) {
        if let Some(kept) = self.record.kept.last_mut() {
            kept.removed = true;
            // Without it, undo has to look for itself.
            let _ = self.write();
        }
    }

    /// It was not removed after all: drop the copy of what was kept last.
    pub fn forget_last(&mut self) {
        if let Some(kept) = self.record.kept.pop() {
            let _ = self.write();
            self.discard(kept.n, &kept.repo.0);
        }
    }

    fn forget(&mut self, path: &Path) {
        let is_it = |k: &Kept| matches!(&k.what, Thing::Worktree(w) if w.path.0 == path);
        if self.record.kept.last().is_some_and(is_it) {
            self.forget_last();
        }
    }

    /// Where the folder of the worktree kept last goes before it is deleted:
    /// next to where it was, so that moving it takes no time. The name says
    /// whose it is.
    pub fn trash(&self) -> Option<PathBuf> {
        let kept = self.record.kept.last()?;
        trash_of(&self.dir, kept)
    }

    fn next(&self) -> usize {
        self.record.kept.last().map_or(0, |k| k.n + 1)
    }

    fn copies(&self, n: usize) -> PathBuf {
        self.dir.join(n.to_string()).join("files")
    }

    /// Put it on record, and have refs point to its commits, so that git does not
    /// collect them. From here on it counts as kept. The record comes first:
    /// without it, nobody would ever remove the refs after a crash.
    fn add(&mut self, kept: Kept, commits: &[String]) -> Result<(), String> {
        let refs = format!("{}{}", refs_of(&self.dir), kept.n);
        let hold = commits.iter().enumerate().flat_map(|(i, sha)| format!("create {refs}/{i}\0{sha}\0").into_bytes());
        let hold = Git::inside(&kept.repo.0).args(["update-ref", "--no-deref", "-z", "--stdin"]).input(hold.collect());
        let repo = kept.repo.0.clone();
        self.record.kept.push(kept);
        let failed = |e: io::Error| format!("a copy of it could not be written: {e}");
        let safe = self.write().map_err(failed).and_then(|()| hold.run());
        let safe = safe.and_then(|_| folder::flush(&repo).and_then(|()| folder::flush(&self.dir)).map_err(failed));
        if safe.is_err() {
            self.record.kept.pop();
            let _ = self.write();
        }
        safe
    }

    fn write(&self) -> io::Result<()> {
        self.record.write(&self.dir)
    }

    /// Remove what is left of an entry that is not on record.
    fn discard(&self, n: usize, repo: &Path) {
        let _ = delete_refs(repo, &format!("{}{n}/", refs_of(&self.dir)));
        let _ = fs::remove_dir_all(self.dir.join(n.to_string()));
    }
}

impl Drop for Keeping {
    fn drop(&mut self) {
        if self.record.kept.is_empty() {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// Commits that nothing but the log of a worktree remembers: amended, reset away
/// or made on no branch. As one commit that has all of them before it. The log
/// comes back with the worktree, and would be of little use without them.
fn forgotten(repo: &Path, admin: &Path, tree: &str) -> Option<String> {
    let log = fs::read(admin.join("logs/HEAD")).ok()?;
    // OLD NEW NAME ...
    let been = log.split(|b| *b == b'\n').filter_map(|line| line.split(|b| *b == b' ').nth(1));
    let been = been.flat_map(|sha| [sha, b"\n"].concat()).collect();
    let list = Git::inside(repo).args(["rev-list", "--ignore-missing", "--stdin", "--not", "--all"]).input(been).line().ok()?;
    if list.is_empty() {
        return None;
    }
    let parents = list.lines().take(1000).flat_map(|sha| ["-p", sha]);
    let commit = Git::inside(repo).arg("commit-tree").arg(format!("{tree}^{{tree}}")).args(parents);
    commit.input(b"cure: commits that were left behind\n".to_vec()).line().ok()
}

/// The ignored files to copy. Takes their size out of `room`.
fn local_files(
    repo: &Repo,
    worktree: &Worktree,
    builds: &[PathBuf],
    room: &mut u64,
) -> Result<Vec<Local>, String> {
    if !worktree.exists {
        return Ok(Vec::new());
    }
    let root = &worktree.path;
    let ignored = Git::at(root)
        .args(["ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--directory"])
        .paths()?;
    // What was made by a tool is told by its name, and a name can be wrong. If it
    // is little, nobody has to judge. And if we could not find out what is only
    // here, everything might be.
    let all = worktree.trouble.is_some() || files_in(root, ignored.clone(), builds, &mut LITTLE.clone()).is_ok();
    // What the main checkout has too is not lost, nor is a link to it. But
    // without its `.env`, what comes back would not run.
    let is_link = |path: &Path| fs::symlink_metadata(root.join(path)).is_ok_and(|a| a.is_symlink());
    let is_small = |p: PathBuf| fs::symlink_metadata(p).is_ok_and(|a| a.is_file() && a.len() <= 1 << 20);
    let is_in_both = |path: &Path| is_small(root.join(path)) && is_small(repo.main.join(path));
    let mut places = worktree.local_files.clone();
    places.extend(ignored.into_iter().filter(|p| all || is_link(p) || is_in_both(p)));
    places.sort();
    places.dedup();
    files_in(root, places, builds, room)
}

/// These files, and those in these folders, one by one. Takes their size out of
/// `room`, and fails if there is not enough of it.
fn files_in(
    root: &Path,
    places: Vec<PathBuf>,
    builds: &[PathBuf],
    room: &mut u64,
) -> Result<Vec<Local>, String> {
    let mut files = Vec::new();
    let mut todo: Vec<PathBuf> = places.into_iter().filter(|p| p.is_relative()).collect();
    while let Some(path) = todo.pop() {
        let full = root.join(&path);
        if builds.iter().any(|b| full.starts_with(b)) {
            continue;
        }
        let failed = |e: io::Error| format!("{} cannot be read: {e}", path.display());
        let about = fs::symlink_metadata(&full).map_err(failed)?;
        let mode = match about.file_type() {
            t if t.is_symlink() => None,
            t if t.is_file() => Some(about.permissions().mode() & 0o777),
            t if t.is_dir() => {
                for entry in fs::read_dir(&full).map_err(failed)? {
                    todo.push(path.join(entry.map_err(failed)?.file_name()));
                }
                continue;
            }
            // A socket or a pipe holds nothing.
            _ => continue,
        };
        *room = room.checked_sub(about.len()).ok_or(TOO_LARGE)?;
        files.push(Local { path: Place(path), mode });
    }
    files.sort_by(|a, b| a.path.0.cmp(&b.path.0));
    files.dedup();
    Ok(files)
}

/// The git folder of a worktree. Fails unless the worktree and its repo agree
/// that they belong together.
pub(super) fn admin_of(repo: &Repo, path: &Path) -> Result<PathBuf, String> {
    let linked = git::linked(&repo.id).map_err(|e| format!("its repository cannot be read: {e}"))?;
    let found = linked.into_iter().find(|l| l.path == path);
    let admin = found.ok_or("git does not know this worktree any more")?.admin;
    if fs::symlink_metadata(path).is_ok() {
        let own = Git::at(path).args(["rev-parse", "--absolute-git-dir"]).path()?;
        if fs::canonicalize(own).ok() != fs::canonicalize(&admin).ok() {
            return Err("its .git leads somewhere else".into());
        }
    }
    Ok(admin)
}

fn same_files(files: &[Local], a: &Path, b: &Path) -> bool {
    files.iter().all(|f| {
        let (a, b) = (a.join(&f.path.0), b.join(&f.path.0));
        match f.mode {
            None => fs::read_link(a).ok() == fs::read_link(b).ok(),
            Some(_) => same_content(&a, &b).unwrap_or(false),
        }
    })
}

fn same_content(a: &Path, b: &Path) -> io::Result<bool> {
    let (mut a, mut b) = (io::BufReader::new(File::open(a)?), io::BufReader::new(File::open(b)?));
    let (mut some, mut other) = ([0; 8192], [0; 8192]);
    loop {
        let n = a.read(&mut some)?;
        if n == 0 {
            return Ok(b.read(&mut other)? == 0);
        }
        if b.read_exact(&mut other[..n]).is_err() || some[..n] != other[..n] {
            return Ok(false);
        }
    }
}

/// Copy a file or a link; never over something that is there. `folders` is how
/// folders are made that are missing on the way.
fn copy(from: &Path, to: &Path, mode: u32, folders: u32) -> io::Result<()> {
    let about = fs::symlink_metadata(from)?;
    if let Some(parent) = to.parent() {
        DirBuilder::new().recursive(true).mode(folders).create(parent)?;
    }
    if about.is_symlink() {
        return symlink(fs::read_link(from)?, to);
    }
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(to)?;
    io::copy(&mut File::open(from)?, &mut file)?;
    file.set_permissions(fs::Permissions::from_mode(mode))
}

// ---------------------------------------------------------------- the batches

/// `$XDG_STATE_HOME/cure/undo`
pub(super) fn state_dir() -> Result<PathBuf, String> {
    let absolute = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let state = absolute("XDG_STATE_HOME").or_else(|| Some(absolute("HOME")?.join(".local/state")));
    Ok(state.ok_or("HOME is not set, so nothing can be kept")?.join("cure/undo"))
}

fn now() -> Epoch {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    since.as_secs() as Epoch
}

fn create_private(dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

/// Runs of a plan may overlap, each has a batch of its own. Bringing back and
/// tidying up may not overlap with anything.
struct Lock(File);

impl Lock {
    /// None if somebody else still has it when `patience` is over.
    fn take(
        root: &Path,
        patience: Duration,
        how: fn(&File) -> Result<(), TryLockError>,
    ) -> io::Result<Option<Lock>> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(root.join("lock"))?;
        let until = Instant::now() + patience;
        loop {
            match how(&file) {
                Ok(()) => return Ok(Some(Lock(file))),
                Err(TryLockError::Error(e)) => return Err(e),
                Err(TryLockError::WouldBlock) if Instant::now() >= until => return Ok(None),
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Closing is not enough: a program that another thread is just starting
        // has the file open too, for a moment.
        let _ = self.0.unlock();
    }
}

/// All batches, newest first.
fn batches(root: &Path) -> Vec<PathBuf> {
    let is_ours = |name: &str| {
        let (millis, pid) = name.split_once('-').unwrap_or_default();
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        millis.len() == 13 && digits(millis) && digits(pid)
    };
    let entries = fs::read_dir(root).into_iter().flatten().flatten();
    let mut all: Vec<PathBuf> = entries
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| e.file_name().to_str().is_some_and(is_ours))
        .map(|e| e.path())
        .collect();
    all.sort();
    all.reverse();
    all
}

impl Record {
    fn read(dir: &Path) -> io::Result<Record> {
        let record: Record = serde_json::from_slice(&fs::read(dir.join("record.json"))?)?;
        match record.version {
            VERSION => Ok(record),
            _ => Err(io::Error::other("written by a newer cure")),
        }
    }

    /// All or nothing: a crash leaves the old one or the new one.
    fn write(&self, dir: &Path) -> io::Result<()> {
        let new = dir.join("record.new");
        let mut file =
            OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new)?;
        file.write_all(&serde_json::to_vec_pretty(self)?)?;
        file.sync_all()?;
        fs::rename(&new, dir.join("record.json"))?;
        File::open(dir)?.sync_all()
    }

    /// What can be brought back right now. A repository that is not there may
    /// be on a disk that is not attached.
    fn open<'a>(&'a self, dir: &'a Path) -> impl Iterator<Item = &'a Kept> {
        self.kept.iter().filter(|k| !k.back && k.repo.0.is_dir() && !k.never_left(dir))
    }
}

impl Kept {
    /// Was the run cut short after keeping it, but before removing it? Then
    /// there is nothing to bring back, whatever has been done to it since.
    fn never_left(&self, dir: &Path) -> bool {
        let repo = &self.repo.0;
        let exists = |p: &Path| fs::symlink_metadata(p).is_ok();
        !self.removed
            && match &self.what {
                // Moving it away comes first. Something new may be in its place.
                Thing::Worktree(w) if w.existed => {
                    exists(&w.path.0) && !trash_of(dir, self).is_some_and(|trash| exists(&trash))
                }
                Thing::Worktree(w) => {
                    git::linked(repo).is_ok_and(|all| all.iter().any(|l| l.path == w.path.0))
                }
                Thing::Branches(list) => list.iter().all(|b| git::sha(repo, &git::full(&b.name)).is_some()),
            }
    }
}

/// `refs/cure/<batch>/`
fn refs_of(dir: &Path) -> String {
    format!("refs/cure/{}/", batch_name(dir))
}

fn batch_name(dir: &Path) -> String {
    dir.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn trash_of(dir: &Path, kept: &Kept) -> Option<PathBuf> {
    let Thing::Worktree(w) = &kept.what else { return None };
    Some(w.path.0.parent()?.join(format!(".cure-trash-{}-{}", batch_name(dir), kept.n)))
}

/// Finish what a run that was cut short was about to remove. Only a folder with
/// the exact name that the record of a batch gives it. By the time it has that
/// name, everything in it is kept.
fn empty_trash(dir: &Path, record: &mut Record) -> io::Result<()> {
    for i in 0..record.kept.len() {
        let Some(trash) = trash_of(dir, &record.kept[i]) else { continue };
        if fs::symlink_metadata(&trash).is_ok_and(|about| about.is_dir()) {
            // Without the trash, nothing else would tell that it is gone.
            if !record.kept[i].removed {
                record.kept[i].removed = true;
                record.write(dir)?;
            }
            folder::delete(&trash)?;
            // Nor may git's record of it stay, or it would be cleared once more.
            if let Thing::Worktree(w) = &record.kept[i].what {
                if fs::symlink_metadata(&w.path.0).is_err() {
                    let _ = forget_worktree(&record.kept[i].repo.0, &w.path.0);
                }
            }
        }
    }
    Ok(())
}

fn delete_refs(repo: &Path, prefix: &str) -> Result<(), String> {
    let refs = Git::inside(repo).args(["for-each-ref", "--format=%(refname)", prefix]).run()?;
    let mut input = Vec::new();
    for name in refs.split(|b| *b == b'\n').filter(|r| !r.is_empty()) {
        input.extend_from_slice(b"delete ");
        input.extend_from_slice(name);
        input.extend_from_slice(b"\0\0");
    }
    Git::inside(repo).args(["update-ref", "--no-deref", "-z", "--stdin"]).input(input).run().map(drop)
}

/// Let go of a batch. If something is in the way, the record stays, so that it
/// can be tried again.
fn drop_batch(dir: &Path, record: &mut Record) -> Result<(), String> {
    empty_trash(dir, record).map_err(|e| e.to_string())?;
    let mut repos: Vec<&Path> = record.kept.iter().map(|k| k.repo.0.as_path()).collect();
    repos.sort();
    repos.dedup();
    for repo in repos.into_iter().filter(|r| r.is_dir()) {
        delete_refs(repo, &refs_of(dir))?;
    }
    fs::remove_dir_all(dir).map_err(|e| e.to_string())
}

/// Before a new batch begins. The caller holds the lock, so no batch is in use.
fn tidy(root: &Path, now: Epoch) {
    for dir in batches(root) {
        match Record::read(&dir) {
            Ok(mut record) => {
                let done = record.kept.iter().all(|k| k.back || k.never_left(&dir));
                if done || record.when < now - KEPT_FOR {
                    let _ = drop_batch(&dir, &mut record);
                } else {
                    let _ = empty_trash(&dir, &mut record);
                }
            }
            // Cut short before the first thing was kept, so nothing was removed.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let _ = fs::remove_dir_all(&dir);
            }
            // Not understood, so not touched.
            Err(_) => {}
        }
    }
}

pub fn last() -> Option<Last> {
    last_in(&state_dir().ok()?)
}

pub(super) fn last_in(root: &Path) -> Option<Last> {
    batches(root).iter().find_map(|dir| {
        let record = Record::read(dir).ok()?;
        let names: Vec<String> = record.open(dir).map(|k| k.name.clone()).collect();
        (!names.is_empty()).then_some(Last { names })
    })
}

// -------------------------------------------------------------- bringing back

/// Bring back the last batch. What does not come back stays kept, and is tried
/// again the next time. An error if nothing came back at all.
pub fn restore() -> Result<Restored, String> {
    restore_in(&state_dir()?)
}

pub(super) fn restore_in(root: &Path) -> Result<Restored, String> {
    const NOTHING: &str = "There is nothing to bring back.";
    if !root.is_dir() {
        return Err(NOTHING.into());
    }
    let lock = Lock::take(root, Duration::ZERO, File::try_lock);
    let _alone = lock
        .map_err(|e| format!("{}: {e}", root.display()))?
        .ok_or("Something is being cleared right now. Try again in a moment.")?;

    for dir in batches(root) {
        let Ok(mut record) = Record::read(&dir) else { continue };
        let restored = restore_batch(&dir, &mut record);
        if record.kept.iter().all(|k| k.back || k.never_left(&dir)) {
            // If this fails, it is done before the next batch begins.
            let _ = drop_batch(&dir, &mut record);
        }
        match (restored.names.is_empty(), restored.problems.is_empty()) {
            (false, _) => return Ok(restored),
            (true, false) => return Err(restored.problems.join("\n")),
            // Its repositories are not here, or it was cut short before it
            // removed anything. The one before it is meant, as in `last`.
            (true, true) => {}
        }
    }
    Err(NOTHING.into())
}

fn restore_batch(dir: &Path, record: &mut Record) -> Restored {
    let mut restored = Restored::default();
    let open: Vec<usize> = record.open(dir).map(|k| k.n).collect();
    // Backwards: a worktree inside another one was cleared before it.
    for n in open.into_iter().rev() {
        let Some(at) = record.kept.iter().position(|k| k.n == n) else { continue };
        let kept = &record.kept[at];
        let name = kept.name.clone();
        let notes = &mut restored.problems;
        let came = match &kept.what {
            Thing::Worktree(w) => Back { dir, when: record.when, kept }.worktree(w, notes),
            Thing::Branches(list) => bring_branches(&kept.repo.0, list, notes),
        };
        // Only when it is safely on disk may the copy go.
        let came = came.and_then(|()| {
            folder::flush(&kept.repo.0).map_err(|e| format!("it could not be written: {e}"))
        });
        match came {
            Ok(()) => {
                record.kept[at].back = true;
                // If this fails, the next `restore` finds that it is there.
                let _ = record.write(dir);
                restored.names.push(name);
            }
            Err(why) => restored.problems.push(format!("{name} did not come back: {why}")),
        }
    }
    restored.names.reverse();
    restored
}

/// Bringing back one worktree.
struct Back<'a> {
    dir: &'a Path,
    when: Epoch,
    kept: &'a Kept,
}

impl Back<'_> {
    fn worktree(&self, w: &KeptWorktree, notes: &mut Vec<String>) -> Result<(), String> {
        let (repo, name) = (&self.kept.repo.0, &self.kept.name);
        if self.is_there(w) {
            return Ok(());
        }
        let place = free_place(repo, w)?;
        let mut branch = None;
        if let Some(old) = &w.snapshot.branch {
            let head = w.snapshot.head.as_deref();
            branch = Some(bring_branch(repo, old, head, &w.settings, Some(&place))?);
        }
        let made = self.fill(w, &place, branch.as_ref().map(|b| b.name.as_str()));
        if let Err(why) = made {
            // Leave nothing half done, so that it can be tried again. If git has not
            // made the folder, somebody else has, just now.
            if place.join(".git").is_file() {
                let _ = folder::delete(&place);
            }
            let _ = forget_worktree(repo, &place);
            if let (Some(Branch { name, new: true }), Some(sha)) = (branch, &w.snapshot.head) {
                let _ = git::delete_branches(repo, &[(name, sha.clone())]);
            }
            return Err(why);
        }

        if place != w.path.0 {
            notes.push(format!("{name} is at {} now. Its old place is taken.", place.display()));
        }
        if let (Some(now), Some(old)) = (&branch, &w.snapshot.branch) {
            if &now.name != old {
                notes.push(format!("{name} is on the branch {} now. {old} is taken.", now.name));
            }
        }
        if !w.snapshot.submodules.is_empty() {
            let list: Vec<_> = w.snapshot.submodules.iter().map(|p| p.0.display().to_string()).collect();
            notes.push(format!(
                "Submodules of {name} are empty: {}. git submodule update --init --recursive fills them.",
                list.join(", ")
            ));
        }
        Ok(())
    }

    fn copies(&self) -> PathBuf {
        self.dir.join(self.kept.n.to_string())
    }

    /// Is it back already, just as it was? Happens if a restore was cut short.
    fn is_there(&self, w: &KeptWorktree) -> bool {
        let exists = fs::symlink_metadata(&w.path.0).is_ok();
        let linked = git::linked(&self.kept.repo.0).unwrap_or_default();
        let Some(link) = linked.iter().find(|l| l.path == w.path.0) else { return false };
        if exists != w.existed {
            return false;
        }
        let subject = Subject { path: &w.path.0, admin: &link.admin, exists, room: LIMIT };
        Snapshot::take(&subject, self.dir, self.when).is_ok_and(|(now, _)| now == w.snapshot)
            && same_files(&w.local, &w.path.0, &self.copies().join("files"))
    }

    fn fill(&self, w: &KeptWorktree, place: &Path, branch: Option<&str>) -> Result<(), String> {
        let repo = &self.kept.repo.0;
        w.snapshot.put_back(repo, place, branch, || {
            w.local.iter().try_for_each(|local| {
                let (from, to) = (self.copies().join("files").join(&local.path.0), place.join(&local.path.0));
                // What a checkout made of a file with a filter.
                let _ = fs::remove_file(&to);
                copy(&from, &to, local.mode.unwrap_or_default(), 0o777)
                    .map_err(|e| format!("{}: {e}", local.path.0.display()))
            })
        })?;
        let admin = Git::at(place).args(["rev-parse", "--absolute-git-dir"]).path()?;
        for file in SETUP {
            let from = self.copies().join("setup").join(file);
            if from.is_file() {
                let to = admin.join(file);
                // Git may have copied that of the main checkout.
                let _ = fs::remove_file(&to);
                copy(&from, &to, 0o644, 0o777).map_err(|e| format!("{file}: {e}"))?;
            }
        }
        if let Some(reason) = &w.pinned {
            let mut lock = Git::inside(repo).args(["worktree", "lock"]);
            if !reason.is_empty() {
                lock = lock.args(["--reason", reason]);
            }
            lock.arg(place).run()?;
        }
        folder::flush(place).map_err(|e| format!("it could not be written: {e}"))
    }
}

/// Remove git's record of a worktree whose folder is gone, locked or not.
pub(super) fn forget_worktree(repo: &Path, path: &Path) -> Result<(), String> {
    Git::inside(repo).args(["worktree", "remove", "-f", "-f"]).arg(path).run().map(drop)
}

/// `name`, `name-restored`, `name-restored-2`, ...
fn other_names(name: &str) -> impl Iterator<Item = String> + '_ {
    (0..100).map(move |i| match i {
        0 => name.to_owned(),
        1 => format!("{name}-restored"),
        n => format!("{name}-restored-{n}"),
    })
}

/// Where the worktree was, or next to it if something else is there by now.
fn free_place(repo: &Path, w: &KeptWorktree) -> Result<PathBuf, String> {
    let linked = git::linked(repo).map_err(|e| format!("its repository cannot be read: {e}"))?;
    let path = &w.path.0;
    for name in other_names("") {
        let mut place = path.clone().into_os_string();
        place.push(name);
        let place = PathBuf::from(place);
        let free = match fs::symlink_metadata(&place) {
            Err(e) => e.kind() == io::ErrorKind::NotFound,
            Ok(about) => about.is_dir() && fs::read_dir(&place).is_ok_and(|mut d| d.next().is_none()),
        };
        // Git may have it on record without a folder. If that is what a run
        // that was cut short left of this one, it is replaced.
        let recorded = linked.iter().find(|l| l.path == place);
        if free && recorded.is_none_or(|l| is_same_head(&l.admin, &w.snapshot)) {
            return Ok(place);
        }
    }
    Err(format!("there is no free place next to {}", path.display()))
}

fn is_same_head(admin: &Path, snapshot: &Snapshot) -> bool {
    let branch = Git::inside(admin).args(["symbolic-ref", "--quiet", "HEAD"]).line().ok();
    let head = Git::inside(admin).args(["rev-parse", "--verify", "--quiet", "HEAD"]).line().ok();
    branch == snapshot.branch.as_deref().map(git::full)
        && (head == snapshot.head || (branch.is_some() && head.is_none()))
}

struct Branch {
    name: String,
    /// We made it just now.
    new: bool,
}

/// Bring back a branch, under another name if its own is taken. `sha` is None
/// for one without commits. If it is for a worktree at `user`, no other
/// checkout may be on it.
fn bring_branch(
    repo: &Path,
    name: &str,
    sha: Option<&str>,
    settings: &[(String, String)],
    user: Option<&Path>,
) -> Result<Branch, String> {
    let mut problem = None;
    for candidate in other_names(name).take(20) {
        let current = git::sha(repo, &git::full(&candidate));
        if current.is_some() && current.as_deref() != sha {
            continue;
        }
        if let Some(user) = user {
            if git::users_of(repo, &candidate)?.iter().any(|u| u != user) {
                continue;
            }
        }
        let (None, Some(sha)) = (current, sha) else {
            return Ok(Branch { name: candidate, new: false });
        };
        match git::make_branch(repo, &candidate, sha, settings) {
            Ok(()) => return Ok(Branch { name: candidate, new: true }),
            // `a` cannot be made if there is an `a/b` by now.
            Err(e) => problem = Some(e),
        }
    }
    Err(problem.unwrap_or_else(|| format!("every name like {name} is taken")))
}

fn bring_branches(repo: &Path, branches: &[KeptBranch], notes: &mut Vec<String>) -> Result<(), String> {
    for b in branches {
        let now = bring_branch(repo, &b.name, Some(&b.sha), &b.settings, None)
            .map_err(|e| format!("{}: {e}", b.name))?;
        if now.name != b.name {
            notes.push(format!("{} came back as {}. {0} is taken.", b.name, now.name));
        }
    }
    Ok(())
}
