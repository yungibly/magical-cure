//! How much room a checkout takes, and how much of it can be built again.

use super::command::{Answer, Git, Scratch};
use super::{each, holds_home, local::is_marked, nested::is_download};
use crate::model::{BuildDir, Disk, Epoch, Machine};
use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// Smaller build folders are counted, but not worth naming: a checkout can have
/// hundreds of `__pycache__`.
const WORTH_NAMING: u64 = 1 << 20;

/// Always filled by a tool, whatever is around them.
const BUILDS: &[&str] = &[
    "node_modules", ".next", ".nuxt", ".turbo", ".gradle", ".svelte-kit", ".parcel-cache", ".angular", ".zig-cache", "zig-cache",
    "zig-out", "__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache", ".tox", ".nox",
];

/// Usually output, but only if git ignores them.
const BUILDS_IF_IGNORED: &[&str] =
    &["build", "dist", "out", ".output", "coverage", "storybook-static", ".cache", ".vite", ".nx", ".expo", ".dart_tool", "DerivedData"];

/// Name of a folder and the file next to it that makes it certain.
const BUILDS_BESIDE: &[(&str, &[&str])] =
    &[("target", &["Cargo.toml", "pom.xml", "build.sbt"]), ("build", &["build.gradle", "build.gradle.kts"])];

/// Files that say of the folder they are in that it can be made again, see `is_marked`.
const BUILDS_INSIDE: &[&str] = &["CACHEDIR.TAG", "pyvenv.cfg", "CMakeCache.txt"];

/// Measure `checkout`, leaving out the worktrees nested in it.
///
/// This is what removing it would free: a file that is also linked from somewhere
/// else, as pnpm and uv do from their stores, would stay and does not count.
pub fn measure(checkout: &Path, nested: &[PathBuf]) -> Disk {
    let Some(root) = checkout.symlink_metadata().ok().filter(|_| !holds_home(checkout)) else {
        return Disk::default();
    };
    let walk = Walk {
        root: checkout,
        device: root.dev(),
        nested: nested.iter().map(PathBuf::as_path).collect(),
        todo: Mutex::new((vec![Folder { path: checkout.to_path_buf(), build: None, foreign: false }], 0)),
        more: Condvar::new(),
        builds: Mutex::new(vec![]),
        repos: Mutex::new(vec![]),
    };
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).min(4);
    let tallies: Vec<Tally> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads).map(|_| scope.spawn(|| walk.work())).collect();
        workers.into_iter().filter_map(|w| w.join().ok()).collect()
    });

    let mut sum = Tally { total: root.blocks() * 512, ..Tally::default() };
    for tally in tallies {
        sum.total += tally.total;
        sum.links.extend(tally.links);
        for (build, (bytes, touched)) in tally.builds {
            let entry = sum.builds.entry(build).or_default();
            *entry = (entry.0 + bytes, entry.1.max(touched));
        }
    }
    // Several names for one file: count it once, if all of its names are in here.
    sum.links.sort_unstable_by_key(|l| l.inode);
    for names in sum.links.chunk_by(|a, b| a.inode == b.inode) {
        let file = &names[0];
        if names.len() as u64 != file.names {
            continue;
        }
        sum.total += file.bytes;
        if let Some(build) = file.build.filter(|_| names.iter().all(|n| n.build == file.build)) {
            sum.builds.entry(build).or_default().0 += file.bytes;
        }
    }

    let found = walk.builds.into_inner().unwrap_or_default();
    let mut builds: Vec<(Build, u64, Epoch)> = found
        .into_iter()
        .enumerate()
        .filter_map(|(i, build)| {
            let (bytes, touched) = *sum.builds.get(&i)?;
            (!build.spoiled && bytes >= WORTH_NAMING).then_some((build, bytes, touched))
        })
        .collect();
    let mut repos = walk.repos.into_inner().unwrap_or_default();
    keep_certain(checkout, &mut builds, &mut repos);
    let mut downloads = each(&repos, |repo| is_download(repo, checkout)).into_iter();
    repos.retain(|_| downloads.next() == Some(false));
    builds.retain(|(build, ..)| !repos.iter().any(|repo| repo.starts_with(&build.path)));
    repos.sort();
    // One in another one goes without saying.
    repos.dedup_by(|inner, outer| inner.starts_with(outer));
    let name = |path: &Path| path.strip_prefix(checkout).unwrap_or(path).to_string_lossy().into_owned();
    let mut builds: Vec<BuildDir> = builds
        .into_iter()
        .map(|(build, bytes, touched)| BuildDir { name: name(&build.path), path: build.path, bytes, touched })
        .collect();
    builds.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.name.cmp(&b.name)));
    Disk { total: sum.total, builds, repos: repos.iter().map(|r| name(r)).collect() }
}

/// Leave out what git tracks, submodules among it, and what is only a build
/// folder if git ignores it. If git does not answer, no build folder is certain,
/// and every repo is one.
fn keep_certain(checkout: &Path, builds: &mut Vec<(Build, u64, Epoch)>, repos: &mut Vec<PathBuf>) {
    if builds.is_empty() && repos.is_empty() {
        return;
    }
    let ask = || -> Answer<(Vec<u8>, HashSet<PathBuf>)> {
        let scratch = Scratch::new()?;
        let git = Git::checkout(checkout, &scratch, Instant::now() + Duration::from_secs(20));
        let ours = || builds.iter().map(|(b, ..)| b.path.as_os_str());
        let tracked = {
            #[cfg(target_os = "macos")]
            {
                // No pathspec filter: git's pathspecs are case-sensitive even when
                // `core.ignoreCase=true`, so `Target/user.txt` would be missed for `target`.
                git.clone().read(["ls-files", "-z", "--full-name", "--recurse-submodules"])?
            }
            #[cfg(not(target_os = "macos"))]
            {
                let paths = ours().chain(repos.iter().map(|r| r.as_os_str()));
                let list = ["ls-files", "-z", "--full-name", "--recurse-submodules", "--"].map(OsStr::new);
                git.clone().env("GIT_LITERAL_PATHSPECS", "1").read(list.into_iter().chain(paths))?
            }
        };
        let input: Vec<u8> = ours().flat_map(|p| [p.as_bytes(), b"\0"].concat()).collect();
        // 1 if none of them is ignored.
        let ignored = git.run(["check-ignore", "-z", "--stdin"], &input, &[0, 1])?;
        let ignored = ignored.split(|b| *b == 0).map(|p| PathBuf::from(OsStr::from_bytes(p))).collect();
        Ok((tracked, ignored))
    };
    let Ok((tracked, ignored)) = ask() else {
        builds.clear();
        return;
    };
    let candidates: Vec<&Path> = builds
        .iter()
        .map(|(b, ..)| b.path.as_path())
        .chain(repos.iter().map(PathBuf::as_path))
        .collect();
    let Ok(tracked_set) = tracked_in(checkout, &candidates, &tracked) else {
        builds.clear();
        return;
    };
    let build_count = builds.len();
    let mut idx = 0;
    builds.retain(|(build, ..)| {
        let keep = (build.certain || ignored.contains(&build.path)) && !tracked_set.contains(&idx);
        idx += 1;
        keep
    });
    let mut idx = build_count;
    repos.retain(|_| {
        let keep = !tracked_set.contains(&idx);
        idx += 1;
        keep
    });
}

/// Which indices of `candidates` (folders inside `checkout`) contain at least one
/// path from NUL-separated `git ls-files -z` output `tracked`.
///
/// Matches both exact paths and on-disk `(dev, ino)` of tracked prefixes, so
/// case or Unicode-normalization differences (as on macOS APFS) cannot hide a
/// tracked file inside a build folder. Fails closed if metadata cannot be read
/// for a reason other than `NotFound` or `NotADirectory`.
pub(crate) fn tracked_in(checkout: &Path, candidates: &[&Path], tracked: &[u8]) -> Result<HashSet<usize>, String> {
    let mut matched = HashSet::new();
    if candidates.is_empty() || tracked.is_empty() {
        return Ok(matched);
    }
    let mut exact: HashMap<&[u8], Vec<usize>> = HashMap::new();
    let mut wanted_at: Vec<HashSet<(u64, u64)>> = Vec::new();
    let mut target_ids: HashMap<(u64, u64), Vec<usize>> = HashMap::new();

    for (idx, candidate) in candidates.iter().enumerate() {
        let Ok(rel) = candidate.strip_prefix(checkout) else { continue };
        let bytes = rel.as_os_str().as_bytes();
        if bytes.is_empty() {
            continue;
        }
        exact.entry(bytes).or_default().push(idx);
        let mut prefix = checkout.to_path_buf();
        let mut last_id = None;
        for (depth, comp) in rel.components().enumerate() {
            prefix.push(comp);
            let meta = match fs::symlink_metadata(&prefix) {
                Ok(meta) => meta,
                Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
                    last_id = None;
                    break;
                }
                Err(e) => return Err(format!("{} cannot be read: {e}", prefix.display())),
            };
            let id = (meta.dev(), meta.ino());
            if wanted_at.len() <= depth {
                wanted_at.push(HashSet::new());
            }
            wanted_at[depth].insert(id);
            last_id = Some(id);
        }
        if let Some(id) = last_id {
            target_ids.entry(id).or_default().push(idx);
        }
    }

    let mut dir_id: HashMap<&[u8], Option<(u64, u64)>> = HashMap::new();
    let max_exact_depth = exact.keys().map(|k| k.iter().filter(|&&b| b == b'/').count() + 1).max().unwrap_or(0);
    let max_depth = wanted_at.len().max(max_exact_depth);

    for entry in tracked.split(|&b| b == 0).filter(|e| !e.is_empty()) {
        if matched.len() == candidates.len() {
            break;
        }
        let mut pos = 0;
        let mut depth = 0;
        let mut check_inode = !wanted_at.is_empty();
        while depth < max_depth && pos < entry.len() {
            let end = entry[pos..].iter().position(|&b| b == b'/').map_or(entry.len(), |i| pos + i);
            let prefix = &entry[..end];
            if let Some(indices) = exact.get(prefix) {
                matched.extend(indices.iter().copied());
            }
            if check_inode {
                if depth < wanted_at.len() {
                    let id = match dir_id.get(prefix) {
                        Some(cached) => *cached,
                        None => {
                            let full = checkout.join(OsStr::from_bytes(prefix));
                            let id = match fs::symlink_metadata(&full) {
                                Ok(meta) => Some((meta.dev(), meta.ino())),
                                Err(e)
                                    if matches!(
                                        e.kind(),
                                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                                    ) =>
                                {
                                    None
                                }
                                Err(e) => return Err(format!("{} cannot be read: {e}", full.display())),
                            };
                            dir_id.insert(prefix, id);
                            id
                        }
                    };
                    if let Some(id) = id {
                        if let Some(indices) = target_ids.get(&id) {
                            matched.extend(indices.iter().copied());
                        }
                        if !wanted_at[depth].contains(&id) {
                            check_inode = false;
                        }
                    } else {
                        check_inode = false;
                    }
                } else {
                    check_inode = false;
                }
            }
            depth += 1;
            pos = end + 1;
        }
    }
    Ok(matched)
}

// ----------------------------------------------------------------------- walk

struct Walk<'a> {
    root: &'a Path,
    device: u64,
    nested: HashSet<&'a Path>,
    /// Folders to look at, and how many are being looked at right now.
    todo: Mutex<(Vec<Folder>, usize)>,
    more: Condvar,
    builds: Mutex<Vec<Build>>,
    /// Folders with a `.git` of their own.
    repos: Mutex<Vec<PathBuf>>,
}

struct Folder {
    path: PathBuf,
    /// The build folder it is part of, and how deep in it.
    build: Option<(usize, usize)>,
    /// Part of another repo, about which this one knows nothing.
    foreign: bool,
}

struct Build {
    path: PathBuf,
    certain: bool,
    /// There is a worktree in it, so it must not be deleted.
    spoiled: bool,
}

#[derive(Default)]
struct Tally {
    total: u64,
    builds: HashMap<usize, (u64, Epoch)>,
    links: Vec<Link>,
}

/// One of the names of a file that has several.
struct Link {
    inode: u64,
    names: u64,
    bytes: u64,
    build: Option<usize>,
}

impl Walk<'_> {
    fn work(&self) -> Tally {
        // Whatever else is going on is more important than this.
        crate::engine::step_back();
        let mut tally = Tally::default();
        let mut todo = self.todo.lock().unwrap();
        loop {
            if let Some(folder) = todo.0.pop() {
                todo.1 += 1;
                drop(todo);
                // The others wait for this one, whatever happens to it.
                let mut inner = catch_unwind(AssertUnwindSafe(|| self.look(folder, &mut tally))).unwrap_or_default();
                todo = self.todo.lock().unwrap();
                todo.0.append(&mut inner);
                todo.1 -= 1;
                self.more.notify_all();
            } else if todo.1 == 0 {
                return tally;
            } else {
                todo = self.more.wait(todo).unwrap();
            }
        }
    }

    /// Count what is in a folder. Returns the folders in it.
    fn look(&self, folder: Folder, tally: &mut Tally) -> Vec<Folder> {
        let Ok(entries) = fs::read_dir(&folder.path) else {
            return vec![];
        };
        let entries: Vec<(OsString, fs::Metadata)> =
            entries.flatten().filter_map(|e| Some((e.file_name(), e.metadata().ok()?))).collect();
        let has = |name: &str| entries.iter().any(|(n, _)| n == name);
        let is_root = folder.path == self.root;
        let is_repo = !is_root && has(".git");

        let mut build = folder.build;
        if build.is_none() && !is_root && !folder.foreign && !is_repo {
            if let Some(certain) = is_build(&folder.path, &has) {
                let mut builds = self.builds.lock().unwrap();
                builds.push(Build { path: folder.path.clone(), certain, spoiled: false });
                build = Some((builds.len() - 1, 0));
                let entry = tally.builds.entry(builds.len() - 1).or_default();
                if let Ok(meta) = folder.path.symlink_metadata() {
                    // Its own entry was counted before we knew what it is.
                    *entry = (meta.blocks() * 512, meta.mtime());
                }
            }
        }
        // What git keeps for itself is left to git.
        let in_git = || folder.path.strip_prefix(self.root).is_ok_and(|p| p.iter().any(|name| name == ".git"));
        if is_repo && !in_git() {
            self.repos.lock().unwrap().push(folder.path.clone());
        }

        let mut inner = vec![];
        for (name, meta) in &entries {
            let bytes = meta.blocks() * 512;
            if meta.is_dir() {
                let path = folder.path.join(name);
                if self.nested.contains(path.as_path()) {
                    if let Some((build, _)) = build {
                        self.builds.lock().unwrap()[build].spoiled = true;
                    }
                    continue;
                }
                if meta.dev() != self.device {
                    continue;
                }
                inner.push(Folder {
                    path,
                    build: build.map(|(b, depth)| (b, depth + 1)),
                    // What git keeps for itself is not up for judgement either.
                    foreign: folder.foreign || is_repo || name == ".git",
                });
            } else if meta.nlink() > 1 {
                tally.links.push(Link { inode: meta.ino(), names: meta.nlink(), bytes, build: build.map(|b| b.0) });
                continue;
            }
            tally.total += bytes;
            if let Some((build, depth)) = build {
                let entry = tally.builds.entry(build).or_default();
                entry.0 += bytes;
                if depth < 2 {
                    entry.1 = entry.1.max(meta.mtime());
                }
            }
        }
        inner
    }
}

/// Some(true) if this folder can be built again, Some(false) if so when git ignores it.
/// `has` knows what is in it, so that it need not be read again.
fn is_build(folder: &Path, has: &dyn Fn(&str) -> bool) -> Option<bool> {
    let name = folder.file_name()?.to_str()?;
    let is_beside = |file: &&str| folder.with_file_name(file).symlink_metadata().is_ok();
    let beside = BUILDS_BESIDE.iter().any(|(n, files)| *n == name && files.iter().any(is_beside));
    if BUILDS.contains(&name) || beside || BUILDS_INSIDE.iter().any(|f| has(f)) && is_marked(folder) {
        return Some(true);
    }
    BUILDS_IF_IGNORED.contains(&name).then_some(false)
}

// ----------------------------------------------------------------- free space

/// Fill in the disk part of `Machine` for the filesystem that holds `path`.
pub fn free_space(path: &Path, machine: &mut Machine) {
    for path in path.ancestors() {
        let Ok(name) = CString::new(path.as_os_str().as_bytes()) else {
            return;
        };
        // SAFETY: all fields of statvfs are numbers, for which zero is fine.
        let mut info: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: a C string and a struct that both outlive the call.
        if unsafe { libc::statvfs(name.as_ptr(), &mut info) } == 0 {
            machine.disk_total = info.f_blocks as u64 * info.f_frsize as u64;
            // Not f_bfree: part of that is reserved for root.
            machine.disk_free = info.f_bavail as u64 * info.f_frsize as u64;
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{write, Kit};
    use super::*;

    const MB: usize = 1 << 20;

    fn blob(dir: &Path, file: &str, bytes: usize) {
        write(dir, file, &"x".repeat(bytes));
    }

    fn names(disk: &Disk) -> Vec<&str> {
        disk.builds.iter().map(|b| b.name.as_str()).collect()
    }

    #[test]
    fn builds_are_told_from_work() {
        let kit = Kit::new();
        let root = &kit.shop;
        write(root, ".gitignore", "node_modules\ntarget\n/dist\n/web/dist\n.venv\nout\n");
        blob(root, "node_modules/a/index.js", 5 * MB);
        blob(root, "node_modules/b/node_modules/c/index.js", MB);
        // A folder that happens to be called target, and a real one.
        blob(root, "docs/target/plan.txt", 2 * MB);
        write(root, "engine/Cargo.toml", "");
        blob(root, "engine/target/debug/engine", 4 * MB);
        // Ignored, not ignored, and ignored but tracked all the same.
        blob(root, "dist/bundle.js", 3 * MB);
        blob(root, "pages/dist/hand-made.html", 2 * MB);
        blob(root, "web/dist/kept.js", 2 * MB);
        kit.git(root, &["add", "-f", "web/dist/kept.js"]);
        // An environment, and a folder that only sounds like one.
        write(root, "py/.venv/pyvenv.cfg", "");
        blob(root, "py/.venv/lib/x.py", 2 * MB);
        blob(root, "other/.venv/notes.txt", 2 * MB);
        // Too small to mention.
        write(root, "py/__pycache__/x.pyc", "x");
        // Somebody works in a clone inside of a build folder, and in one outside.
        blob(root, "out/blob", 2 * MB);
        kit.git(root, &["init", "-q", "out/clone"]);
        kit.git(root, &["init", "-q", "clone"]);
        blob(root, "clone/node_modules/x.js", 2 * MB);
        // `cmake .` and `python -m venv .`: what is built is next to the work.
        for (place, mark, work) in [("proto", "CMakeCache.txt", "CMakeLists.txt"), ("tool", "pyvenv.cfg", "main.py")] {
            write(root, &format!("{place}/{mark}"), "");
            write(root, &format!("{place}/{work}"), "work");
            blob(root, &format!("{place}/lib/x"), 2 * MB);
        }
        // What a tool has cloned is part of the build, but not what is made in it.
        kit.git(root, &["clone", "-q", ".", "dist/download"]);
        kit.git(root, &["clone", "-q", ".", "download"]);
        kit.git(root, &["init", "-q", "download/node_modules/work"]);

        let disk = measure(root, &[]);
        assert_eq!(names(&disk), ["node_modules", "engine/target", "dist", "py/.venv"]);
        assert!(disk.builds[0].bytes >= 6 * MB as u64 && disk.builds[0].bytes < 7 * MB as u64);
        assert!(disk.total > disk.builds_total() + 10 * MB as u64);
        assert_eq!(disk.builds[1].path, root.join("engine/target"));
        assert!(disk.builds[1].touched > 0);
        assert_eq!(disk.repos, ["clone", "download/node_modules/work", "out/clone"]);
    }

    #[test]
    fn a_submodule_is_no_other_repo() {
        let kit = Kit::new();
        for name in ["deep", "library"] {
            kit.git(&kit.dir, &["clone", "-q", "shop", name]);
        }
        kit.git(&kit.dir.join("library"), &["submodule", "add", "-q", "../deep", "lib/deep"]);
        kit.commit(&kit.dir.join("library"), "deep");
        kit.git(&kit.shop, &["submodule", "add", "-q", "../library", "library"]);
        kit.commit(&kit.shop, "library");
        let path = kit.worktree("feature");
        kit.git(&path, &["submodule", "update", "-q", "--init", "--recursive"]);
        assert!(path.join("library/lib/deep/.git").exists());
        assert_eq!(measure(&path, &[]).repos, [""; 0]);
        // Somebody's clone, and one more in it.
        for place in ["library/vendor/foo", "library/vendor/foo/x", "library/vendor/foo-bar"] {
            kit.git(&path, &["init", "-q", place]);
        }
        assert_eq!(measure(&path, &[]).repos, ["library/vendor/foo", "library/vendor/foo-bar"]);
    }

    #[test]
    fn links_are_counted_once_or_not_at_all() {
        let kit = Kit::new();
        let before = measure(&kit.shop, &[]).total;
        blob(&kit.shop, "node_modules/real", 2 * MB);
        fs::hard_link(kit.shop.join("node_modules/real"), kit.shop.join("node_modules/again")).unwrap();
        blob(&kit.dir, "store/shared", 8 * MB);
        fs::hard_link(kit.dir.join("store/shared"), kit.shop.join("node_modules/shared")).unwrap();
        std::os::unix::fs::symlink(kit.dir.join("store"), kit.shop.join("node_modules/link")).unwrap();
        let disk = measure(&kit.shop, &[]);
        let grown = disk.total - before;
        assert!(grown >= 2 * MB as u64 && grown < 3 * MB as u64, "{grown}");
        assert_eq!(disk.builds[0].bytes, grown);
    }

    #[test]
    fn nested_worktrees_are_left_out() {
        let kit = Kit::new();
        let inner = kit.shop.join(".claude/worktrees/inner");
        kit.git(&kit.shop, &["worktree", "add", "-q", inner.to_str().unwrap()]);
        blob(&inner, "node_modules/x", 5 * MB);
        let nested = [inner.clone()];
        let disk = measure(&kit.shop, &nested);
        assert!(disk.total < MB as u64);
        assert!(disk.builds.is_empty());
        assert_eq!(names(&measure(&inner, &[])), ["node_modules"]);
        // Not a single byte for what is not there.
        assert_eq!(measure(&kit.dir.join("nowhere"), &[]), Disk::default());
    }

    #[test]
    fn tracked_in_catches_exact_nested_and_inode_aliases() {
        let kit = Kit::empty();
        let root = &kit.dir;
        write(root, "engine/target/debug/a", "x");
        write(root, "target_other/a", "x");
        write(root, "dist/a", "x");
        let real = root.join("same");
        let alias = root.join("same-alias");
        fs::write(&real, "x").unwrap();
        fs::hard_link(&real, &alias).unwrap();

        let target = root.join("engine/target");
        let other = root.join("target_other");
        let dist = root.join("dist");
        let candidates = [target.as_path(), other.as_path(), dist.as_path(), real.as_path()];
        let tracked = b"src/main.rs\0engine/target/keep.txt\0target_other_2/x\0same-alias\0";
        let matched = tracked_in(root, &candidates, tracked).unwrap();
        assert!(matched.contains(&0));
        assert!(matched.contains(&3));
        assert!(!matched.contains(&1));
        assert!(!matched.contains(&2));
    }

    #[test]
    fn tracked_file_under_other_case_protects_build_dir() {
        let kit = Kit::new();
        let root = &kit.shop;
        write(root, "Cargo.toml", "");
        write(root, "Target/user.txt", "keep me");
        kit.git(root, &["add", "Cargo.toml"]);
        kit.git(root, &["add", "-f", "--", "Target/user.txt"]);
        kit.commit(root, "track Target");
        if fs::symlink_metadata(root.join("target")).is_err() {
            // Case-sensitive filesystem: APFS case-collision cannot occur here.
            return;
        }
        fs::rename(root.join("Target"), root.join("target-tmp")).unwrap();
        fs::rename(root.join("target-tmp"), root.join("target")).unwrap();
        blob(root, "target/debug/app", 2 * MB);
        assert!(names(&measure(root, &[])).is_empty());
    }

    #[test]
    fn tracked_in_fails_closed_on_unreadable_metadata() {
        // Root bypasses mode 000 directory permissions.
        // SAFETY: plain syscall, cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let kit = Kit::empty();
        let root = &kit.dir;
        write(root, "locked/target/a", "x");
        let locked = root.join("locked");
        let target = locked.join("target");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let res = tracked_in(root, &[target.as_path()], b"locked/target/keep.txt\0");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(res.is_err(), "expected Err on PermissionDenied, got {res:?}");
    }

    #[test]
    fn free_space_of_a_folder_that_is_gone() {
        let mut machine = Machine::default();
        free_space(Path::new("/nowhere/at/all"), &mut machine);
        assert!(machine.disk_total > 0 && machine.disk_free <= machine.disk_total);
    }
}
