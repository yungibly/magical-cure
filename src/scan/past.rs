//! What the base branch has been through.
//!
//! There are files that every branch edits: the routes, the changelog. They have
//! had hundreds of states since a branch left, and to find the one the branch
//! was in, merging into each would take minutes. So we read once what every
//! commit did, and merge only where that can have changed the answer.

use super::workbench::{range, surprise, text, Bench, Lines, Names, State};
use super::command::Answer;
use super::each;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// How far back we read ahead. What left the base before that is looked at alone.
const LINE: usize = 10_000;
/// Commits read by one git. Several run at a time.
const STRETCH: usize = 250;
/// Which commits to read: those on the direct line. What a merge brought, it did itself.
pub const DIRECT: &[&str] = &["--first-parent", "-m"];
/// The same for a branch that is looked at alone, so not for ever.
const ALONE: &[&str] = &["--first-parent", "-m", "--max-count=500"];
/// Those that are no merges, whichever way they came in.
pub const SINGLE: &[&str] = &["--full-history", "--no-merges", "--max-count=500"];
/// One line next to a change is all that git cares about. But among lines that look
/// alike it is not certain which is the new one, so count a few more in.
const CONTEXT: &str = "-U3";

/// A commit of the base.
pub struct Moment {
    /// What it led to.
    pub state: State,
    /// How many came after it, if we read ahead.
    place: usize,
    deeds: Vec<Deed>,
}

/// What a commit did to one file.
struct Deed {
    path: Vec<u8>,
    lines: Lines,
    /// See [`seam`].
    seams: Vec<u64>,
    /// The file came or went, or there are no lines to compare.
    whole: bool,
    /// What the changed places looked like before and after, a number each. It is the same
    /// for the same change elsewhere in the file, and swapped if that is taken back.
    looks: (u64, u64),
}

impl Deed {
    /// Something in a changed place: it is gone with `-`, new with `+`, or stands around it.
    fn see(&mut self, sign: u8, what: u64) {
        if sign != b'+' {
            self.looks.0 = hash(&(self.looks.0, what));
        }
        if sign != b'-' {
            self.looks.1 = hash(&(self.looks.1, what));
        }
    }
}

/// What was read ahead for one base.
struct Ahead {
    /// Every commit on its direct line, with how many came after it.
    places: HashMap<String, usize>,
    files: HashSet<Vec<u8>>,
    /// Newest first.
    moments: Vec<Arc<Moment>>,
    /// The place of the last commit that was read.
    end: usize,
}

/// By the commit of the base. If there are too many branches to judge them all in
/// one go, the next one carries on with this. Let go of with [`forget`].
static AHEAD: Mutex<BTreeMap<String, Arc<Ahead>>> = Mutex::new(BTreeMap::new());

fn ahead() -> MutexGuard<'static, BTreeMap<String, Arc<Ahead>>> {
    AHEAD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// It is a lot, and only of use while there are branches in dispute.
pub fn forget(bases: &[String]) {
    ahead().retain(|base, _| !bases.contains(base));
}

impl Ahead {
    /// None for a fork that we have not read back to.
    fn place(&self, fork: &str) -> Option<usize> {
        self.places.get(fork).copied().filter(|place| *place <= self.end)
    }
}

impl Moment {
    fn in_files<'a>(&'a self, files: &'a [&[u8]]) -> impl Iterator<Item = &'a Deed> {
        self.deeds.iter().filter(|d| files.contains(&d.path.as_slice()))
    }

    /// All lines it took out of these files and put into them.
    pub fn lines(&self, files: &[&[u8]]) -> Lines {
        let mut all = Lines::default();
        self.in_files(files).for_each(|d| all.add(&d.lines));
        all
    }

    /// True if one of `theirs` (newest first) does the same and no later one undid it.
    pub fn was_done_in(&self, theirs: &[Moment]) -> bool {
        let same: Vec<_> = self.deeds.iter().map(|d| (&d.path, d.looks)).collect();
        let undone: Vec<_> = self.deeds.iter().map(|d| (&d.path, (d.looks.1, d.looks.0))).collect();
        let mut theirs = theirs.iter().map(|m| m.deeds.iter().map(|d| (&d.path, d.looks)).collect::<Vec<_>>());
        theirs.find(|t| *t == same || *t == undone) == Some(same)
    }
}

/// The seams a branch touches.
pub struct Seams(HashSet<u64>, bool);

impl Seams {
    pub fn of(branch: &Moment) -> Self {
        Seams(branch.deeds.iter().flat_map(|d| d.seams.iter().copied()).collect(), branch.deeds.iter().any(|d| d.whole))
    }

    /// False if merging the branch gives the same before and after `moment`: git
    /// sees a dispute, or a change that is there already, only where one side
    /// touched the same lines as the other or those right next to them.
    pub fn meet(&self, moment: &Moment, files: &[&[u8]]) -> bool {
        moment.in_files(files).any(|d| self.1 || d.whole || d.seams.iter().any(|s| self.0.contains(s)))
    }
}

impl Bench {
    /// Prepare for many branches at once: what the base did to these files since
    /// the oldest of these forks.
    pub fn read_ahead(&self, base: &State, forks: &HashSet<&str>, files: &HashSet<&[u8]>) -> Answer<()> {
        let old = ahead().get(&base.commit).cloned();
        if old.is_some_and(|old| files.iter().all(|f| old.files.contains(*f)) && forks.iter().all(|f| old.place(f).is_some())) {
            return Ok(());
        }
        let count = format!("--max-count={LINE}");
        let out = text(&self.git.read(["rev-list", "--first-parent", &count, &base.commit])?);
        let line: Vec<&str> = out.lines().collect();
        let places: HashMap<String, usize> = line.iter().enumerate().map(|(i, c)| (c.to_string(), i)).collect();
        let end = forks.iter().filter_map(|f| places.get(*f)).max().copied().unwrap_or(0);
        let paths: Vec<&[u8]> = files.iter().copied().collect();
        let starts: Vec<usize> = (0..end).step_by(STRETCH).collect();
        let stretches = each(&starts, |start| self.moments(DIRECT, line[(start + STRETCH).min(end)], line[*start], &paths, &Names::new()));
        let mut moments = vec![];
        for stretch in stretches {
            for mut moment in stretch? {
                moment.place = *places.get(&moment.state.commit).ok_or_else(|| surprise("log"))?;
                moments.push(Arc::new(moment));
            }
        }
        let files = files.iter().map(|f| f.to_vec()).collect();
        ahead().insert(base.commit.clone(), Arc::new(Ahead { places, files, moments, end }));
        Ok(())
    }

    /// Each time the base changed one of these files since `fork`, newest first.
    pub fn past(&self, base: &State, fork: &str, files: &[&[u8]]) -> Answer<Vec<Arc<Moment>>> {
        let ahead = ahead().get(&base.commit).cloned();
        let ahead = ahead.as_ref().filter(|a| files.iter().all(|f| a.files.contains(*f)));
        if let Some((ahead, place)) = ahead.and_then(|a| Some((a, a.place(fork)?))) {
            let since = ahead.moments.iter().take_while(|m| m.place < place);
            return Ok(since.filter(|m| m.in_files(files).next().is_some()).cloned().collect());
        }
        Ok(self.moments(ALONE, fork, &base.commit, files, &Names::new())?.into_iter().map(Arc::new).collect())
    }

    /// What these commits between `fork` and `base` did to any of `files`, newest first.
    pub fn moments(&self, which: &[&str], fork: &str, base: &str, files: &[&[u8]], first_names: &Names) -> Answer<Vec<Moment>> {
        let args = ["log", "-p", CONTEXT, "--full-index", "--no-renames", "--format=tformat:commit %H %T", "--stdin"];
        let out = self.git.ask(args.iter().chain(which), &range(fork, base, files))?;
        Ok(read(&out, first_names))
    }

    /// What leads from one commit to another, as if it were one. None if nothing does.
    pub fn moment(&self, from: &str, to: &str) -> Answer<Option<Moment>> {
        let out = self.git.read(["diff-tree", "-r", "-p", CONTEXT, "--full-index", "--no-renames", from, to])?;
        Ok(read(&out, &Names::new()).pop())
    }
}

/// Where two lines meet, in any file. Whoever puts something between them, or
/// takes one of them away, touches it.
fn seam(before: u64, after: u64) -> u64 {
    (before.rotate_left(23) ^ after).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

/// What the first line of a file comes after, and the last one before.
const EDGE: u64 = 1;

/// A changed place with a few lines around it.
struct Hunk {
    /// The lines before this one, as it was and as it is.
    before: Option<(u64, u64)>,
    /// How the last line began.
    sign: u8,
}

impl Hunk {
    fn line(&mut self, deed: &mut Deed, name: &[u8], sign: u8, line: &[u8]) {
        let this = hash(line);
        if sign == b'\\' {
            // No newline at the end of the file. This is about the line before.
            return deed.see(self.sign, this);
        }
        deed.see(sign, this);
        self.sign = sign;
        // One that starts with a change is at the start of the file.
        let (old, new) = match self.before {
            Some(before) => before,
            None if sign != b' ' => (EDGE, EDGE),
            None => {
                self.before = Some((this, this));
                return;
            }
        };
        if sign != b'+' {
            deed.seams.push(seam(old, this));
        }
        if sign != b'-' {
            deed.seams.push(seam(new, this));
        }
        self.before = match sign {
            b'-' => Some((this, new)),
            b'+' => Some((old, this)),
            _ => Some((this, this)),
        };
        match sign {
            b'-' => deed.lines.take_out(hash(&(name, line))),
            b'+' => deed.lines.put_in(hash(&(name, line))),
            _ => {}
        }
    }

    fn end(self, deed: &mut Deed) {
        if let (Some((old, new)), true) = (self.before, self.sign != b' ') {
            deed.seams.extend([seam(old, EDGE), seam(new, EDGE)]);
        }
    }
}

/// Reads `log -p --full-index --format='tformat:commit %H %T'` or a bare diff.
/// `first_names`: count these files under the names they had at first.
fn read(out: &[u8], first_names: &Names) -> Vec<Moment> {
    let mut found: Vec<Moment> = vec![];
    let new = |commit: String, tree: String| Moment { state: State { commit, tree }, place: 0, deeds: vec![] };
    let mut open: Option<Hunk> = None;
    let mut name = vec![];
    let mut index: &[u8] = b"";
    for line in out.split(|b| *b == b'\n') {
        if !matches!(line.first(), Some(b' ' | b'-' | b'+' | b'\\')) {
            let deed = found.last_mut().and_then(|m| m.deeds.last_mut());
            open.take().zip(deed).into_iter().for_each(|(hunk, deed)| hunk.end(deed));
        }
        if let Some(ids) = line.strip_prefix(b"commit ") {
            let ids = text(ids);
            let (commit, tree) = ids.split_once(' ').unwrap_or_default();
            found.push(new(commit.into(), tree.into()));
            continue;
        }
        if let Some(names) = line.strip_prefix(b"diff --git ") {
            if found.is_empty() {
                found.push(new(String::new(), String::new()));
            }
            let path = file_name(names);
            name = first_names.get(&path).unwrap_or(&path).clone();
            let deed = Deed { path, lines: Lines::default(), seams: vec![], whole: false, looks: (0, 0) };
            found.last_mut().expect("not empty").deeds.push(deed);
        }
        let Some(deed) = found.last_mut().and_then(|m| m.deeds.last_mut()) else {
            continue;
        };
        if let Some(hunk) = &mut open {
            hunk.line(deed, &name, line[0], &line[1..]);
        } else if line.starts_with(b"@@") {
            open = Some(Hunk { before: None, sign: b' ' });
            deed.see(b' ', 0);
        } else if let Some(hashes) = line.strip_prefix(b"index ") {
            index = hashes.split(|b| *b == b' ').next().unwrap_or_default();
        } else if let Some(mode) = line.strip_prefix(b"old mode ").or(line.strip_prefix(b"deleted file mode ")) {
            deed.whole = true;
            deed.see(b'-', hash(mode));
        } else if let Some(mode) = line.strip_prefix(b"new mode ").or(line.strip_prefix(b"new file mode ")) {
            deed.whole = true;
            deed.see(b'+', hash(mode));
        } else if line.starts_with(b"Binary files ") {
            // No text to compare, but the hashes of the whole content.
            deed.whole = true;
            if let Some(middle) = index.windows(2).position(|w| w == b"..") {
                let (old, new) = (&index[..middle], &index[middle + 2..]);
                deed.lines.take_out(hash(&(name.as_slice(), old)));
                deed.lines.put_in(hash(&(name.as_slice(), new)));
                deed.see(b'-', hash(old));
                deed.see(b'+', hash(new));
            }
        }
    }
    found
}

fn hash(of: &(impl Hash + ?Sized)) -> u64 {
    let mut hasher = DefaultHasher::new();
    of.hash(&mut hasher);
    hasher.finish()
}

/// The name in `a/NAME b/NAME`, or in `"a/NAME" "b/NAME"` with everything
/// special written as `\t` or `\303`.
fn file_name(names: &[u8]) -> Vec<u8> {
    let first = &names[..names.len().saturating_sub(1) / 2];
    let Some(quoted) = first.strip_prefix(b"\"").and_then(|n| n.strip_suffix(b"\"")) else {
        return first.get(2..).unwrap_or_default().to_vec();
    };
    let mut name = vec![];
    let mut rest = quoted;
    while let Some((byte, tail)) = rest.split_first() {
        rest = tail;
        if *byte != b'\\' {
            name.push(*byte);
            continue;
        }
        let octal = tail.get(..3).and_then(|d| u8::from_str_radix(std::str::from_utf8(d).ok()?, 8).ok());
        let short = tail.first().map(|c| match b"abtnvfr".iter().position(|s| s == c) {
            Some(place) => 7 + place as u8,
            None => *c,
        });
        name.extend(octal.or(short));
        rest = &tail[if octal.is_some() { 3 } else { 1.min(tail.len()) }..];
    }
    name.drain(..2.min(name.len()));
    name
}

#[cfg(test)]
mod tests {
    use super::super::command::Scratch;
    use super::super::tests::{write, Kit};
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn only_what_happens_close_by_can_matter() {
        let kit = Kit::empty();
        let git = |args: &[&str]| kit.git(&kit.shop, args);
        kit.git(&kit.dir, &["init", "-q", "-b", "main", "shop"]);
        let lines = |change: &dyn Fn(&mut Vec<String>)| {
            let mut lines: Vec<String> = (1..=40).map(|i| format!("line {i}\n")).collect();
            change(&mut lines);
            write(&kit.shop, "a \"list\"\tü.txt", &lines.concat());
        };
        lines(&|_| {});
        let start = kit.commit(&kit.shop, "start");
        // Always from the same start, so that each stands for itself.
        let commit = |change: &dyn Fn(&mut Vec<String>)| {
            git(&["checkout", "-q", "--detach", &start]);
            lines(change);
            kit.commit(&kit.shop, "change")
        };
        let middle = commit(&|l| l.insert(20, "new\n".into()));
        let first = commit(&|l| l.insert(0, "new\n".into()));
        let last = commit(&|l| drop(l.pop()));
        let elsewhere = commit(&|l| l[30] = "other\n".into());
        let next_to_it = commit(&|l| l[20] = "other\n".into());
        let same_place = commit(&|l| l.insert(20, "other\n".into()));
        let at_the_top = commit(&|l| l.insert(0, "other\n".into()));
        let at_the_end = commit(&|l| l.push("other\n".into()));
        git(&["rm", "-r", "-q", "."]);
        let gone = kit.commit(&kit.shop, "gone");

        let scratch = Scratch::new().unwrap();
        let bench = Bench::new(&kit.shop.join(".git"), &scratch, &start, Instant::now() + Duration::from_secs(20)).unwrap();
        let name = "a \"list\"\tü.txt".as_bytes();
        let moment = |to: &str| bench.moment(&start, to).unwrap().unwrap();
        let meet = |branch: &str, base: &str| Seams::of(&moment(branch)).meet(&moment(base), &[name]);
        for (branch, expected) in [
            (&middle, [false, true, true, false, false, true]),
            (&first, [false, false, false, true, false, true]),
            (&last, [false, false, false, false, true, true]),
        ] {
            let found = [&elsewhere, &next_to_it, &same_place, &at_the_top, &at_the_end, &gone].map(|base| meet(branch, base));
            assert_eq!(found, expected);
        }
        assert!(bench.moment(&start, &start).unwrap().is_none());
    }

    #[test]
    fn reading_ahead_leaves_nothing_out() {
        let kit = Kit::empty();
        kit.git(&kit.dir, &["init", "-q", "-b", "main", "shop"]);
        let commits: Vec<String> = (0..6)
            .map(|i| {
                write(&kit.shop, ["a", "b"][i % 2], &format!("{i}\n"));
                kit.commit(&kit.shop, "change")
            })
            .collect();
        let scratch = Scratch::new().unwrap();
        let bench = Bench::new(&kit.shop.join(".git"), &scratch, &commits[0], Instant::now() + Duration::from_secs(20)).unwrap();
        let base = State { commit: commits[5].clone(), tree: String::new() };
        let past = |fork: usize, files: &[&[u8]]| -> Vec<String> {
            bench.past(&base, &commits[fork], files).unwrap().iter().map(|m| m.state.commit.clone()).collect()
        };
        let newest = |from: &[usize]| -> Vec<String> { from.iter().map(|i| commits[*i].clone()).collect() };
        // First as far back as one branch needs, then for others.
        bench.read_ahead(&base, &HashSet::from([commits[3].as_str()]), &HashSet::from([&b"a"[..]])).unwrap();
        for _ in 0..2 {
            assert_eq!(past(3, &[b"a"]), newest(&[4]));
            assert_eq!(past(0, &[b"a"]), newest(&[4, 2]));
            assert_eq!(past(3, &[b"b"]), newest(&[5]));
            assert_eq!(past(0, &[b"a", b"b"]), newest(&[5, 4, 3, 2, 1]));
            bench.read_ahead(&base, &HashSet::from([commits[0].as_str()]), &HashSet::from([&b"a"[..], b"b"])).unwrap();
        }
        forget(std::slice::from_ref(&base.commit));
        assert!(ahead().get(&base.commit).is_none());
    }

    #[test]
    fn names_as_git_writes_them() {
        assert_eq!(file_name(b"a/x y b/x y"), b"x y");
        assert_eq!(file_name(b"a/b/b b/b/b"), b"b/b");
        assert_eq!(file_name(br#""a/\"q\"\t\303\\n" "b/\"q\"\t\303\\n""#), b"\"q\"\t\xc3\\n");
    }
}
