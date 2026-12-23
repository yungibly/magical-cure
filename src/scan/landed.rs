//! Has this work landed? The question cure lives on.
//!
//! A branch has landed if its commits are in the base branch, or if its changes
//! are: agents' branches mostly end as one squashed commit that shares nothing
//! with the originals. So we ask git what merging the branch into the base would
//! change. If the answer is nothing, all of it is there.
//!
//! Often the base has moved on since, and the lines are different again. Then we
//! walk back through the states the base has had and stop at the first one that
//! is clear: either the branch was in it, and what came later built on that, or
//! most of it was not, because it never landed or was taken out again.
//!
//! Saying "landed" of something that has not is the worst mistake cure can make.
//! Whatever is not proven is open.

use super::bench::{Bench, Change, Changed, History, Lines, Names, Own, State};
use super::command::Answer;
use super::each;
use super::past::{forget, Seams, SINGLE};
use crate::model::Commit;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How many states of the base branch we are willing to try.
const STATES: usize = 500;
/// Time for disputed heads once the past has been read.
const AT_LEAST: Duration = Duration::from_secs(1);
/// A branch that changes more files than this is looked at alone.
const MANY_FILES: usize = 200;

/// What became of a commit and everything before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fate {
    /// In the base branch as it is.
    Merged,
    /// The same changes are, in other commits.
    Squashed,
    /// Not, or not all of it: these commits, newest first.
    Open(Vec<Commit>),
}

/// Answers from before. They depend on nothing but the commits asked about, so
/// they hold for good, and looking again costs next to nothing.
static KNOWN: Mutex<Option<HashMap<(String, String), Fate>>> = Mutex::new(None);

/// The fate of each head, seen from `bases`. In one of them is enough. Heads
/// that there was no time for until `enough` are left out.
pub fn fates(bench: &Bench, bases: &[String], heads: &[String], enough: Instant) -> HashMap<String, Answer<Fate>> {
    let seen_from = format!("{} {}", bases.join(" "), bench.merges);
    let mut fates: HashMap<String, Answer<Fate>> = HashMap::new();
    let mut asked: Vec<String> = vec![];
    {
        let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
        let known = known.get_or_insert_with(HashMap::new);
        for head in heads {
            match known.get(&(seen_from.clone(), head.clone())) {
                Some(fate) => drop(fates.insert(head.clone(), Ok(fate.clone()))),
                None if !asked.contains(head) => asked.push(head.clone()),
                None => {}
            }
        }
    }
    if asked.is_empty() {
        return fates;
    }
    // A base that is part of another one has nothing to add. If something was
    // taken out again since, it would even be wrong about that.
    let bases = match bench.independent(bases) {
        Ok(bases) => bases,
        Err(trouble) => {
            fates.extend(asked.into_iter().map(|h| (h, Err(trouble.clone()))));
            return fates;
        }
    };

    let groups: Vec<&[String]> = asked.chunks(16).collect();
    let groups = each(&groups, |heads| match Instant::now() < enough {
        true => look_at_all(bench, &bases, heads),
        false => vec![],
    });
    let groups: Vec<Group> = groups.into_iter().flatten().collect();
    let all = groups.iter().flat_map(|g| (0..g.heads.len()).map(move |i| (g, i)));
    let answer = |(group, i): &(&Group, usize)| {
        let fate = group.seen.as_ref().map_err(Clone::clone).and_then(|seen| judge(bench, seen, &group.heads[*i], *i));
        (group.heads[*i].clone(), fate)
    };
    // Most are clear at a glance. For the others we have to go through the past,
    // and that must get somewhere every time, however slow the machine is.
    let (clear, disputed): (Vec<_>, Vec<_>) = all.partition(|(group, i)| group.is_clear(*i));
    let mut answers = each(&clear, answer);
    if !disputed.is_empty() && Instant::now() < enough {
        read_ahead(bench, &groups);
        let enough = enough.max(Instant::now() + AT_LEAST);
        let judged = each(&disputed, |one| (Instant::now() < enough).then(|| answer(one)));
        if judged.iter().all(Option::is_some) {
            forget(&bases);
        }
        answers.extend(judged.into_iter().flatten());
    }

    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let known = known.get_or_insert_with(HashMap::new);
    if known.len() > 20_000 {
        known.clear();
    }
    for (head, fate) in answers {
        if let Ok(fate) = &fate {
            known.insert((seen_from.clone(), head.clone()), fate.clone());
        }
        fates.insert(head, fate);
    }
    fates
}

/// For all branches that are in dispute with a base, read what that base has been through.
fn read_ahead(bench: &Bench, groups: &[Group]) {
    let views = groups.iter().filter_map(|g| g.seen.as_ref().ok()).flat_map(|s| &s.views);
    let mut wanted: HashMap<&State, (HashSet<&str>, HashSet<&[u8]>)> = HashMap::new();
    for (base, looks) in views {
        let (forks, files) = wanted.entry(base).or_default();
        for look in looks.iter().flatten().filter(|l| !l.now.is_nothing() && l.change.files.len() <= MANY_FILES) {
            // One name to a line is how git is asked.
            if look.now.files().chain(look.change.paths()).all(|f| !f.contains(&b'\n')) {
                forks.extend(look.fork.as_deref());
                files.extend(look.now.files().chain(look.change.paths()));
            }
        }
    }
    for (base, (forks, files)) in wanted.into_iter().filter(|(_, (forks, _))| !forks.is_empty()) {
        // Whatever goes wrong here goes wrong again when it matters.
        let _ = bench.read_ahead(base, &forks, &files);
    }
}

/// Some heads that are looked at together, which is a lot faster than one by one.
struct Group {
    heads: Vec<String>,
    seen: Answer<Seen>,
}

impl Group {
    /// Landed for sure, or nothing to be had.
    fn is_clear(&self, place: usize) -> bool {
        let Ok(seen) = &self.seen else { return true };
        let mut looks = seen.views.iter().map(|(_, looks)| &looks[place]);
        looks.clone().all(|l| l.is_none()) || looks.any(|l| l.as_ref().is_some_and(|l| l.now.is_nothing()))
    }
}

struct Seen {
    history: History,
    /// For each base what each head looks like from there. None if it is in it as it is.
    views: Vec<(State, Vec<Option<Look>>)>,
}

fn look_at_all(bench: &Bench, bases: &[String], heads: &[String]) -> Vec<Group> {
    let look = || -> Answer<Seen> {
        let history = bench.history(bases, heads)?;
        let open: Vec<Point> = heads.iter().filter(|h| history.places.contains_key(*h)).map(|h| (h.as_str(), None)).collect();
        let trees = bench.trees(&bases.iter().map(|b| b.as_str()).collect::<Vec<_>>())?;
        let mut views = vec![];
        for (commit, tree) in bases.iter().zip(trees) {
            let base = State { commit: commit.clone(), tree };
            let mut looks = look_at(bench, &base, &open)?.into_iter();
            let looks = heads.iter().map(|h| history.places.get(h).and_then(|_| looks.next())).collect();
            views.push((base, looks));
        }
        Ok(Seen { history, views })
    };
    match look() {
        // One bad commit must not cost the others their answer.
        Err(_) if heads.len() > 1 && !bench.is_late() => {
            let (a, b) = heads.split_at(heads.len() / 2);
            let mut groups = look_at_all(bench, bases, a);
            groups.extend(look_at_all(bench, bases, b));
            groups
        }
        seen => vec![Group { heads: heads.to_vec(), seen }],
    }
}

fn judge(bench: &Bench, seen: &Seen, head: &str, place: usize) -> Answer<Fate> {
    let views: Vec<(&State, &Look)> = seen.views.iter().filter_map(|(base, looks)| Some((base, looks[place].as_ref()?))).collect();
    if views.is_empty() {
        return Ok(Fate::Merged);
    }
    for (base, look) in &views {
        if has_landed(bench, base, look)? {
            return Ok(Fate::Squashed);
        }
    }

    let history = &seen.history;
    let mut own = history.of(head);
    let is_merge = |i: &usize| history.commits[*i].parents.len() > 1;
    let mut left: Vec<usize> = own.iter().copied().filter(|i| !is_merge(i)).collect();
    let merges = left.len() < own.len();
    let mut idle = false;
    for (base, look) in views {
        idle |= look.fork.is_some() && look.change.files.is_empty();
        if merges || (own.len() > 1 && look.may_be_there_in_part()) {
            leave_out_what_landed(bench, base, history, &own, &mut left, look.change.files.is_empty())?;
        }
    }
    // A merge can carry changes of its own, which no single commit shows. They
    // are nothing to worry about if the outcome is a state the base has had.
    if left.is_empty() && (!merges || idle) {
        return Ok(Fate::Squashed);
    }
    if left.is_empty() {
        own.retain(is_merge);
        left = own;
    }
    let commits = left.iter().map(|i| &history.commits[*i]);
    Ok(Fate::Open(commits.map(|c| Commit { sha: c.sha.clone(), subject: c.subject.clone() }).collect()))
}

/// Parts of a branch may have landed: an earlier pull request from it, the branch
/// it was stacked on, single commits picked from it. `idle`: as a whole it changes
/// nothing. It may have been brought up to date after it landed. Or somebody took
/// back all they had done, and that has not landed.
fn leave_out_what_landed(
    bench: &Bench,
    base: &State,
    history: &History,
    own: &[usize],
    left: &mut Vec<usize>,
    idle: bool,
) -> Answer<()> {
    let commit = |i: &usize| &history.commits[*i];
    let earlier: Vec<Point> = own.iter().skip(1).take(30).map(|i| (commit(i).sha.as_str(), None)).collect();
    // Of a branch that comes back to where it started, half of the steps look as
    // if they had been taken in the base as well.
    let single: Vec<&Own> = left.iter().map(commit).filter(|c| !idle && c.parents.len() == 1).take(50).collect();
    let single = single.iter().map(|c| (c.sha.as_str(), Some(c.parents[0].as_str())));
    let looks = look_at(bench, base, &earlier.iter().copied().chain(single).collect::<Vec<_>>())?;
    let (earlier, single) = looks.split_at(earlier.len());

    // Everything up to the newest commit at which all of it was there.
    let mut busy = earlier.iter().filter(|l| !l.change.files.is_empty());
    let part = match busy.clone().find(|l| l.now.is_nothing()) {
        Some(look) => Some(look),
        None if idle => match busy.next() {
            Some(look) if has_landed(bench, base, look)? => Some(look),
            _ => None,
        },
        None => None,
    };
    if let Some(look) = part {
        let part: HashSet<usize> = history.of(&look.head).into_iter().collect();
        left.retain(|i| !part.contains(i));
    }
    for look in single {
        if left.iter().any(|i| commit(i).sha == look.head) && has_landed(bench, base, look)? {
            left.retain(|i| commit(i).sha != look.head);
        }
    }
    Ok(())
}

// ----------------------------------------------------- one state of the base

/// A head with all that came before it. Or a single commit, then with the one before it.
type Point<'a> = (&'a str, Option<&'a str>);

/// A branch or a single commit, seen from the base.
struct Look {
    head: String,
    tree: String,
    /// Where it left the base. None without a common history.
    fork: Option<String>,
    parent: Option<String>,
    /// All it does.
    change: Change,
    /// What of that is still to do in the base.
    now: Rest,
    /// Files it adds that the base has had, and has no longer.
    lost: HashSet<Vec<u8>>,
}

impl Look {
    /// False if every file that is not disputed would come back as a whole.
    fn may_be_there_in_part(&self) -> bool {
        let disputed = |path: &[u8]| self.now.at_odds.iter().any(|f| f == path);
        let clear: usize = self.change.files.iter().filter(|f| !disputed(&f.path)).map(|f| f.lines).sum();
        clear == 0 || self.now.gain.lines() < clear
    }
}

/// What merging would change.
#[derive(Default)]
struct Rest {
    gain: Change,
    /// Files where both sides changed the same place. They are not in `gain`.
    at_odds: Vec<Vec<u8>>,
}

impl Rest {
    fn is_nothing(&self) -> bool {
        self.gain.files.is_empty() && self.at_odds.is_empty()
    }

    fn files(&self) -> impl Iterator<Item = &[u8]> {
        self.gain.paths().chain(self.at_odds.iter().map(|f| f.as_slice()))
    }
}

fn look_at(bench: &Bench, base: &State, points: &[Point]) -> Answer<Vec<Look>> {
    if points.is_empty() {
        return Ok(vec![]);
    }
    let forks = bench.forks(&base.commit, &points.iter().map(|p| p.0).collect::<Vec<_>>())?;
    let ends = points.iter().zip(&forks).flat_map(|((head, parent), fork)| {
        // Without a common history there is nothing to compare; ask for anything.
        [parent.or(fork.as_deref()).unwrap_or(head), head]
    });
    let trees = bench.trees(&ends.collect::<Vec<_>>())?;
    let pairs: Vec<(&str, &str)> = trees.chunks_exact(2).map(|t| (t[0].as_str(), t[1].as_str())).collect();
    let changes = bench.differences(&pairs)?;
    let mut looks: Vec<Look> = points
        .iter()
        .zip(forks)
        .zip(changes.into_iter().zip(&pairs))
        .map(|(((head, parent), fork), (change, trees))| Look {
            head: head.to_string(),
            tree: trees.1.to_string(),
            fork,
            parent: parent.map(String::from),
            change,
            now: Rest::default(),
            lost: HashSet::new(),
        })
        .collect();

    let related: Vec<(&State, &Look)> = looks.iter().filter(|l| l.fork.is_some()).map(|l| (base, l)).collect();
    let rests = rests(bench, &related)?;
    for (look, rest) in looks.iter_mut().filter(|l| l.fork.is_some()).zip(rests) {
        look.now = rest;
    }

    // A new file that is missing may never have been there, or no longer.
    let missing = |l: &Look| l.now.gain.files.iter().any(|f| f.new);
    let forks: HashSet<&str> = looks.iter().filter(|l| missing(l)).filter_map(|l| l.fork.as_deref()).collect();
    let files: HashSet<&[u8]> =
        looks.iter().flat_map(|l| l.now.gain.files.iter().filter(|f| f.new).map(|f| f.path.as_slice())).collect();
    let lost = bench.added_since(base, &forks, &files.into_iter().collect::<Vec<_>>())?;
    for look in &mut looks {
        look.lost = look.change.paths().filter(|p| lost.contains(*p)).map(<[u8]>::to_vec).collect();
    }
    Ok(looks)
}

/// What of each branch is still to do in a state of the base.
fn rests(bench: &Bench, questions: &[(&State, &Look)]) -> Answer<Vec<Rest>> {
    if !bench.merges || (!bench.picks && questions.iter().any(|(_, l)| l.parent.is_some())) {
        // This git is too old to try a merge. All there is to see is which files
        // are not what they are in the branch.
        let pairs: Vec<(&str, &str)> = questions.iter().map(|(state, look)| (state.tree.as_str(), look.tree.as_str())).collect();
        let different = bench.differences(&pairs)?;
        return Ok(different
            .into_iter()
            .zip(questions)
            .map(|(different, (_, look))| Rest {
                gain: Change::default(),
                at_odds: different.paths().filter(|p| look.change.has(p)).map(<[u8]>::to_vec).collect(),
            })
            .collect());
    }
    let pairs: Vec<_> = questions.iter().map(|(s, l)| (s.commit.as_str(), l.head.as_str(), l.parent.as_deref())).collect();
    let merged = bench.merge(&pairs)?;
    let pairs: Vec<(&str, &str)> = questions.iter().zip(&merged).map(|((s, _), m)| (s.tree.as_str(), m.tree.as_str())).collect();
    let gains = bench.differences(&pairs)?;
    Ok(gains
        .into_iter()
        .zip(merged)
        .map(|(mut gain, merged)| {
            gain.files.retain(|f| !merged.at_odds.contains(&f.path));
            Rest { gain, at_odds: merged.at_odds }
        })
        .collect())
}

// ----------------------------------------------------- the past of the base

/// True if all of it is in the base, or was, and has not been taken out since.
fn has_landed(bench: &Bench, base: &State, look: &Look) -> Answer<bool> {
    let Some(fork) = look.fork.as_deref() else {
        return Ok(false);
    };
    // A branch that changes nothing is there and is not.
    if look.change.files.is_empty() || is_missing(bench, base, look, &look.now)? {
        return Ok(false);
    }
    if look.now.is_nothing() {
        return Ok(true);
    }
    if !bench.merges || (look.parent.is_some() && !bench.picks) {
        return has_landed_by_patch(bench, base, fork, look);
    }

    // Only these files are in question; the others are there.
    let mut unclear: HashSet<Vec<u8>> = look.now.files().map(<[u8]>::to_vec).collect();
    // The base may have given one another name. Then git speaks of it by its newest
    // name, which older states do not know, and only the whole counts.
    let known = |rest: &Rest| rest.files().all(|f| look.change.has(f));
    let by_name = known(&look.now);

    let start = look.parent.as_deref().unwrap_or(fork);
    let Some(ours) = bench.moment(start, &look.head)? else {
        return Ok(false);
    };
    let all: Vec<&[u8]> = look.change.paths().collect();
    let files: Vec<&[u8]> = all.iter().copied().chain(look.now.files().filter(|f| !look.change.has(f))).collect();
    let past = bench.past(base, fork, &files)?;
    // The newest state gives the answer that we have already, and so does the one
    // before it, unless what came in between met with what the branch does. If names
    // have changed, that cannot be told.
    let seams = Seams::of(&ours);
    let telling = (1..past.len()).filter(|i| !by_name || seams.meet(&past[i - 1], &files));
    let telling: Vec<usize> = telling.take(STATES).collect();
    // Where the lines around it have changed as well, a revert looks like any other
    // dispute, and we have walked past it.
    let was_kept = |i: usize| {
        let later: Vec<Lines> = past[..i].iter().map(|m| m.lines(&all)).collect();
        Ok(!bench.was_undone(base, &past[i].state, fork, (&ours.lines(&all), &look.head), &later, &all)?)
    };

    let mut rest = &telling[..];
    let mut stride = 6;
    while !rest.is_empty() {
        let (some, more) = rest.split_at(stride.min(rest.len()));
        let questions: Vec<(&State, &Look)> = some.iter().map(|i| (&past[*i].state, look)).collect();
        for (i, then) in some.iter().zip(rests(bench, &questions)?) {
            if then.is_nothing() {
                return was_kept(*i);
            }
            if is_missing(bench, &past[*i].state, look, &then)? {
                return Ok(false);
            }
            if by_name && known(&then) {
                unclear.retain(|f| then.files().any(|t| t == f));
            }
            if unclear.is_empty() {
                return was_kept(*i);
            }
        }
        (rest, stride) = (more, stride * 3);
    }
    Ok(false)
}

/// True if most of a branch is not in this state of the base, by lines or by files.
/// New files that it had and has no longer may only have been moved, so look for them.
/// And they may be gone because they have served their purpose, so of the files,
/// only those count that were there before: they are as if nothing had happened.
fn is_missing(bench: &Bench, state: &State, look: &Look, rest: &Rest) -> Answer<bool> {
    let changed: Vec<&Changed> = look.change.files.iter().filter(|f| !f.new).collect();
    let is_back = |file: &&&Changed| rest.gain.files.iter().any(|f| f.path == file.path && f.lines >= file.lines);
    let back = changed.iter().filter(is_back).count();
    if back > 0 && back * 2 >= changed.len() {
        return Ok(true);
    }
    let is_most = |lines: usize| lines > 0 && lines * 2 >= look.change.lines();
    if !is_most(rest.gain.lines()) {
        return Ok(false);
    }
    if !rest.gain.files.iter().any(|f| f.new && look.lost.contains(&f.path)) {
        return Ok(true);
    }
    let moved = bench.moved(&look.tree, &state.tree)?;
    Ok(is_most(rest.gain.files.iter().filter(|f| !moved.contains(&f.path)).map(|f| f.lines).sum()))
}

/// Without merges: look for one commit that does the same as the whole branch.
fn has_landed_by_patch(bench: &Bench, base: &State, fork: &str, look: &Look) -> Answer<bool> {
    let start = look.parent.as_deref().unwrap_or(fork);
    let files: Vec<&[u8]> = look.change.paths().collect();
    let theirs = bench.moments(SINGLE, fork, &base.commit, &files, &Names::new())?;
    if !bench.moment(start, &look.head)?.is_some_and(|ours| ours.was_done_in(&theirs)) {
        return Ok(false);
    }
    // Somebody may have taken it back by hand, if only in part. Then some file in
    // the base is nearer to where the branch started than to where it ended.
    let start = bench.trees(&[start])?.remove(0);
    let distances = bench.differences(&[(&start, &base.tree), (&look.tree, &base.tree)])?;
    let lines = |change: &Change, path: &[u8]| change.files.iter().find(|f| f.path == path).map_or(0, |f| f.lines);
    Ok(look.change.paths().all(|p| lines(&distances[1], p) <= lines(&distances[0], p))
        && look.change.paths().any(|p| lines(&distances[1], p) < lines(&distances[0], p)))
}
