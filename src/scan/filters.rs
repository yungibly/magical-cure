//! Files that git calls unchanged although they are not.
//!
//! A repo can have a filter that takes something out of a file before git
//! compares it: nbstripout does that to the output of notebooks. A checkout
//! does not bring it back, so it is lost with the worktree. With git-crypt it
//! is: there, a checkout gives the very same bytes.

use super::command::{Answer, Git, Trouble};
use super::git::Indexed;
use std::collections::HashSet;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// These compare a hash of the whole file, so nothing hides from them. And
/// asking them for a file can mean fetching it.
const COMPLETE: &[&[u8]] = &[b"lfs", b"annex"];
/// Files read at once.
const SOME: usize = 100;

/// The filters in git's settings that something can hide behind. Nearly
/// everywhere, there are none.
pub fn names(git: &Git) -> Answer<HashSet<Vec<u8>>> {
    // 1 if there are none.
    let settings = git.run(["config", "-z", "--name-only", "--get-regexp", r"^filter\..*\.(clean|process)$"], b"", &[0, 1])?;
    let name = |s: &[u8]| Some(s.strip_prefix(b"filter.")?.rsplitn(2, |b| *b == b'.').nth(1)?.to_vec());
    let names = settings.split(|b| *b == 0).filter_map(name);
    Ok(names.filter(|name| !COMPLETE.contains(&name.as_slice())).collect())
}

/// Files in `root` that a checkout would give other contents, line endings aside.
pub fn altered(root: &Path, git: &Git, index: &[Indexed], filters: &HashSet<Vec<u8>>) -> Answer<Vec<PathBuf>> {
    if filters.is_empty() {
        return Ok(vec![]);
    }
    // No links and no submodules.
    let files: Vec<&Indexed> = index.iter().filter(|f| f.mode.starts_with(b"100")).collect();
    let paths: Vec<&[u8]> = files.iter().map(|f| f.path.as_os_str().as_bytes()).collect();
    // PATH, `filter`, NAME, and so on, in the same order.
    let answer = git.ask(["check-attr", "-z", "--stdin", "filter"], &paths.join(&0))?;
    let names = answer.split(|b| *b == 0).skip(2).step_by(3);
    let filtered: Vec<_> = files.iter().zip(names).filter(|(_, name)| filters.contains(*name)).map(|(file, _)| *file).collect();

    let mut found = vec![];
    for some in filtered.chunks(SOME) {
        let mut files = vec![];
        for file in some {
            match fs::read(root.join(file.path)) {
                Ok(on_disk) => files.push((*file, on_disk)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(Trouble(format!("{} cannot be read: {e}", file.path.display()))),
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
        found.extend(files.iter().map(|(file, _)| file.path.to_path_buf()));
    }
    Ok(found)
}

/// Which of these files, with what they hold on disk, are the same in git, line endings aside?
fn compare(git: &Git, files: &[(&Indexed, Vec<u8>)], with_filter: bool) -> Answer<Vec<bool>> {
    if files.is_empty() {
        return Ok(vec![]);
    }
    // Git says how large a file is before the filter, not after it. So a line
    // that is in none of them has to tell where the next one begins.
    let mark = format!("cure-{}-{}", std::process::id(), UNIX_EPOCH.elapsed().unwrap_or_default().as_nanos());
    let mut args = vec!["cat-file".to_owned(), format!("--batch={mark}")];
    args.extend(with_filter.then(|| "--filters".to_owned()));
    // With a name git knows which filter. Without `--filters` it has no use for one.
    let name = |file: &Indexed| if with_filter { [b" ", file.path.as_os_str().as_bytes()].concat() } else { vec![] };
    let asked: Vec<u8> = files.iter().flat_map(|(file, _)| [file.sha, &name(file), b"\n"].concat()).collect();
    let out = git.ask(args, &asked)?;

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
    Ok(files.iter().zip(in_git).map(|((_, on_disk), in_git)| lines(on_disk).eq(in_git)).collect())
}

fn lines(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    text.split(|b| *b == b'\n').map(|line| line.strip_suffix(b"\r").unwrap_or(line))
}
