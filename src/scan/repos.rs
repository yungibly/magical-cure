//! Finding repositories.

use super::canonical;
use super::git::read_link_file;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Where to look.
#[derive(Clone, Debug)]
pub enum Scope {
    /// The whole machine: the repo we are in, those that running programs are in,
    /// those seen before, those that agents have worked in, and a shallow walk of
    /// the home folder.
    Everywhere,
    /// Only these folders, and the repos below them.
    Only(Vec<PathBuf>),
}

/// How far below the home folder a repo is looked for.
const DEPTH: usize = 4;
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
}

impl Places {
    fn of_this_machine() -> Self {
        let folder = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
        let home = folder("HOME").unwrap_or_default();
        let state = folder("XDG_STATE_HOME").unwrap_or_else(|| home.join(".local/state"));
        Places { home, state: state.join("cure"), here: std::env::current_dir().unwrap_or_default() }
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
                repo_at(&self.here).into_iter().for_each(&mut report);
                hints.iter().filter_map(|h| repo_at(h)).for_each(&mut report);
                self.remembered().into_iter().for_each(&mut report);
                self.known_to_agents().iter().filter_map(|p| repo_at(p)).for_each(&mut report);
                if self.home.is_absolute() {
                    walk(&self.home, DEPTH, &mut report);
                    for folder in AGENT_FOLDERS {
                        walk(&self.home.join(folder), DEPTH, &mut report);
                    }
                }
            }
        }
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
        let same: HashSet<&PathBuf> = before.iter().collect();
        if all.len() == before.len() && all.iter().all(|id| same.contains(*id)) {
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
/// `top` itself: some people keep their whole home folder in one.
fn walk(top: &Path, depth: usize, report: &mut dyn FnMut(PathBuf)) {
    let Ok(device) = top.metadata().map(|m| m.dev()) else {
        return;
    };
    // Level by level: what is close to home is likelier to matter.
    let mut level = vec![top.to_path_buf()];
    for left in (0..=depth).rev() {
        let mut next = vec![];
        for folder in level {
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
                let skip = name.as_bytes().starts_with(b".") || SKIPPED.iter().any(|s| name == *s);
                if skip || !entry.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                // Another drive, or somebody else's machine.
                if entry.metadata().is_ok_and(|m| m.dev() == device) {
                    next.push(entry.path());
                }
            }
        }
        next.sort();
        level = next;
    }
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
        Places { home: kit.dir.join("home"), state: kit.dir.join("state/cure"), here: kit.dir.join("home") }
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
        let deep = repo(&kit, "home/a/b/c/deep");
        repo(&kit, "home/a/b/c/d/too-deep");
        repo(&kit, "home/.hidden/x");
        repo(&kit, "home/a/node_modules/x");
        repo(&kit, "home/near/inside");
        kit.git(&kit.dir.join("home"), &["init", "-q", "--bare", "bare.git"]);
        let bare = kit.dir.join("home/bare.git");
        let running = repo(&kit, "elsewhere/running");
        let agent = repo(&kit, "elsewhere/agent");
        write(&kit.dir, "home/.claude.json", &format!("{{\"projects\":{{\"{}/elsewhere/agent\":{{}}}}}}", kit.dir.display()));
        fs::create_dir_all(kit.dir.join("elsewhere/running/src")).unwrap();
        std::os::unix::fs::symlink(kit.dir.join("elsewhere"), kit.dir.join("home/link")).unwrap();

        let places = places(&kit);
        let hints = [kit.dir.join("elsewhere/running/src"), kit.dir.join("elsewhere/running")];
        assert_eq!(found(&places, Scope::Everywhere, &hints), [&running, &agent, &bare, &near, &deep].map(Clone::clone));

        // Remembered without the hint, forgotten once it is gone.
        places.remember(&[running.clone(), near.clone()]).unwrap();
        places.remember(std::slice::from_ref(&deep)).unwrap();
        assert!(found(&places, Scope::Everywhere, &[]).contains(&running));
        fs::remove_dir_all(kit.dir.join("elsewhere/running")).unwrap();
        assert!(!found(&places, Scope::Everywhere, &[]).contains(&running));
        assert_eq!(places.remembered(), [deep, near]);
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
}
