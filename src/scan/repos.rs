//! Finding repositories.

use super::canonical;
use super::git::read_link_file;
use std::collections::HashSet;
use std::ffi::{CString, OsStr};
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Where to look.
#[derive(Clone, Debug)]
pub enum Scope {
    /// The whole machine: the repo we are in, those that running programs are in,
    /// those seen before, those that agents have worked in, their neighbours, and a
    /// shallow walk of the home folder.
    Everywhere,
    /// Only these folders, and the repos below them.
    Only(Vec<PathBuf>),
}

/// How far below the home folder a repo is looked for. Enough for
/// `~/go/src/github.com/somebody/project`.
const DEPTH: usize = 5;
/// The same for a folder outside of it that cure was started in.
const NEAR: usize = 2;
/// Look into no more folders than this. The nearest come first.
const FOLDERS: usize = 20_000;
/// Remember no more than this many repos.
const MEMORY: usize = 500;

/// Large, and nobody keeps repos in them. Hidden folders are skipped anyway.
const SKIPPED: &[&str] = &[
    "node_modules", "target", "build", "dist", "vendor", "venv", "__pycache__", "site-packages", "Library", "Applications", "Music",
    "Movies", "Pictures", "Videos", "snap", "Android", "miniconda3", "anaconda3", "miniforge3", "Steam", "lost+found",
];

/// Agents that keep their worktrees in a hidden folder of the home folder.
const AGENT_FOLDERS: &[&str] = &[".codex/worktrees", ".claude/worktrees", ".cursor/worktrees"];

/// Call `found` with the common git dir (see [`crate::model::Repo::id`]) of each
/// repo, once each, likeliest first. `hints` are folders that programs run in.
pub fn discover(scope: &Scope, hints: &[PathBuf], found: &mut dyn FnMut(PathBuf)) {
    Places::of_this_machine().discover(scope, hints, found)
}

/// Remember these repos, so that the next start finds them right away wherever
/// they are. The one file that cure writes while looking, and it is its own.
pub fn remember(ids: &[PathBuf]) {
    // Not being able to costs a little time at the next start, nothing else.
    let _ = Places::of_this_machine().remember(ids);
}

struct Places {
    home: PathBuf,
    /// Where cure keeps its own files.
    state: PathBuf,
    here: PathBuf,
    /// For what is not meant to stay. Tests leave repos there by the hundred.
    temp: Vec<PathBuf>,
}

impl Places {
    fn of_this_machine() -> Self {
        let folder = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
        let home = folder("HOME").unwrap_or_default();
        let state = folder("XDG_STATE_HOME").unwrap_or_else(|| home.join(".local/state"));
        let mut temp = vec![
            canonical(&std::env::temp_dir()),
            canonical(Path::new("/tmp")),
            canonical(Path::new("/var/tmp")),
        ];
        temp.sort();
        temp.dedup();
        Places { home, state: state.join("cure"), here: std::env::current_dir().unwrap_or_default(), temp }
    }

    fn discover(&self, scope: &Scope, hints: &[PathBuf], found: &mut dyn FnMut(PathBuf)) {
        let mut seen = HashSet::new();
        let mut report = |id: PathBuf| {
            if seen.insert(id.clone()) {
                found(id);
            }
        };
        match scope {
            Scope::Only(paths) => {
                for path in paths {
                    let path = canonical(&self.here.join(path));
                    let around = repo_at(&path);
                    // A home folder that is a repo (of settings, usually) contains
                    // everything. That is not what was asked for.
                    if around.is_none() || around == repo_in(&self.home) {
                        walk(&path, DEPTH, &mut report);
                    }
                    around.into_iter().for_each(&mut report);
                }
            }
            Scope::Everywhere => {
                let here = repo_at(&self.here);
                if here.is_none() && self.is_outside(&self.here) {
                    walk(&self.here, NEAR, &mut report);
                }
                let mut known: Vec<PathBuf> = here.into_iter().chain(hints.iter().filter_map(|h| repo_at(h))).collect();
                known.extend(self.remembered());
                known.extend(self.known_to_agents().iter().filter_map(|p| repo_at(p)));
                known.iter().cloned().for_each(&mut report);
                let mut around: Vec<&Path> = known.iter().filter_map(|id| self.around(id)).collect();
                around.sort();
                around.dedup();
                around.into_iter().for_each(|folder| walk(folder, 1, &mut report));
                if self.home.is_absolute() {
                    walk(&self.home, DEPTH, &mut report);
                    for folder in AGENT_FOLDERS {
                        walk(&self.home.join(folder), DEPTH, &mut report);
                    }
                }
            }
        }
    }

    /// The folder that a repo outside of the home folder is in: where one is,
    /// there are others.
    fn around<'a>(&self, id: &'a Path) -> Option<&'a Path> {
        let checkout = if id.ends_with(".git") { id.parent()? } else { id };
        let folder = checkout.parent()?;
        let is_inside = folder.iter().any(|name| name == ".git");
        (!is_inside && self.is_outside(folder)).then_some(folder)
    }

    /// Outside of the home folder, and not among what is not meant to stay.
    fn is_outside(&self, folder: &Path) -> bool {
        !folder.starts_with(&self.home) && !self.temp.iter().any(|t| folder.starts_with(t))
    }

    fn remembered(&self) -> Vec<PathBuf> {
        let Ok(text) = fs::read(self.state.join("repos.json")) else {
            return vec![];
        };
        let ids: Vec<PathBuf> = serde_json::from_slice(&text).unwrap_or_default();
        ids.into_iter().filter(|id| is_git_dir(id)).collect()
    }

    fn remember(&self, ids: &[PathBuf]) -> std::io::Result<()> {
        let before = self.remembered();
        let mut all: Vec<&PathBuf> = vec![];
        // JSON is text: a path that is not cannot be kept.
        for id in ids.iter().chain(&before).filter(|id| id.to_str().is_some()) {
            if !all.contains(&id) {
                all.push(id);
            }
        }
        all.truncate(MEMORY);
        if all.iter().all(|id| before.contains(id)) {
            return Ok(());
        }
        fs::create_dir_all(&self.state)?;
        // Written next to it and moved into place, so that it is never half a file.
        let draft = self.state.join(format!("repos.json.{}", std::process::id()));
        let written = fs::File::create(&draft).and_then(|mut file| {
            serde_json::to_writer_pretty(&mut file, &all)?;
            file.write_all(b"\n")
        });
        written.and_then(|()| fs::rename(&draft, self.state.join("repos.json"))).inspect_err(|_| {
            let _ = fs::remove_file(&draft);
        })
    }

    /// Folders that Claude Code and Codex have been used in, from their settings.
    fn known_to_agents(&self) -> Vec<PathBuf> {
        let mut folders = vec![];
        if let Ok(text) = fs::read(self.home.join(".claude.json")) {
            let settings: serde_json::Value = serde_json::from_slice(&text).unwrap_or_default();
            folders.extend(settings["projects"].as_object().into_iter().flat_map(|p| p.keys()).map(PathBuf::from));
        }
        if let Ok(text) = fs::read_to_string(self.home.join(".codex/config.toml")) {
            // [projects."/home/me/shop"]
            let names = text.lines().filter_map(|l| l.trim().strip_prefix("[projects.\"")?.strip_suffix("\"]"));
            folders.extend(names.map(PathBuf::from));
        }
        folders.retain(|f| f.is_absolute());
        folders
    }
}

/// Report the repos below a folder. Does not look into a repo, except into
/// `top` itself: some people keep their whole home folder in one. Links are only
/// followed out of `top` itself, for those whose projects are on a larger disk.
fn walk(top: &Path, depth: usize, report: &mut dyn FnMut(PathBuf)) {
    let Ok(device) = top.metadata().map(|m| m.dev()) else {
        return;
    };
    // Level by level: what is close to home is likelier to matter.
    let mut level = vec![top.to_path_buf()];
    let mut left_to_look = FOLDERS;
    for left in (0..=depth).rev() {
        let mut next = vec![];
        for folder in level {
            let Some(rest) = left_to_look.checked_sub(1) else {
                return;
            };
            left_to_look = rest;
            let Ok(entries) = fs::read_dir(&folder) else {
                continue;
            };
            let entries: Vec<_> = entries.flatten().map(|e| (e.file_name(), e)).collect();
            let has = |name: &str| entries.iter().any(|(n, _)| n == name);
            if has(".git") || (has("HEAD") && has("objects") && has("refs")) {
                repo_in(&folder).into_iter().for_each(&mut *report);
                if folder != top {
                    continue;
                }
            }
            if left == 0 {
                continue;
            }
            for (name, entry) in entries {
                if name.as_bytes().starts_with(b".") || SKIPPED.iter().any(|s| name == *s) {
                    continue;
                }
                let path = match entry.file_type() {
                    Ok(kind) if kind.is_dir() => entry.path(),
                    Ok(kind) if kind.is_symlink() && folder == top => match entry.path().canonicalize() {
                        Ok(path) if path.is_dir() && !path.starts_with(top) && !top.starts_with(&path) => path,
                        _ => continue,
                    },
                    _ => continue,
                };
                if path.symlink_metadata().is_ok_and(|m| m.dev() == device || is_on_a_disk(&path)) {
                    next.push(path);
                }
            }
        }
        next.sort();
        level = next;
    }
}

/// False for what is on somebody else's machine, where each look takes long, and
/// for what is made up, like `/proc`.
fn is_on_a_disk(path: &Path) -> bool {
    let Ok(name) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: all fields of statfs are numbers (or C char arrays), for which zero is fine.
    let mut info: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: a C string and a struct that both outlive the call.
    if unsafe { libc::statfs(name.as_ptr(), &mut info) } != 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        // ext, xfs, btrfs, zfs, f2fs, bcachefs, and what containers have.
        const DISKS: &[u32] = &[0xEF53, 0x5846_5342, 0x9123_683E, 0x2FC1_2FC1, 0xF2F5_2010, 0xCA45_1A4E, 0x794C_7630];
        DISKS.contains(&(info.f_type as u32))
    }
    #[cfg(target_os = "macos")]
    {
        const VIRTUAL: &[&[u8]] = &[b"devfs", b"autofs", b"fdesc", b"volfs"];
        if info.f_flags & (libc::MNT_LOCAL as u32) == 0 {
            return false;
        }
        let kind = c_str_bytes(&info.f_fstypename);
        !VIRTUAL.contains(&kind.as_slice())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = info;
        true
    }
}

#[cfg(any(target_os = "macos", test))]
fn c_str_bytes(raw: &[libc::c_char]) -> Vec<u8> {
    let len = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    #[allow(clippy::unnecessary_cast)]
    raw[..len].iter().map(|&b| b as u8).collect()
}

/// The repo that contains `path`.
fn repo_at(path: &Path) -> Option<PathBuf> {
    let path = canonical(path);
    path.ancestors().filter(|a| a.is_absolute()).find_map(repo_in)
}

/// The repo whose checkout (or bare repo) is this very folder.
fn repo_in(folder: &Path) -> Option<PathBuf> {
    let dot_git = folder.join(".git");
    let git_dir = match read_link_file(&dot_git) {
        // A linked worktree or a submodule.
        Some(target) => target,
        None if is_git_dir(&dot_git) => dot_git,
        None if is_git_dir(folder) => folder.to_path_buf(),
        None => return None,
    };
    // A worktree has its own git dir, which names the one it shares with the others.
    let common = match fs::read(git_dir.join("commondir")) {
        Ok(common) => git_dir.join(OsStr::from_bytes(common.trim_ascii())),
        Err(_) => git_dir,
    };
    common.canonicalize().ok().filter(|c| is_git_dir(c))
}

fn is_git_dir(path: &Path) -> bool {
    path.join("HEAD").symlink_metadata().is_ok() && path.join("objects").is_dir() && path.join("refs").is_dir()
}

#[cfg(test)]
mod tests {
    use super::super::tests::{write, Kit};
    use super::*;

    fn places(kit: &Kit) -> Places {
        Places { home: kit.dir.join("home"), state: kit.dir.join("state/cure"), here: kit.dir.join("home"), temp: vec![kit.dir.join("temp")] }
    }

    fn repo(kit: &Kit, path: &str) -> PathBuf {
        let path = kit.dir.join(path);
        fs::create_dir_all(&path).unwrap();
        kit.git(&path, &["init", "-q", "-b", "main"]);
        path.join(".git")
    }

    fn found(places: &Places, scope: Scope, hints: &[PathBuf]) -> Vec<PathBuf> {
        let mut ids = vec![];
        places.discover(&scope, hints, &mut |id| ids.push(id));
        ids
    }

    #[test]
    fn everywhere() {
        let kit = Kit::empty();
        let near = repo(&kit, "home/near");
        let deep = repo(&kit, "home/a/b/c/d/deep");
        repo(&kit, "home/a/b/c/d/e/too-deep");
        repo(&kit, "home/.hidden/x");
        repo(&kit, "home/a/node_modules/x");
        repo(&kit, "home/near/inside");
        kit.git(&kit.dir.join("home"), &["init", "-q", "--bare", "bare.git"]);
        let bare = kit.dir.join("home/bare.git");
        let running = repo(&kit, "elsewhere/running");
        let agent = repo(&kit, "elsewhere/agent");
        let neighbour = repo(&kit, "elsewhere/neighbour");
        write(&kit.dir, "home/.claude.json", &format!("{{\"projects\":{{\"{}/elsewhere/agent\":{{}}}}}}", kit.dir.display()));
        fs::create_dir_all(kit.dir.join("elsewhere/running/src")).unwrap();
        let (test, _) = (repo(&kit, "temp/test"), repo(&kit, "temp/other-test"));
        let far = repo(&kit, "large/disk/far");
        for (to, name) in [("large", "home/link"), ("large", "home/a/link"), ("home/a", "home/loop"), ("", "home/up")] {
            std::os::unix::fs::symlink(kit.dir.join(to), kit.dir.join(name)).unwrap();
        }

        let places = places(&kit);
        let hints = ["elsewhere/running/src", "elsewhere/running", "temp/test"].map(|p| kit.dir.join(p));
        assert_eq!(found(&places, Scope::Everywhere, &hints), [&running, &test, &agent, &neighbour, &bare, &near, &far, &deep].map(Clone::clone));

        // Remembered without the hint, forgotten once it is gone.
        places.remember(&[running.clone(), near.clone()]).unwrap();
        places.remember(std::slice::from_ref(&deep)).unwrap();
        assert!(found(&places, Scope::Everywhere, &[]).contains(&running));
        fs::remove_dir_all(kit.dir.join("elsewhere/running")).unwrap();
        assert!(!found(&places, Scope::Everywhere, &[]).contains(&running));
        assert_eq!(places.remembered(), [deep, near]);

        // A folder of projects somewhere else.
        let there = Places { here: kit.dir.join("elsewhere"), ..self::places(&kit) };
        assert_eq!(found(&there, Scope::Everywhere, &[])[..2], [agent, neighbour]);
        write(&places.state, "repos.json", "not json");
        assert!(places.remembered().is_empty());
        assert_eq!(fs::read_dir(&places.state).unwrap().count(), 1);
    }

    #[test]
    fn only_some_folders() {
        let kit = Kit::empty();
        let one = repo(&kit, "home/code/one");
        let two = repo(&kit, "home/code/two");
        fs::create_dir_all(kit.dir.join("home/code/one/src")).unwrap();
        let places = places(&kit);
        let only = |path: &str| found(&places, Scope::Only(vec![kit.dir.join(path)]), &[]);
        assert_eq!(only("home/code/one/src"), std::slice::from_ref(&one));
        assert_eq!(only("home/code"), [one.clone(), two.clone()]);
        assert_eq!(found(&places, Scope::Only(vec!["code/two".into()]), &[]), std::slice::from_ref(&two));
        assert!(only("nowhere").is_empty());
        // The home folder is a repo itself.
        let home = repo(&kit, "home");
        assert_eq!(only("home/code"), [one.clone(), two.clone(), home.clone()]);
        assert_eq!(only("home/code/two"), std::slice::from_ref(&two));
        assert_eq!(found(&places, Scope::Everywhere, &[]), [home, one, two]);
    }

    #[test]
    fn worktrees_and_submodules_lead_to_their_repo() {
        let kit = Kit::new();
        let id = kit.shop.join(".git");
        let linked = kit.worktree("linked");
        assert_eq!(repo_at(&linked), Some(id.clone()));
        kit.git(&kit.dir, &["clone", "-q", "--bare", "shop", "library.git"]);
        kit.git(&kit.shop, &["submodule", "add", "-q", "../library.git", "library"]);
        assert_eq!(repo_at(&kit.shop.join("library")), Some(id.join("modules/library")));
        assert_eq!(repo_at(&kit.shop.join("not/there/yet")), Some(id));
    }

    #[test]
    fn bounded_c_str_bytes_stops_at_nul_or_len() {
        let nul: [libc::c_char; 6] = [b'a' as _, b'p' as _, b'f' as _, b's' as _, 0, b'x' as _];
        assert_eq!(c_str_bytes(&nul), b"apfs");
        let full: [libc::c_char; 4] = [b'a' as _, b'p' as _, b'f' as _, b's' as _];
        assert_eq!(c_str_bytes(&full), b"apfs");
    }
}
