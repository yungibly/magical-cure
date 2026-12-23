//! Files that git calls unchanged although they are not.
//!
//! A repo can have a filter that takes something out of a file before git
//! compares it: nbstripout does that to the output of notebooks. A checkout
//! does not bring it back, so it is lost with the worktree. With git-crypt it
//! is: there, a checkout gives the very same bytes.

use super::command::{complaint, Answer, Git, Trouble};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// These compare a hash of the whole file, so nothing hides from them. And
/// asking them for a file can mean fetching it.
const COMPLETE: &[&[u8]] = &[b"lfs", b"annex"];
/// Files read at once.
const SOME: usize = 100;

struct File<'a> {
    path: &'a [u8],
    sha: &'a [u8],
    on_disk: Vec<u8>,
}

/// The filters in git's settings that something can hide behind. Nearly
/// everywhere, there are none.
pub fn names(git: &Git) -> Answer<HashSet<Vec<u8>>> {
    let settings = match git.run(["config", "-z", "--name-only", "--get-regexp", r"^filter\..*\.(clean|process)$"], b"")? {
        // 1 if there are none.
        (0 | 1, settings, _) => settings,
        (_, _, err) => return Err(complaint(&err)),
    };
    let name = |s: &[u8]| Some(s.strip_prefix(b"filter.")?.rsplitn(2, |b| *b == b'.').nth(1)?.to_vec());
    let names = settings.split(|b| *b == 0).filter_map(name);
    Ok(names.filter(|name| !COMPLETE.contains(&name.as_slice())).collect())
}

/// Files in `root` that a checkout would give other contents, line endings
/// aside. `index` is what `ls-files -s -v -z` says.
pub fn altered(root: &Path, git: &Git, index: &[u8], filters: &HashSet<Vec<u8>>) -> Answer<Vec<PathBuf>> {
    if filters.is_empty() {
        return Ok(vec![]);
    }
    // `H 100644 HASH 0<tab>PATH`, and no links or submodules.
    let entries = index.split(|b| *b == 0).filter(|e| e.get(2..).is_some_and(|e| e.starts_with(b"100")));
    let files: Vec<(&[u8], &[u8])> = entries
        .filter_map(|e| {
            let tab = e.iter().position(|b| *b == b'\t')?;
            Some((&e[tab + 1..], e[9..tab].split(|b| *b == b' ').next()?))
        })
        .collect();
    let paths: Vec<&[u8]> = files.iter().map(|(path, _)| *path).collect();
    // PATH, `filter`, NAME, and so on, in the same order.
    let answer = git.ask(["check-attr", "-z", "--stdin", "filter"], &paths.join(&0))?;
    let names = answer.split(|b| *b == 0).skip(2).step_by(3);
    let filtered: Vec<_> = files.iter().zip(names).filter(|(_, name)| filters.contains(*name)).map(|(file, _)| file).collect();

    let mut found = vec![];
    for some in filtered.chunks(SOME) {
        let mut files = vec![];
        for &&(path, sha) in some {
            match fs::read(root.join(OsStr::from_bytes(path))) {
                Ok(on_disk) => files.push(File { path, sha, on_disk }),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(Trouble(format!("{} cannot be read: {e}", String::from_utf8_lossy(path)))),
            }
        }
        // Most are just what git has. Only for the others the filter is started.
        for with_filter in [false, true] {
            // If git cannot tell, they count as different.
            if let Ok(same) = compare(git, &files, with_filter) {
                let mut same = same.into_iter();
                files.retain(|_| same.next() != Some(true));
            }
        }
        found.extend(files.iter().map(|f| PathBuf::from(OsStr::from_bytes(f.path))));
    }
    Ok(found)
}

/// Which of these files are the same on disk and in git, line endings aside?
fn compare(git: &Git, files: &[File], with_filter: bool) -> Answer<Vec<bool>> {
    if files.is_empty() {
        return Ok(vec![]);
    }
    // Git says how large a file is before the filter, not after it. So a line
    // that is in none of them has to tell where the next one begins.
    let mark = format!("cure-{}-{}", std::process::id(), UNIX_EPOCH.elapsed().unwrap_or_default().as_nanos());
    let mut args = vec!["cat-file".to_owned(), format!("--batch={mark}")];
    args.extend(with_filter.then(|| "--filters".to_owned()));
    let ask = |f: &File| if with_filter { [f.sha, b" ", f.path, b"\n"].concat() } else { [f.sha, b"\n"].concat() };
    let out = git.ask(args, &files.iter().flat_map(ask).collect::<Vec<u8>>())?;

    let mut in_git: Vec<Vec<&[u8]>> = vec![];
    for line in lines(out.strip_suffix(b"\n").unwrap_or(&out)) {
        match in_git.last_mut() {
            _ if line == mark.as_bytes() => in_git.push(vec![]),
            Some(file) => file.push(line),
            None => {}
        }
    }
    if in_git.len() != files.len() {
        return Err(Trouble("git left out some files".into()));
    }
    Ok(files.iter().zip(in_git).map(|(f, in_git)| lines(&f.on_disk).eq(in_git)).collect())
}

fn lines(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    text.split(|b| *b == b'\n').map(|line| line.strip_suffix(b"\r").unwrap_or(line))
}
