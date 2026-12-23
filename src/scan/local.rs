//! Files that git ignores, but that somebody made: `.env`, a local database, notes.
//!
//! They are in no commit, so removing the worktree would lose them. Most of what
//! git ignores can be made again, though, and must not get in the way. The rule:
//! what is known to be generated is left out by name, and everything else
//! counts. A file we do not know is a reason to ask, not a reason to be quiet.

use super::nested::is_download;
use std::collections::HashSet;
use std::fs::{self, Metadata};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Folders that tools fill, wherever they are.
const GENERATED_FOLDERS: &[&str] = &[
    // Build output
    "target", "build", "dist", "out", "_build", "_site", "DerivedData", "CMakeFiles", "zig-out", "zig-cache", ".zig-cache",
    "dist-newstyle", ".stack-work", ".build", ".output", "storybook-static", ".docusaurus",
    // Installed packages
    "node_modules", "bower_components", ".venv", "venv", "vendor", "Pods", ".pnpm-store", ".yarn", ".bundle", ".eggs",
    ".gradle", ".m2", ".dart_tool", ".terraform", "site-packages", ".direnv", ".nox", ".tox",
    // Frameworks at work
    ".next", ".nuxt", ".svelte-kit", ".astro", ".angular", ".expo", ".turbo", ".parcel-cache", ".vite", ".cache", ".nx",
    ".rollup.cache", ".swc", ".sass-cache", ".jekyll-cache",
    // Tests and checks
    "coverage", "htmlcov", ".nyc_output", "test-results", "playwright-report", ".pytest_cache", ".mypy_cache",
    ".ruff_cache", ".hypothesis", "__pycache__", ".ipynb_checkpoints",
    // Editors
    ".idea", ".metals", ".bloop", ".elixir_ls", ".ccls-cache", ".clangd",
];

const GENERATED_FILES: &[&str] = &[
    ".DS_Store", "Thumbs.db", "desktop.ini", ".directory", ".eslintcache", ".stylelintcache", ".prettiercache", ".coverage",
    "next-env.d.ts", ".pnp.cjs", ".pnp.js", ".pnp.loader.mjs", ".phpunit.result.cache", ".php-cs-fixer.cache", "compile_commands.json",
    // Written by package managers, also where a repo chooses to ignore them.
    "package-lock.json", "yarn.lock", "pnpm-lock.yaml", "bun.lock", "bun.lockb", "Cargo.lock", "poetry.lock", "uv.lock",
    "Pipfile.lock", "Gemfile.lock", "composer.lock", "go.work.sum",
];

const GENERATED_ENDINGS: &[&str] = &[
    "log", "tsbuildinfo", "pid", "seed", "swp", "swo", "tmp", "temp", "cache", "pyc", "pyo", "pyd", "class", "o", "obj", "lo", "a",
    "lib", "so", "dylib", "dll", "exe", "pdb", "ilk", "rlib", "rmeta", "gcda", "gcno", "gcov", "lcov", "profraw", "profdata", "prof",
    "hi", "beam", "elc", "wasm", "map", "stackdump",
];

/// Whatever makes a virtual environment for Python, it puts nothing else in it.
const IN_A_VENV: &[&str] = &[
    "pyvenv.cfg", "bin", "include", "lib", "lib64", "share", "etc", "man", "Scripts", "Include", "Lib", ".gitignore",
    "CACHEDIR.TAG", ".lock", ".project",
];

/// Look at no more than this many files of one ignored folder. If it has more, the
/// folder is named as a whole.
const MANY: usize = 2000;
/// Files up to this size are compared byte by byte.
const COMPARED: u64 = 16 << 20;

/// The hand-made ones among `ignored` (relative to `root`; a folder stands for
/// all that is in it), except those that `main` has in the same form. `tracked` are
/// the folders with files that git keeps track of. An entry of the result is a
/// folder if it is a repo of its own or has too many files.
pub fn hand_made(
    root: &Path,
    ignored: &[PathBuf],
    main: Option<&Path>,
    worktrees: &[PathBuf],
    tracked: &HashSet<&Path>,
) -> Vec<PathBuf> {
    let look = Look { root, main, worktrees };
    let mut found = vec![];
    for path in ignored {
        // `build/*` in .gitignore gives us the files, not the folder. But if the
        // project keeps files of its own in `build`, then no tool fills it.
        let is_generated =
            |folder: &Path| folder.file_name().is_some_and(|name| is_one_of(name, GENERATED_FOLDERS)) && !tracked.contains(folder);
        if path.ancestors().skip(1).any(is_generated) {
            continue;
        }
        let Ok(meta) = root.join(path).symlink_metadata() else {
            continue;
        };
        if !meta.is_dir() {
            if look.is_hand_made(path, &meta) {
                found.push(path.clone());
            }
            continue;
        }
        let (before, mut seen) = (found.len(), 0);
        if !look.search(path, &mut found, &mut seen) {
            found.truncate(before);
            found.push(path.clone());
        }
    }
    found.sort();
    found
}

/// True if `main` has the same file with the same content.
pub fn is_same_in(main: Option<&Path>, root: &Path, path: &Path) -> bool {
    let Some(theirs) = main.map(|m| m.join(path)) else {
        return false;
    };
    let ours = root.join(path);
    match (ours.symlink_metadata(), theirs.symlink_metadata()) {
        (Ok(a), Ok(b)) if a.is_file() && b.is_file() && a.len() == b.len() => {
            (a.dev(), a.ino()) == (b.dev(), b.ino())
                || match a.len() <= COMPARED {
                    true => same_content(&ours, &theirs),
                    // A copy that kept its date. Otherwise assume the worst.
                    false => (a.mtime(), a.mtime_nsec()) == (b.mtime(), b.mtime_nsec()),
                }
        }
        _ => false,
    }
}

struct Look<'a> {
    root: &'a Path,
    main: Option<&'a Path>,
    worktrees: &'a [PathBuf],
}

impl Look<'_> {
    /// Look through an ignored folder. False if there is too much in it.
    fn search(&self, folder: &Path, found: &mut Vec<PathBuf>, seen: &mut usize) -> bool {
        let full = self.root.join(folder);
        if self.worktrees.contains(&full) || is_generated_folder(&full) {
            return true;
        }
        if full.join(".git").symlink_metadata().is_ok() {
            // Somebody's clone. Its commits may be nowhere else.
            found.extend((!is_download(&full, self.root)).then(|| folder.to_path_buf()));
            return true;
        }
        let Ok(entries) = fs::read_dir(&full) else {
            // Not ours to read, so not ours to judge.
            found.push(folder.to_path_buf());
            return true;
        };
        for entry in entries.flatten() {
            *seen += 1;
            if *seen > MANY {
                return false;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let path = folder.join(entry.file_name());
            if meta.is_dir() {
                if !self.search(&path, found, seen) {
                    return false;
                }
            } else if self.is_hand_made(&path, &meta) {
                found.push(path);
            }
        }
        true
    }

    fn is_hand_made(&self, path: &Path, meta: &Metadata) -> bool {
        // Links, sockets and empty files hold nothing that could be lost.
        meta.is_file()
            && meta.len() > 0
            && !is_generated_file(path)
            && !is_same_in(self.main, self.root, path)
            && !is_compiled(&self.root.join(path))
    }
}

fn is_generated_folder(full: &Path) -> bool {
    full.file_name().is_some_and(|name| is_one_of(name, GENERATED_FOLDERS) || name.to_string_lossy().ends_with(".egg-info"))
        || is_marked(full)
        || is_dotnet_output(full)
        || full.ends_with("deps") && full.with_file_name("mix.exs").exists()
}

/// Does a file in this folder say that a tool has filled it? Not if somebody
/// builds right next to their work: `cmake .`, `python -m venv .`.
pub fn is_marked(full: &Path) -> bool {
    let has = |name: &str| full.join(name).exists();
    if has("pyvenv.cfg") {
        return fs::read_dir(full).is_ok_and(|mut all| all.all(|e| e.is_ok_and(|e| is_one_of(&e.file_name(), IN_A_VENV))));
    }
    has("CACHEDIR.TAG") || has("CMakeCache.txt") && !has("CMakeLists.txt")
}

/// `bin` and `obj` could be anything, except next to a .NET project.
fn is_dotnet_output(full: &Path) -> bool {
    full.file_name().is_some_and(|n| n == "bin" || n == "obj")
        && full.parent().and_then(|p| fs::read_dir(p).ok()).is_some_and(|entries| {
            entries.flatten().any(|e| Path::new(&e.file_name()).extension().is_some_and(|x| is_one_of(x, &["csproj", "fsproj", "vbproj"])))
        })
}

fn is_generated_file(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default();
    is_one_of(name, GENERATED_FILES)
        || path.extension().is_some_and(|x| is_one_of(x, GENERATED_ENDINGS))
        // npm-debug.log.1234, app.log.2
        || name.to_string_lossy().contains(".log.")
}

/// An executable that a compiler made, whatever its name.
fn is_compiled(full: &Path) -> bool {
    let mut start = [0u8; 4];
    let read = fs::File::open(full).and_then(|mut f| f.read_exact(&mut start));
    read.is_ok() && matches!(start, [0x7f, b'E', b'L', b'F'] | [0xcf | 0xce, 0xfa, 0xed, 0xfe] | [0xca, 0xfe, 0xba, 0xbe])
}

fn is_one_of(name: &std::ffi::OsStr, list: &[&str]) -> bool {
    list.iter().any(|l| name == *l)
}

fn same_content(a: &Path, b: &Path) -> bool {
    match (fs::read(a), fs::read(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}
