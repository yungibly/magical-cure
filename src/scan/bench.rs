//! Questions about commits that git can only answer by writing something down.
//! It does so on our own bench, and the real repo stays as it is.

use super::command::{version, Answer, Git, Scratch, Trouble};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::Instant;

/// How many states of the base branch we are willing to look at.
const STATES: usize = 500;
/// A binary file counts as much as this many lines.
const BINARY: usize = 50;

/// A git dir of our own that borrows the objects of the real one.
///
/// What merging would produce is written here instead of into the repo. And no
/// setting, attribute or merge driver of the repo can bend the answer: with
/// `merge=ours` in .gitattributes any change would look as if it was there already.
pub struct Bench {
    git: Git,
    /// Git can tell what a merge would produce (2.38 and later).
    pub merges: bool,
    /// And do so for a single commit without those before it (2.40 and later).
    pub picks: bool,
}

/// One state of the base branch.
#[derive(Clone, Debug)]
pub struct State {
    pub commit: String,
    pub tree: String,
}

/// What merging two commits would produce.
pub struct Merged {
    pub tree: String,
    /// Files in which both sides changed the same place.
    pub at_odds: Vec<Vec<u8>>,
}

impl Bench {
    /// `sample` is any commit of the repo; its length tells the kind of hash.
    pub fn new(common: &Path, scratch: &Scratch, sample: &str, until: Instant) -> Answer<Self> {
        let dir = scratch.path.join("bench");
        let make = || -> std::io::Result<()> {
            std::fs::create_dir_all(dir.join("objects/info"))?;
            std::fs::create_dir_all(dir.join("refs"))?;
            std::fs::write(dir.join("HEAD"), "ref: refs/heads/none\n")?;
            let settings = match sample.len() {
                64 => "[core]\n\trepositoryformatversion = 1\n\tbare = true\n\tquotePath = false\n[extensions]\n\tobjectFormat = sha256\n",
                _ => "[core]\n\trepositoryformatversion = 0\n\tbare = true\n\tquotePath = false\n",
            };
            std::fs::write(dir.join("config"), settings)?;
            let objects = common.join("objects");
            std::fs::write(dir.join("objects/info/alternates"), quoted(objects.as_os_str().as_bytes()))?;
            // Where the history of a shallow clone ends.
            match std::fs::copy(common.join("shallow"), dir.join("shallow")) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        };
        make().map_err(|e| Trouble(format!("no room to work in {}: {e}", scratch.path.display())))?;
        let git = Git::git_dir(&dir, until)
            .env("HOME", &dir)
            .env("XDG_CONFIG_HOME", &dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_LITERAL_PATHSPECS", "1");
        Ok(Bench { git, merges: version() >= (2, 38), picks: version() >= (2, 40) })
    }

    pub fn is_late(&self) -> bool {
        self.git.is_late()
    }

    /// How many commits the bases have that `head` has not.
    pub fn behind(&self, bases: &[String], head: &str) -> Answer<usize> {
        if bases.iter().all(|b| b == head) {
            return Ok(0);
        }
        let not = format!("^{head}");
        let args = ["rev-list", "--count", &not].into_iter().chain(bases.iter().map(|b| b.as_str()));
        let out = self.git.read(args)?;
        text(&out).trim().parse().map_err(|_| surprise("rev-list"))
    }

    /// Those of `heads` that are on the direct line of a base: states the base
    /// itself has had, as opposed to commits that came in with a merge.
    pub fn on_direct_line(&self, bases: &[String], heads: &HashSet<&str>) -> HashSet<String> {
        let mut found = HashSet::new();
        for base in bases {
            if let Ok(out) = self.git.read(["rev-list", "--first-parent", "--max-count=10000", base]) {
                found.extend(text(&out).lines().filter(|l| heads.contains(l)).map(String::from));
            }
        }
        found
    }

    /// The bases without those that are part of another one.
    pub fn independent(&self, bases: &[String]) -> Answer<Vec<String>> {
        let mut bases = bases.to_vec();
        bases.sort();
        bases.dedup();
        if bases.len() < 2 {
            return Ok(bases);
        }
        let args = ["merge-base", "--independent"].into_iter().chain(bases.iter().map(|b| b.as_str()));
        Ok(text(&self.git.read(args)?).lines().map(String::from).collect())
    }

    /// The commits of `heads` that no base has.
    pub fn history(&self, bases: &[String], heads: &[String]) -> Answer<History> {
        let mut input: String = heads.iter().map(|h| format!("{h}\n")).collect();
        input.extend(bases.iter().map(|b| format!("^{b}\n")));
        let out = self.git.ask(["log", "--date-order", "--format=%H%x00%P%x00%s", "--stdin"], input.as_bytes())?;
        let mut history = History::default();
        for line in out.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            let mut parts = line.splitn(3, |b| *b == 0).map(text);
            let (Some(sha), Some(parents), Some(subject)) = (parts.next(), parts.next(), parts.next()) else {
                return Err(surprise("log"));
            };
            history.places.insert(sha.clone(), history.commits.len());
            let parents = parents.split_whitespace().map(String::from).collect();
            history.commits.push(Own { sha, parents, subject });
        }
        Ok(history)
    }

    /// Where each head left the base. None if they have nothing in common.
    pub fn forks(&self, base: &str, heads: &[&str]) -> Answer<Vec<Option<String>>> {
        let ranges = heads.iter().map(|h| format!("{base}...{h}"));
        let out = self.git.read(["rev-parse".to_string()].into_iter().chain(ranges))?;
        // For each: the two ends, then the common ancestors with a ^ in front.
        let mut forks: Vec<Option<String>> = vec![];
        let mut ends = 0;
        for line in text(&out).lines() {
            match line.strip_prefix('^') {
                Some(fork) => drop(forks.last_mut().map(|f| f.get_or_insert(fork.to_string()))),
                None => {
                    if ends % 2 == 0 {
                        forks.push(None);
                    }
                    ends += 1;
                }
            }
        }
        match forks.len() == heads.len() && ends == 2 * heads.len() {
            true => Ok(forks),
            false => Err(surprise("rev-parse")),
        }
    }

    pub fn trees(&self, commits: &[&str]) -> Answer<Vec<String>> {
        if commits.is_empty() {
            return Ok(vec![]);
        }
        let input: String = commits.iter().map(|c| format!("{c}^{{tree}}\n")).collect();
        let out = self.git.ask(["cat-file", "--batch-check=%(objectname) %(objecttype)"], input.as_bytes())?;
        let trees: Vec<String> =
            text(&out).lines().filter_map(|l| l.strip_suffix(" tree")).map(String::from).collect();
        match trees.len() == commits.len() {
            true => Ok(trees),
            false => Err(Trouble("parts of its history are missing".into())),
        }
    }

    /// Merge each pair. With `parent`, only the one commit after it is merged.
    pub fn merge(&self, pairs: &[(&str, &str, Option<&str>)]) -> Answer<Vec<Merged>> {
        if pairs.is_empty() {
            return Ok(vec![]);
        }
        if !self.picks {
            return pairs.iter().map(|(into, head, _)| self.merge_one(into, head)).collect();
        }
        let line = |(into, head, parent): &(&str, &str, Option<&str>)| match parent {
            Some(parent) => format!("{parent} -- {into} {head}\n"),
            None => format!("{into} {head}\n"),
        };
        let input: String = pairs.iter().map(line).collect();
        let out = self.git.ask(["merge-tree", "--stdin", "--name-only", "--no-messages"], input.as_bytes())?;
        // For each: 1 if clean, the tree, the files at odds, an empty field.
        let mut fields = out.split(|b| *b == 0);
        let mut all = vec![];
        while let (Some(_), Some(tree)) = (fields.next(), fields.next()) {
            let at_odds = fields.by_ref().take_while(|f| !f.is_empty()).map(<[u8]>::to_vec).collect();
            all.push(Merged { tree: text(tree), at_odds });
        }
        match all.len() == pairs.len() {
            true => Ok(all),
            false => Err(surprise("merge-tree")),
        }
    }

    fn merge_one(&self, into: &str, head: &str) -> Answer<Merged> {
        let args = ["merge-tree", "--write-tree", "-z", "--name-only", "--no-messages", into, head];
        let out = match self.git.run(args, b"")? {
            (0 | 1, out, _) => out,
            (_, _, err) => return Err(super::command::complaint(&err)),
        };
        let mut fields = out.split(|b| *b == 0).filter(|f| !f.is_empty());
        let tree = fields.next().map(text).ok_or_else(|| surprise("merge-tree"))?;
        Ok(Merged { tree, at_odds: fields.map(<[u8]>::to_vec).collect() })
    }

    /// What leads from one tree to the other, for each pair.
    pub fn differences(&self, trees: &[(&str, &str)]) -> Answer<Vec<Change>> {
        if trees.is_empty() {
            return Ok(vec![]);
        }
        let input: String = trees.iter().map(|(a, b)| format!("{a} {b}\n")).collect();
        let args = ["diff-tree", "--stdin", "-r", "-z", "--raw", "--numstat", "--no-renames"];
        let changes = changes(&self.git.ask(args, input.as_bytes())?);
        match changes.len() == trees.len() {
            true => Ok(changes),
            false => Err(surprise("diff-tree")),
        }
    }

    /// Files of `older` that have another name in `newer`.
    pub fn moved(&self, older: &str, newer: &str) -> Answer<HashSet<Vec<u8>>> {
        let args = ["diff-tree", "-r", "-z", "-M", "-l300", "--diff-filter=R", "--name-status", older, newer];
        let out = self.git.read(args)?;
        // R100, old name, new name.
        let fields: Vec<&[u8]> = out.split(|b| *b == 0).collect();
        Ok(fields.chunks_exact(3).map(|f| f[1].to_vec()).collect())
    }

    /// The states in which the base changed any of these files, newest first.
    pub fn states(&self, base: &State, fork: &str, files: &[&[u8]]) -> Answer<Vec<State>> {
        let count = format!("--max-count={STATES}");
        let args = ["log", "--first-parent", "--format=%H %T", &count, "--stdin"];
        let out = self.git.ask(args, &range(fork, &base.commit, files))?;
        Ok(text(&out)
            .lines()
            .filter_map(|l| l.split_once(' '))
            .map(|(commit, tree)| State { commit: commit.into(), tree: tree.into() })
            .collect())
    }

    /// Those of `files` that the base has had since it was at one of `forks`.
    pub fn added_since(&self, base: &State, forks: &HashSet<&str>, files: &[&[u8]]) -> Answer<HashSet<Vec<u8>>> {
        if files.is_empty() || forks.contains(base.commit.as_str()) {
            return Ok(HashSet::new());
        }
        let common = self.git.read(["merge-base", "--octopus"].into_iter().chain(forks.iter().copied()))?;
        let args = ["log", "--first-parent", "-m", "--no-renames", "--diff-filter=A", "--name-only", "--format=", "-z", "--stdin"];
        let out = self.git.ask(args, &range(text(&common).trim(), &base.commit, files))?;
        Ok(out.split(|b| *b == 0).map(<[u8]>::to_vec).collect())
    }

    /// What each commit since `fork` that touches any of these files does, newest first.
    pub fn patches(&self, base: &State, fork: &str, files: &[&[u8]]) -> Answer<Vec<Patch>> {
        let count = format!("--max-count={STATES}");
        let args = [
            "log", "--full-history", "--no-merges", "-p", "--full-index", "--no-renames", "--format=tformat:commit",
            &count, "--stdin",
        ];
        Ok(patches(&self.git.ask(args, &range(fork, &base.commit, files))?))
    }

    /// True if what came after `state` undid most of what leads from `from` to
    /// `to`. `fork` is where that branch left the base.
    pub fn was_undone(
        &self,
        base: &State,
        state: &State,
        fork: &str,
        (from, to): (&str, &str),
        files: &[&[u8]],
    ) -> Answer<bool> {
        if base.commit == state.commit {
            return Ok(false);
        }
        let how = ["-p", "-U0", "--full-index", "--no-renames"];
        let mut names = Names::new();
        let ours = lines(&self.git.read(["diff-tree", "-r"].into_iter().chain(how).chain([from, to]))?, &names);
        let Some(ours) = ours.first() else {
            return Ok(false);
        };
        let args = ["log", "--first-parent", "-m", "--format=tformat:commit", "--stdin"].into_iter().chain(how);
        let was_undone = |later: &[Lines]| {
            // It may also have gone bit by bit, so look at all of it together as well.
            later.iter().any(|l| l.undo(ours)) || Lines::together(later).undo(ours)
        };
        let later = lines(&self.git.ask(args.clone(), &range(&state.commit, &base.commit, files))?, &names);
        if was_undone(&later) {
            return Ok(true);
        }
        // A file that is gone may have had another name for a while. What happened
        // to it then counts as well.
        if !self.is_any_gone(to, &base.commit, files)? {
            return Ok(false);
        }
        for (old, new) in self.renames(fork, &base.commit)? {
            let first = names.get(&old).unwrap_or(&old).clone();
            if files.contains(&first.as_slice()) && !files.contains(&new.as_slice()) {
                names.insert(new, first);
            }
        }
        if names.is_empty() {
            return Ok(false);
        }
        let files: Vec<&[u8]> = files.iter().copied().chain(names.keys().map(|n| n.as_slice())).collect();
        let mut later = lines(&self.git.ask(args, &range(&state.commit, &base.commit, &files))?, &names);
        // The renaming itself takes everything out and puts it in again.
        later = later.iter().map(|l| Lines::together(std::slice::from_ref(l))).collect();
        Ok(was_undone(&later))
    }

    /// True if one of `files` is in `before` and not in `now`.
    fn is_any_gone(&self, before: &str, now: &str, files: &[&[u8]]) -> Answer<bool> {
        if files.iter().any(|f| f.contains(&b'\n')) {
            return Ok(true);
        }
        let ask = |commit: &str, file: &[u8]| [commit.as_bytes(), b":", file, b"\n"].concat();
        let input: Vec<u8> = files.iter().flat_map(|f| [ask(before, f), ask(now, f)].concat()).collect();
        let out = self.git.ask(["cat-file", "--batch-check=there"], &input)?;
        let there: Vec<bool> = out.split(|b| *b == b'\n').filter(|l| !l.is_empty()).map(|l| l == b"there").collect();
        match there.len() == 2 * files.len() {
            true => Ok(there.chunks_exact(2).any(|t| t[0] && !t[1])),
            false => Err(surprise("cat-file")),
        }
    }

    /// Old and new name of each file the base has renamed since `fork`, oldest first.
    fn renames(&self, fork: &str, base: &str) -> Answer<Vec<(Vec<u8>, Vec<u8>)>> {
        let range = format!("{fork}..{base}");
        let args = ["log", "--first-parent", "-m", "--reverse", "-M", "--diff-filter=R", "--name-status", "--format=", "-z", &range];
        let out = self.git.read(args)?;
        let fields: Vec<&[u8]> = out.split(|b| *b == 0).filter(|f| !f.is_empty()).collect();
        Ok(fields.chunks_exact(3).map(|f| (f[1].to_vec(), f[2].to_vec())).collect())
    }

    pub fn patch(&self, from: &str, to: &str) -> Answer<Option<Patch>> {
        let out = self.git.read(["diff-tree", "-p", "--full-index", "--no-renames", from, to])?;
        Ok(patches(&out).into_iter().next())
    }
}

/// The lines a commit takes out and puts in, each with how often.
#[derive(Default)]
pub struct Lines {
    removed: HashMap<u64, usize>,
    added: HashMap<u64, usize>,
}

/// Later names of files, each with the name it had at first.
type Names = HashMap<Vec<u8>, Vec<u8>>;

impl Lines {
    /// What several commits do as a whole. Lines that come and go do not count.
    fn together(all: &[Lines]) -> Lines {
        let mut sum: HashMap<u64, isize> = HashMap::new();
        for lines in all {
            lines.added.iter().for_each(|(line, n)| *sum.entry(*line).or_default() += *n as isize);
            lines.removed.iter().for_each(|(line, n)| *sum.entry(*line).or_default() -= *n as isize);
        }
        let only = |sign: isize| sum.iter().filter(|(_, n)| **n * sign > 0).map(|(line, n)| (*line, n.unsigned_abs())).collect();
        Lines { removed: only(-1), added: only(1) }
    }

    /// True if most of `ours` is undone here: what it took out is back, and what
    /// it put in is gone. If it only put something in, all of it must be gone, little
    /// else, and nothing in its place, or this is just somebody working on it.
    pub fn undo(&self, ours: &Lines) -> bool {
        let count = |lines: &HashMap<u64, usize>| lines.values().sum::<usize>();
        let both = |a: &HashMap<u64, usize>, b: &HashMap<u64, usize>| {
            a.iter().map(|(line, n)| *n.min(b.get(line).unwrap_or(&0))).sum::<usize>()
        };
        let (removed, added) = (count(&ours.removed), count(&ours.added));
        let (back, gone) = (both(&self.added, &ours.removed), both(&self.removed, &ours.added));
        match removed {
            0 => added > 0 && gone == added && self.added.is_empty() && count(&self.removed) <= 2 * added,
            _ => back * 2 >= removed && gone * 2 >= added,
        }
    }
}

/// Reads `log -p -U0 --format=tformat:commit --full-index` or a bare diff.
fn lines(out: &[u8], first_names: &Names) -> Vec<Lines> {
    let mut found: Vec<Lines> = vec![];
    let (mut is_new, mut in_hunk) = (true, false);
    let (mut names, mut index): (&[u8], &[u8]) = (b"", b"");
    let key = |names: &[u8], line: &[u8]| {
        let mut hasher = DefaultHasher::new();
        (names, line).hash(&mut hasher);
        hasher.finish()
    };
    for line in out.split(|b| *b == b'\n') {
        if line == b"commit" {
            is_new = true;
        } else if let Some(of) = line.strip_prefix(b"diff --git ") {
            if is_new {
                found.push(Lines::default());
            }
            // `a/NAME b/NAME`
            let name = of.get(2..of.len().saturating_sub(1) / 2).unwrap_or(of);
            (is_new, in_hunk, names) = (false, false, first_names.get(name).map_or(name, |n| n.as_slice()));
        } else if let Some(now) = found.last_mut() {
            match line.first() {
                Some(b'@') => in_hunk = true,
                Some(b'-') if in_hunk => *now.removed.entry(key(names, &line[1..])).or_default() += 1,
                Some(b'+') if in_hunk => *now.added.entry(key(names, &line[1..])).or_default() += 1,
                Some(b'i') if !in_hunk => index = line.strip_prefix(b"index ").unwrap_or(index),
                // No text to compare, but the hashes of the whole content.
                Some(b'B') if !in_hunk => {
                    let both = index.split(|b| *b == b' ').next().unwrap_or_default();
                    if let Some(middle) = both.windows(2).position(|w| w == b"..") {
                        *now.removed.entry(key(names, &both[..middle])).or_default() += 1;
                        *now.added.entry(key(names, &both[middle + 2..])).or_default() += 1;
                    }
                }
                _ => {}
            }
        }
    }
    found
}

/// The commits that no base has, newest first.
#[derive(Default)]
pub struct History {
    pub commits: Vec<Own>,
    pub places: HashMap<String, usize>,
}

pub struct Own {
    pub sha: String,
    pub parents: Vec<String>,
    pub subject: String,
}

impl History {
    /// Everything reachable from `head`, itself included, newest first.
    pub fn of(&self, head: &str) -> Vec<usize> {
        let mut found = HashSet::new();
        let mut open: Vec<usize> = self.places.get(head).copied().into_iter().collect();
        while let Some(i) = open.pop() {
            if found.insert(i) {
                open.extend(self.commits[i].parents.iter().filter_map(|p| self.places.get(p)));
            }
        }
        let mut found: Vec<usize> = found.into_iter().collect();
        found.sort_unstable();
        found
    }
}

#[derive(Default, Debug, PartialEq)]
pub struct Change {
    pub files: Vec<Changed>,
}

#[derive(Debug, PartialEq)]
pub struct Changed {
    pub path: Vec<u8>,
    /// Added and removed.
    pub lines: usize,
    pub new: bool,
}

impl Change {
    pub fn lines(&self) -> usize {
        self.files.iter().map(|f| f.lines).sum()
    }

    pub fn has(&self, path: &[u8]) -> bool {
        self.files.iter().any(|f| f.path == path)
    }

    pub fn paths(&self) -> impl Iterator<Item = &[u8]> {
        self.files.iter().map(|f| f.path.as_slice())
    }
}

/// Reads `diff-tree --stdin -z --raw --numstat`: for each pair a line with the
/// two trees, then `:modes hashes status`, path, ..., then `added deleted path`, ...
fn changes(out: &[u8]) -> Vec<Change> {
    let mut found: Vec<Change> = vec![];
    let mut new: HashSet<&[u8]> = HashSet::new();
    let mut rest = out;
    while !rest.is_empty() {
        let end = rest.iter().position(|b| matches!(b, b'\n' | b'\t' | b'\0')).unwrap_or(rest.len() - 1);
        if rest[end] == b'\n' && rest[0].is_ascii_hexdigit() {
            found.push(Change::default());
            new.clear();
            rest = &rest[end + 1..];
            continue;
        }
        let field = next_field(&mut rest);
        if field.starts_with(b":") {
            let path = next_field(&mut rest);
            if field.ends_with(b" A") {
                new.insert(path);
            }
            continue;
        }
        let mut parts = field.splitn(3, |b| *b == b'\t');
        let (added, removed) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        let path = parts.next().unwrap_or_default();
        let lines = match added {
            b"-" => BINARY,
            _ => [added, removed].iter().filter_map(|n| text(n).parse::<usize>().ok()).sum::<usize>().max(1),
        };
        if let Some(change) = found.last_mut() {
            change.files.push(Changed { path: path.to_vec(), lines, new: new.contains(path) });
        }
    }
    found
}

fn next_field<'a>(rest: &mut &'a [u8]) -> &'a [u8] {
    let end = rest.iter().position(|b| *b == 0).unwrap_or(rest.len());
    let field = &rest[..end];
    *rest = rest.get(end + 1..).unwrap_or_default();
    field
}

/// What a commit does, reduced to two numbers: what the changed places looked
/// like before and after. The same change elsewhere in the file has the same
/// numbers, and taking it back has them swapped.
#[derive(Debug, PartialEq)]
pub struct Patch {
    before: u64,
    after: u64,
}

impl Patch {
    /// True if one of `theirs` (newest first) does the same and no later one undid it.
    pub fn was_done_in(&self, theirs: &[Patch]) -> bool {
        let undone = Patch { before: self.after, after: self.before };
        theirs.iter().find(|t| *t == self || **t == undone) == Some(self)
    }
}

/// Reads `log -p --format=tformat:commit --full-index` or a bare diff.
fn patches(out: &[u8]) -> Vec<Patch> {
    let mut found: Vec<(DefaultHasher, DefaultHasher)> = vec![];
    let mut is_new = true;
    let mut in_hunk = false;
    let mut last = b' ';
    let mut index: Vec<u8> = vec![];
    for line in out.split(|b| *b == b'\n') {
        if line == b"commit" {
            is_new = true;
            continue;
        }
        if let Some(names) = line.strip_prefix(b"diff --git ") {
            if is_new {
                found.push((DefaultHasher::new(), DefaultHasher::new()));
                is_new = false;
            }
            if let Some((before, after)) = found.last_mut() {
                names.hash(before);
                names.hash(after);
            }
            in_hunk = false;
            continue;
        }
        let Some((before, after)) = found.last_mut() else {
            continue;
        };
        if line.starts_with(b"@@ ") {
            in_hunk = true;
            "hunk".hash(before);
            "hunk".hash(after);
        } else if in_hunk && !line.is_empty() {
            // `\ No newline at end of file` is about the line before it.
            last = if line[0] == b'\\' { last } else { line[0] };
            if last != b'+' {
                line[1..].hash(before);
            }
            if last != b'-' {
                line[1..].hash(after);
            }
        } else if let Some(mode) = line.strip_prefix(b"old mode ").or(line.strip_prefix(b"deleted file mode ")) {
            mode.hash(before);
        } else if let Some(mode) = line.strip_prefix(b"new mode ").or(line.strip_prefix(b"new file mode ")) {
            mode.hash(after);
        } else if let Some(hashes) = line.strip_prefix(b"index ") {
            index = hashes.to_vec();
        } else if line.starts_with(b"Binary files ") {
            // No text to compare, but the hashes of the whole content.
            let both = text(&index);
            let both = both.split(' ').next().unwrap_or_default();
            if let Some((old, new)) = both.split_once("..") {
                old.hash(before);
                new.hash(after);
            }
        }
    }
    found.into_iter().map(|(before, after)| Patch { before: before.finish(), after: after.finish() }).collect()
}

/// The input for `log --stdin`: from `fork` to `base`, only what touches `files`.
fn range(fork: &str, base: &str, files: &[&[u8]]) -> Vec<u8> {
    let mut input = format!("{base}\n^{fork}\n").into_bytes();
    // One name to a line. If a name has a line break in it, look at all commits.
    if !files.iter().any(|f| f.contains(&b'\n')) {
        input.extend_from_slice(b"--\n");
        for file in files {
            input.extend_from_slice(file);
            input.push(b'\n');
        }
    }
    input
}

/// A path as `info/alternates` wants it.
fn quoted(path: &[u8]) -> Vec<u8> {
    if !path.contains(&b'\n') && !path.starts_with(b"\"") && !path.starts_with(b"#") {
        return [path, b"\n"].concat();
    }
    let inner: Vec<u8> = path.iter().flat_map(|b| format!("\\{b:03o}").into_bytes()).collect();
    [b"\"", &inner[..], b"\"\n"].concat()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn surprise(command: &str) -> Trouble {
    Trouble(format!("git {command} gave an answer that makes no sense"))
}
