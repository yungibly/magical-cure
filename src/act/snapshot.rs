//! The state of a worktree, kept as objects in its repository.
//!
//! Three commits in a row: HEAD, what was staged, and all files as they lie on
//! disk. A ref to the last one keeps git from collecting any of them, and
//! `git show` can read them without cure.
//!
//! File contents are stored byte for byte. `git add` would convert them (line
//! endings, `$Id$`), and what comes back would not always be what was there.
//! Those that a filter would change are not stored here at all, see `take`.

use super::folder;
use super::git::{self, Git};
use crate::model::Epoch;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Stdio};

/// A path in a record. Nearly always text; a name that is not UTF-8 is written
/// as its bytes.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "Written", into = "Written")]
pub struct Place(pub PathBuf);

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Written {
    Text(String),
    Bytes(Vec<u8>),
}

impl From<Written> for Place {
    fn from(w: Written) -> Self {
        Place(match w {
            Written::Text(t) => t.into(),
            Written::Bytes(b) => std::ffi::OsString::from_vec(b).into(),
        })
    }
}

impl From<Place> for Written {
    fn from(p: Place) -> Self {
        match p.0.into_os_string().into_string() {
            Ok(text) => Written::Text(text),
            Err(other) => Written::Bytes(other.into_vec()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// None if there was no commit yet.
    pub head: Option<String>,
    /// The branch it was on. None if on none.
    pub branch: Option<String>,
    /// Commit of what was staged.
    staged: String,
    /// Commit of all files as they were on disk.
    pub files: String,
    /// Files that differ from what is staged, new ones included.
    different: Vec<File>,
    /// Staged, but not on disk.
    missing: Vec<Place>,
    /// Marks that git keeps next to the staged files: `git add -N`,
    /// `--assume-unchanged`, `--skip-worktree`.
    announced: Vec<Place>,
    assumed: Vec<Place>,
    skipped: Vec<Place>,
    /// Left out on purpose by a sparse checkout.
    sparse: Vec<Place>,
    /// Submodules that were filled. They come back empty.
    pub submodules: Vec<Place>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct File {
    path: Place,
    blob: String,
    /// Permissions, or None for a link, whose blob is where it points.
    mode: Option<u32>,
}

/// More than this in unsaved files is not copied: it would fill the disk to
/// make room on it.
pub const LIMIT: u64 = 1 << 30;
pub const TOO_LARGE: &str = "it has over 1 GB of unsaved files, too much to keep a copy of";

/// What to take a snapshot of.
pub struct Subject<'a> {
    pub path: &'a Path,
    /// Its own git folder.
    pub admin: &'a Path,
    /// False if the folder is gone and only git's record of it is left.
    pub exists: bool,
    /// How much of [`LIMIT`] is left for files that git does not ignore.
    pub room: u64,
}

impl Snapshot {
    /// Writes objects to the repo and nothing else; without a ref to `files`
    /// git will collect them one day. The same state gives the same snapshot.
    /// Changed files that have a filter are not in it but returned: what is in
    /// them may be encrypted in the repo, and must not get there as it is.
    pub fn take(of: &Subject, scratch: &Path, when: Epoch) -> Result<(Snapshot, Vec<PathBuf>), String> {
        let index = scratch.join("index");
        let _ = fs::remove_file(&index);
        match fs::copy(of.admin.join("index"), &index) {
            Ok(_) => {}
            // Never had anything staged or checked out.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("what is staged cannot be read: {e}")),
        }
        let taken = take(of, &index, when);
        let _ = fs::remove_file(&index);
        taken
    }

    /// Is the content of this file part of it?
    pub fn has(&self, path: &Place) -> bool {
        self.different.iter().any(|f| f.path == *path)
    }

    /// Make a worktree at `path`, which must not exist or be empty, and bring
    /// it into this state. `branch` is the one it will be on, if any. `others`
    /// adds the files that are kept elsewhere.
    /// On failure, what is there is unfinished.
    pub fn put_back(
        &self,
        repo: &Path,
        path: &Path,
        branch: Option<&str>,
        others: impl Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        // Not `git worktree add PATH BRANCH`: a branch may be called like a
        // tag, or start with a dash. `-f -f`: git may still have a record of
        // this very worktree.
        let start = self.head.as_ref().unwrap_or(&self.staged);
        Git::inside(repo)
            .args(["worktree", "add", "-f", "-f", "--detach", "--no-checkout"])
            .arg(path)
            .arg(start)
            .run()?;
        let git = || Git::at(path);
        if let Some(branch) = branch {
            git()
                .args(["symbolic-ref", "-m", "cure: brought back", "HEAD"])
                .arg(git::full(branch))
                .run()?;
        }
        git().args(["read-tree", &self.staged]).run()?;
        mark(path, "--skip-worktree", &self.sparse)?;
        git().args(["checkout-index", "--all", "--quiet"]).run()?;

        for gone in &self.missing {
            remove(path, &gone.0).map_err(|e| format!("{}: {e}", gone.0.display()))?;
        }
        if !self.different.is_empty() {
            let mut blobs = Blobs::open(path)?;
            for file in &self.different {
                file.write(path, &mut blobs)
                    .map_err(|e| format!("{}: {e}", file.path.0.display()))?;
            }
        }
        others()?;

        mark(path, "--skip-worktree", &self.skipped)?;
        let announced: Vec<&Path> = self
            .announced
            .iter()
            .map(|p| p.0.as_path())
            .filter(|p| fs::symlink_metadata(path.join(p)).is_ok())
            .collect();
        if !announced.is_empty() {
            git()
                .args(["-c", "core.sparseCheckout=false", "add", "-N", "-f"])
                .args(["--pathspec-from-file=-", "--pathspec-file-nul"])
                .input(git::list(announced))
                .run()?;
        }
        // So that the next `git status` need not read every file. Its exit code
        // only says whether there are changes.
        let _ = git().args(["update-index", "-q", "--refresh"]).run();
        mark(path, "--assume-unchanged", &self.assumed)
    }
}

fn take(of: &Subject, index: &Path, when: Epoch) -> Result<(Snapshot, Vec<PathBuf>), String> {
    let git = || {
        let git = if of.exists { Git::at(of.path) } else { Git::inside(of.admin) };
        git.env("GIT_INDEX_FILE", index)
    };
    let commit = |tree: &str, parent: Option<&str>, what: &str| {
        // Dated like the batch, so that the same state gives the same commit.
        let date = format!("@{when} +0000");
        git()
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .args(["commit-tree", tree])
            .args(parent.iter().flat_map(|p| ["-p", p]))
            .input(format!("{what} in {}\n", of.path.display()).into_bytes())
            .line()
    };

    let head = git().args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]).line().ok();
    let branch = git().args(["symbolic-ref", "--quiet", "HEAD"]).line().ok();
    let branch = match branch {
        None if head.is_none() => return Err("its last commit cannot be read".into()),
        None => None,
        Some(full) => match full.strip_prefix("refs/heads/") {
            Some(name) => Some(name.to_owned()),
            None => return Err(format!("it is on {full}, which is not a branch")),
        },
    };
    let mut taken = Snapshot {
        head,
        branch,
        staged: String::new(),
        files: String::new(),
        different: Vec::new(),
        missing: Vec::new(),
        announced: Vec::new(),
        assumed: Vec::new(),
        skipped: Vec::new(),
        sparse: Vec::new(),
        submodules: Vec::new(),
    };

    if !of.exists {
        // What was staged is all there is, if it can still be read.
        let tree = git().args(["write-tree", "--missing-ok"]).line();
        let tree = tree.or_else(|_| git().args(["rev-parse", "HEAD^{tree}"]).line())?;
        taken.staged = commit(&tree, taken.head.as_deref(), "cure: staged")?;
        taken.files = taken.staged.clone();
        return Ok((taken, Vec::new()));
    }

    if let Some(operation) = midway(of.admin) {
        return Err(format!("git is in the middle of a {operation} there"));
    }
    let tree = git().args(["write-tree", "--missing-ok"]).line()?;
    taken.staged = commit(&tree, taken.head.as_deref(), "cure: staged")?;

    taken.submodules = check_repositories(of, submodules(&git)?)?;

    // Git does not look at files with these marks, whatever happens to them.
    // Some people use that to hide a local change. We have to look.
    for (mark, path) in marks(&git)? {
        let on_disk = fs::symlink_metadata(of.path.join(&path)).is_ok();
        match mark.to_ascii_uppercase() {
            b'S' if on_disk => taken.skipped.push(Place(path.clone())),
            b'S' => taken.sparse.push(Place(path.clone())),
            _ => {}
        }
        if mark.is_ascii_lowercase() {
            taken.assumed.push(Place(path));
        }
    }
    for (option, places) in [
        ("--no-skip-worktree", &taken.skipped),
        ("--no-assume-unchanged", &taken.assumed),
    ] {
        if !places.is_empty() {
            let input = git::list(places.iter().map(|p| p.0.as_path()));
            git().args(["update-index", "-z", option, "--stdin"]).input(input).run()?;
        }
    }

    taken.announced = git()
        .args(["diff-files", "-z", "--name-only", "--diff-filter=A"])
        .paths()?
        .into_iter()
        .map(Place)
        .collect();
    let (different, missing) = status(&git)?;
    taken.missing = missing.into_iter().map(Place).collect();
    let (filtered, different) = split_filtered(&git, different)?;
    taken.different = store(of, different)?;

    let mut entries = Vec::new();
    let mut entry = |mode: &str, blob: &str, path: &Place| {
        entries.extend_from_slice(format!("{mode} {blob}\t").as_bytes());
        entries.extend_from_slice(path.0.as_os_str().as_bytes());
        entries.push(0);
    };
    // Deletions first: a folder may be where a file was.
    let nothing = "0".repeat(tree.len());
    for path in &taken.missing {
        entry("0", &nothing, path);
    }
    for file in &taken.different {
        entry(file.git_mode(), &file.blob, &file.path);
    }
    git().args(["update-index", "-z", "--index-info"]).input(entries).run()?;
    let tree = git().args(["write-tree", "--missing-ok"]).line()?;
    taken.files = commit(&tree, Some(&taken.staged), "cure: files")?;
    Ok((taken, filtered))
}

/// Those that git sends through a filter, and the others.
fn split_filtered(git: &dyn Fn() -> Git, paths: Vec<PathBuf>) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
    let input = git::list(paths.iter().map(PathBuf::as_path));
    let answer = git().args(["check-attr", "-z", "--stdin", "filter"]).input(input).run()?;
    // PATH, `filter`, NAME, and so on, in the same order.
    let mut names = answer.split(|b| *b == 0).skip(2).step_by(3);
    Ok(paths.into_iter().partition(|_| !matches!(names.next(), Some(b"unspecified" | b"unset" | b"set") | None)))
}

/// What git has not finished, judging by what it left in the git folder.
fn midway(admin: &Path) -> Option<&'static str> {
    [
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase"),
        ("MERGE_HEAD", "merge"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
        ("sequencer", "cherry-pick"),
        ("BISECT_LOG", "bisect"),
    ]
    .into_iter()
    .find(|(file, _)| admin.join(file).exists())
    .map(|(_, operation)| operation)
}

/// Where submodules are, filled or not.
fn submodules(git: &dyn Fn() -> Git) -> Result<Vec<PathBuf>, String> {
    let staged = git().args(["ls-files", "-z", "--stage"]).run()?;
    let links = staged.split(|b| *b == 0).filter(|e| e.starts_with(b"160000 "));
    Ok(links.filter_map(|e| after(e, b'\t', 1)).map(git::path).collect())
}

/// Other repositories in a worktree are deleted with it, and we cannot keep
/// them. Only submodules that hold nothing of their own pass. Returns those.
fn check_repositories(of: &Subject, mut links: Vec<PathBuf>) -> Result<Vec<Place>, String> {
    let mut filled = Vec::new();
    let mut stores = Vec::new();
    for git in folder::nested_git(of.path)? {
        let home = git.parent().unwrap_or(&git);
        let name = home.strip_prefix(of.path).unwrap_or(home).to_owned();
        if !links.contains(&name) {
            return Err(format!("{} is a git repository of its own", name.display()));
        }
        // It may have submodules as well.
        links.extend(submodules(&|| Git::at(home))?.into_iter().map(|inner| name.join(inner)));
        if git.is_dir() {
            stores.push((git, name.display().to_string()));
        }
        filled.push(Place(name));
    }
    // The repository of a submodule lives in the git folder of the worktree,
    // even while the submodule itself is not checked out.
    let modules = of.admin.join("modules");
    let mut todo = vec![modules.clone()];
    while let Some(dir) = todo.pop() {
        if dir.join("HEAD").exists() && dir.join("objects").exists() {
            todo.push(dir.join("modules"));
            stores.push((dir.clone(), folder::within(&modules, &dir)));
            continue;
        }
        let entries = match fs::read_dir(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            other => other.map_err(|e| format!("{}: {e}", dir.display()))?,
        };
        todo.extend(entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()));
    }
    for (store, name) in stores {
        // Commits and stashes that no remote is known to have.
        let own = Git::inside(&store)
            .args(["rev-list", "--count", "HEAD", "--branches", "--glob=refs/stash"])
            .args(["--not", "--remotes"])
            .line();
        if own.as_deref() != Ok("0") {
            return Err(format!("the submodule {name} has commits of its own"));
        }
    }
    Ok(filled)
}

/// Files with a letter other than `H` in `git ls-files -v`: lower case for
/// `--assume-unchanged`, S for `--skip-worktree`.
fn marks(git: &dyn Fn() -> Git) -> Result<Vec<(u8, PathBuf)>, String> {
    let all = git().args(["ls-files", "-v", "-z"]).run()?;
    let entries = all.split(|b| *b == 0).filter(|e| e.len() > 2);
    Ok(entries.filter(|e| e[0] != b'H').map(|e| (e[0], git::path(&e[2..]))).collect())
}

/// Files that are not on disk as they are staged, and files that are not there.
fn status(git: &dyn Fn() -> Git) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
    let all = git()
        .args(["--no-optional-locks", "status", "--porcelain=v2", "-z", "--no-renames"])
        .args(["--untracked-files=all", "--ignore-submodules=none"])
        .run()?;
    let (mut different, mut missing) = (Vec::new(), Vec::new());
    for entry in all.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        match entry[0] {
            b'#' => {}
            b'?' if entry.ends_with(b"/") => {
                let name = String::from_utf8_lossy(&entry[2..entry.len() - 1]).into_owned();
                return Err(format!("{name} is a git repository of its own"));
            }
            b'?' => different.push(git::path(&entry[2..])),
            // 1 XY sub mH mI mW hH hI path
            b'1' if entry.len() > 9 => {
                let path = after(entry, b' ', 8).map(git::path).ok_or("git's status makes no sense")?;
                let submodule = &entry[5..9];
                if submodule[0] == b'S' && submodule != b"S..." {
                    return Err(format!("the submodule {} has changes of its own", path.display()));
                }
                match entry[3] {
                    b'.' => {}
                    b'D' => missing.push(path),
                    _ => different.push(path),
                }
            }
            b'u' => return Err("there are conflicts in it that are not resolved".into()),
            _ => return Err("git's status makes no sense".into()),
        }
    }
    Ok((different, missing))
}

/// What comes after the `n`th `separator`.
fn after(entry: &[u8], separator: u8, n: usize) -> Option<&[u8]> {
    entry.splitn(n + 1, |b| *b == separator).nth(n)
}

/// Put the contents of files into the repo, as they are.
fn store(of: &Subject, paths: Vec<PathBuf>) -> Result<Vec<File>, String> {
    let mut files = Vec::with_capacity(paths.len());
    let mut size = 0;
    for path in paths {
        let changed = |e| format!("{} cannot be read: {e}", path.display());
        let about = fs::symlink_metadata(of.path.join(&path)).map_err(changed)?;
        let mode = if about.is_symlink() {
            None
        } else if about.is_file() {
            size += about.len();
            Some(about.permissions().mode() & 0o777)
        } else {
            return Err(format!("{} is not a file that can be kept", path.display()));
        };
        files.push(File { path: Place(path), blob: String::new(), mode });
    }
    if size > of.room {
        return Err(TOO_LARGE.into());
    }

    let (links, regular): (Vec<_>, Vec<_>) = files.iter_mut().partition(|f| f.mode.is_none());
    for file in links {
        let target = fs::read_link(of.path.join(&file.path.0))
            .map_err(|e| format!("{} cannot be read: {e}", file.path.0.display()))?;
        file.blob = Git::at(of.path)
            .args(["hash-object", "-w", "--stdin"])
            .input(target.into_os_string().into_vec())
            .line()?;
    }
    let mut regular = regular;
    // As arguments, since names may contain line breaks. A few hundred at once,
    // since the kernel limits how much fits.
    for some in regular.chunks_mut(200) {
        let blobs = Git::at(of.path)
            .args(["hash-object", "-w", "--no-filters", "--"])
            .args(some.iter().map(|f| f.path.0.as_os_str()).collect::<Vec<&OsStr>>())
            .line()?;
        let blobs: Vec<&str> = blobs.lines().collect();
        if blobs.len() != some.len() {
            return Err("git did not store all of its files".into());
        }
        for (file, blob) in some.iter_mut().zip(blobs) {
            file.blob = blob.to_owned();
        }
    }
    Ok(files)
}

fn mark(path: &Path, option: &str, places: &[Place]) -> Result<(), String> {
    if places.is_empty() {
        return Ok(());
    }
    let input = git::list(places.iter().map(|p| p.0.as_path()));
    Git::at(path).args(["update-index", "-z", option, "--stdin"]).input(input).run().map(drop)
}

/// Delete a file of a fresh checkout, and the folders that are empty without it.
fn remove(top: &Path, file: &Path) -> io::Result<()> {
    let path = top.join(file);
    let gone = match fs::symlink_metadata(&path) {
        Err(e) => Err(e),
        // The empty folder of a submodule.
        Ok(about) if about.is_dir() => fs::remove_dir(&path),
        Ok(_) => fs::remove_file(&path),
    };
    match gone {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut parent = file.parent();
    while let Some(dir) = parent.filter(|d| !d.as_os_str().is_empty()) {
        if fs::remove_dir(top.join(dir)).is_err() {
            break;
        }
        parent = dir.parent();
    }
    Ok(())
}

impl File {
    fn git_mode(&self) -> &'static str {
        match self.mode {
            None => "120000",
            Some(mode) if mode & 0o100 != 0 => "100755",
            Some(_) => "100644",
        }
    }

    fn write(&self, top: &Path, blobs: &mut Blobs) -> io::Result<()> {
        let path = top.join(&self.path.0);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let Some(mode) = self.mode else {
            let mut target = Vec::new();
            blobs.copy(&self.blob, &mut target)?;
            return symlink(std::ffi::OsString::from_vec(target), &path);
        };
        // Closed to others until it has its own permissions back.
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
        blobs.copy(&self.blob, &mut file)?;
        file.set_permissions(fs::Permissions::from_mode(mode))
    }
}

/// A running `git cat-file --batch`.
struct Blobs {
    child: std::process::Child,
    ask: ChildStdin,
    answer: BufReader<ChildStdout>,
}

impl Blobs {
    fn open(dir: &Path) -> Result<Blobs, String> {
        let mut child = Git::at(dir)
            .args(["cat-file", "--batch"])
            .command()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("git could not be started: {e}"))?;
        let ask = child.stdin.take().expect("piped");
        let answer = BufReader::new(child.stdout.take().expect("piped"));
        Ok(Blobs { child, ask, answer })
    }

    fn copy(&mut self, blob: &str, to: &mut dyn Write) -> io::Result<()> {
        writeln!(self.ask, "{blob}")?;
        let mut header = String::new();
        self.answer.read_line(&mut header)?;
        // `<sha> blob <size>`, or `<sha> missing`
        let size: Option<u64> = header
            .strip_prefix(blob)
            .and_then(|h| h.trim_end().strip_prefix(" blob "))
            .and_then(|s| s.parse().ok());
        let size = size.ok_or_else(|| io::Error::other("the kept copy cannot be read"))?;
        let copied = io::copy(&mut (&mut self.answer).take(size), to)?;
        let mut end = [0];
        self.answer.read_exact(&mut end)?;
        match copied == size {
            true => Ok(()),
            false => Err(io::Error::other("the kept copy is cut short")),
        }
    }
}

impl Drop for Blobs {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
