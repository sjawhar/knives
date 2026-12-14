//! Bounded, identity-aware proof for the cut-only hand-fix fallback.
//!
//! We infer all maximum line alignments, then enumerate contextual placements
//! of their hunks. When a member base differs from the baseline, its origins
//! are unknown: treating its lines as absent from the target over-approximates
//! permitted skips, so it can refuse extra cases but cannot hide a result.
//! The quadratic alignment table is capped separately to bound memory use.

use super::PlacementLimit;

const LIMIT: usize = super::MAX_PLACEMENT_STEPS;
const MAX_ALIGNMENT_CELLS: usize = 16_000_000;
const MAX_LINES: usize = super::MAX_PLACEMENT_LINES;

#[derive(Clone)]
struct Line<'a> {
    text: &'a [u8],
    id: usize,
    protected: bool,
}

#[derive(Clone)]
struct Tombstone<'a> {
    before: Option<usize>,
    after: Option<usize>,
    deleted: Vec<&'a [u8]>,
    allowed: Vec<&'a [u8]>,
    reference_only: bool,
}

#[derive(Clone)]
struct State<'a> {
    lines: Vec<Line<'a>>,
    tombstones: Vec<Tombstone<'a>>,
    uncertain: bool,
    erased: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Author {
    Fix,
    Reference,
    Member,
}

struct Hunk<'a> {
    source: Vec<Line<'a>>,
    start: usize,
    end: usize,
    replacement: Vec<Line<'a>>,
    author: Author,
}

/// Why the bounded proof does not carry a fix ([`prove`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Refusal {
    /// A complete placement gives a file other than the held one.
    Differ(Difference),
    /// The proof reached a bound: more than [`LIMIT`] steps, or a file of
    /// more than [`MAX_LINES`] lines or an alignment table of more than
    /// [`MAX_ALIGNMENT_CELLS`] cells, which a file's length decides.
    Bound(PlacementLimit),
    /// The caller did not certify the members' line origins, or a member's
    /// base differs from the baseline: that member's index, where one does.
    Uncertified(Option<usize>),
    /// A branch of the proof finds no placement that keeps the fix intact:
    /// the fix, the reference or a member's change conflicts there, which
    /// ends the proof.
    Conflict,
}

/// A complete placement whose file differs from the held one
/// ([`Refusal::Differ`]): the first that the proof reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Difference {
    /// The order in which the placement applies the members, by index.
    pub(super) order: Vec<usize>,
    /// The first line, counted from 1, where the two files differ.
    pub(super) line: usize,
    /// The placement's line there with its line ending, where it has one.
    pub(super) placed: Option<String>,
    /// The held file's line there with its line ending, where it has one.
    pub(super) held: Option<String>,
    /// The member order of a placement that gives the held file, where the
    /// proof reached one.
    pub(super) matched: Option<Vec<usize>>,
    /// Whether the proof read every placement, so that no `matched` means
    /// that no placement gives the held file; a conflict or the bound can
    /// end it first.
    pub(super) exhaustive: bool,
}

struct Budget {
    used: usize,
    next_id: usize,
    exhausted: Option<PlacementLimit>,
}

impl Budget {
    const fn take(&mut self) -> Option<()> {
        self.used = self.used.saturating_add(1);
        if self.used > LIMIT {
            return self.exhaust(PlacementLimit::Steps);
        }
        Some(())
    }
    const fn exhaust(&mut self, limit: PlacementLimit) -> Option<()> {
        self.exhausted = Some(limit);
        None
    }
    fn id(&mut self) -> Option<usize> {
        let id = self.next_id;
        self.next_id = id.checked_add(1)?;
        Some(id)
    }
}

/// What the walk of member orders found ([`Walk::visit`]).
#[derive(Default)]
struct Found {
    difference: Option<Difference>,
    matched: Option<Vec<usize>>,
}

fn line_text(line: &[u8]) -> String {
    String::from_utf8_lossy(line).into_owned()
}

/// The first line, counted from 1, where `placed` and `held` differ, with
/// each one's line there ([`Difference`]).
fn first_difference(placed: &[Line<'_>], held: &[u8]) -> (usize, Option<String>, Option<String>) {
    let held = lines(held);
    let mut index = 0;
    loop {
        let ours = placed.get(index).map(|line| line.text);
        let theirs = held.get(index).copied();
        if ours != theirs || (ours.is_none() && theirs.is_none()) {
            return (index + 1, ours.map(line_text), theirs.map(line_text));
        }
        index += 1;
    }
}

fn lines(bytes: &[u8]) -> Vec<&[u8]> {
    bytes.split_inclusive(|b| *b == b'\n').collect()
}

fn equal(lines: &[Line<'_>], bytes: &[u8]) -> bool {
    let mut offset = 0usize;
    for line in lines {
        let Some(end) = offset.checked_add(line.text.len()) else {
            return false;
        };
        if bytes.get(offset..end) != Some(line.text) {
            return false;
        }
        offset = end;
    }
    offset == bytes.len()
}

struct AlignmentWalk<'s, 'a, 'b> {
    old: &'s [&'a [u8]],
    new: &'s [&'a [u8]],
    dp: &'s [u32],
    width: usize,
    path: Vec<(usize, usize)>,
    out: Vec<Vec<(usize, usize)>>,
    budget: &'b mut Budget,
}

impl AlignmentWalk<'_, '_, '_> {
    fn walk(&mut self, (i, j): (usize, usize)) -> Option<()> {
        let remaining = *self.dp.get(i * self.width + j)?;
        if remaining == 0 {
            self.budget.take()?;
            self.out.push(self.path.clone());
            return Some(());
        }
        let mut a = i;
        while a < self.old.len() && *self.dp.get(a * self.width + j)? == remaining {
            let mut b = j;
            while b < self.new.len() && *self.dp.get(a * self.width + b)? == remaining {
                if self.old.get(a)? == self.new.get(b)?
                    && *self.dp.get((a + 1) * self.width + b + 1)? + 1 == remaining
                {
                    self.path.push((a, b));
                    self.walk((a + 1, b + 1))?;
                    self.path.pop();
                }
                b += 1;
            }
            a += 1;
        }
        Some(())
    }
}

// Enumerate each maximum index alignment once, not each equivalent path
// through the dynamic programming table. Skipping a line is possible only
// while the remaining suffix can still attain the required LCS length.
fn alignments(
    old: &[&[u8]],
    new: &[&[u8]],
    budget: &mut Budget,
) -> Option<Vec<Vec<(usize, usize)>>> {
    if old.len() > MAX_LINES || new.len() > MAX_LINES {
        budget.exhaust(PlacementLimit::Lines)?;
    }
    let width = new.len().checked_add(1)?;
    let cells = old.len().checked_add(1)?.checked_mul(width)?;
    if cells > MAX_ALIGNMENT_CELLS {
        budget.exhaust(PlacementLimit::Lines)?;
    }
    let mut dp = vec![0u32; cells];
    for (i, old_line) in old.iter().enumerate().rev() {
        for (j, new_line) in new.iter().enumerate().rev() {
            let value = if old_line == new_line {
                1 + *dp.get((i + 1) * width + j + 1)?
            } else {
                (*dp.get((i + 1) * width + j)?).max(*dp.get(i * width + j + 1)?)
            };
            *dp.get_mut(i * width + j)? = value;
        }
    }
    let mut walk = AlignmentWalk {
        old,
        new,
        dp: &dp,
        width,
        path: Vec::new(),
        out: Vec::new(),
        budget,
    };
    walk.walk((0, 0))?;
    Some(walk.out)
}

// An alignment describes a sequence of source-relative hunks. Their sources
// are the canonical intermediate files, not a selected target placement.
fn hunks<'a>(
    (source, new): (&[Line<'a>], &[&'a [u8]]),
    alignment: &[(usize, usize)],
    author: Author,
    budget: &mut Budget,
) -> Option<Vec<Hunk<'a>>> {
    let mut canonical = source.to_vec();
    let mut result = Vec::new();
    let (mut old_at, mut new_at, mut cursor) = (0, 0, 0_usize);
    for (old_match, new_match) in alignment
        .iter()
        .copied()
        .chain(std::iter::once((source.len(), new.len())))
    {
        if old_at != old_match || new_at != new_match {
            let end = cursor.checked_add(old_match.checked_sub(old_at)?)?;
            let mut replacement = Vec::new();
            for text in new.get(new_at..new_match)? {
                replacement.push(Line {
                    text,
                    id: budget.id()?,
                    protected: author == Author::Fix,
                });
            }
            result.push(Hunk {
                source: canonical.clone(),
                start: cursor,
                end,
                replacement: replacement.clone(),
                author,
            });
            canonical.get(cursor..end)?;
            canonical.splice(cursor..end, replacement);
            cursor = cursor.checked_add(new_match.checked_sub(new_at)?)?;
        }
        if old_match < source.len() {
            cursor += 1;
        }
        old_at = old_match + usize::from(old_match < source.len());
        new_at = new_match + usize::from(new_match < new.len());
    }
    Some(result)
}

fn has_origin(source: &[Line<'_>], id: usize) -> bool {
    source.iter().any(|line| line.id == id)
}

// The selected context and old lines may match any equal-valued target line.
// Only lines absent from the hunk source can be skipped between matches.
fn embeddings(
    (target, source, pattern): (&[Line<'_>], &[Line<'_>], &[&[u8]]),
    positions: &mut Vec<usize>,
    out: &mut Vec<Vec<usize>>,
    budget: &mut Budget,
) -> Option<()> {
    if positions.len() == pattern.len() {
        budget.take()?;
        out.push(positions.clone());
        return Some(());
    }
    let start = positions.last().map_or(0, |p| p + 1);
    for at in start..target.len() {
        if !positions.is_empty() && at > start && has_origin(source, target.get(at - 1)?.id) {
            break;
        }
        if target.get(at)?.text == *pattern.get(positions.len())? {
            // Also count partial embeddings, including dead-end searches.
            budget.take()?;
            positions.push(at);
            embeddings((target, source, pattern), positions, out, budget)?;
            positions.pop();
        }
    }
    Some(())
}

fn gap<'s, 'a>(state: &'s State<'a>, t: &Tombstone<'a>) -> Option<&'s [Line<'a>]> {
    let find = |id| state.lines.iter().position(|line| line.id == id);
    let start = match t.before {
        Some(id) => find(id)? + 1,
        None => 0,
    };
    let end = match t.after {
        Some(id) => find(id)?,
        None => state.lines.len(),
    };
    state.lines.get(start..end)
}

fn intact(state: &State<'_>) -> bool {
    state.tombstones.iter().all(|t| {
        let Some(section) = gap(state, t) else {
            return false;
        };
        let mut allowed = t.allowed.iter();
        section
            .iter()
            .filter(|line| t.deleted.contains(&line.text))
            .all(|line| allowed.any(|text| *text == line.text))
    })
}

type Output<'a> = (Vec<Line<'a>>, Option<Tombstone<'a>>);

struct MappedPlacement<'a> {
    replacement: Vec<Line<'a>>,
    removed: Vec<usize>,
    erased: bool,
    outputs: Vec<Output<'a>>,
}

fn preceding_id(lines: &[Line<'_>], index: usize) -> Result<Option<usize>, ()> {
    match index.checked_sub(1) {
        Some(previous) => Ok(Some(lines.get(previous).ok_or(())?.id)),
        None => Ok(None),
    }
}

fn insertion_outputs<'a>(
    state: &State<'a>,
    hunk: &Hunk<'a>,
    (map, before, after): (&[usize], Option<usize>, Option<usize>),
    (replacement, budget): (&[Line<'a>], &mut Budget),
) -> Option<Vec<Output<'a>>> {
    let low = if before.is_some() {
        map.first()?.checked_add(1)?
    } else {
        0
    };
    let high = if after.is_some() {
        *map.last()?
    } else {
        state.lines.len()
    };
    let mut outputs = Vec::new();
    for at in low..=high {
        let edge = if before.is_none() {
            state.lines.get(at..high)?
        } else if after.is_none() {
            state.lines.get(low..at)?
        } else {
            state.lines.get(at..at)?
        };
        if edge.iter().any(|line| has_origin(&hunk.source, line.id)) {
            continue;
        }
        budget.take()?;
        let mut output = state.lines.clone();
        output.splice(at..at, replacement.iter().cloned());
        let tomb = if hunk.author == Author::Fix {
            Some(Tombstone {
                before: preceding_id(&state.lines, at).ok()?,
                after: state.lines.get(at).map(|l| l.id),
                deleted: Vec::new(),
                allowed: Vec::new(),
                reference_only: true,
            })
        } else {
            None
        };
        outputs.push((output, tomb));
    }
    Some(outputs)
}

fn mapped_placement<'a>(
    state: &State<'a>,
    hunk: &Hunk<'a>,
    (map, before, after): (&[usize], Option<usize>, Option<usize>),
    budget: &mut Budget,
) -> Option<MappedPlacement<'a>> {
    let count = hunk.end.checked_sub(hunk.start)?;
    let offset = usize::from(before.is_some());
    let old = map.get(offset..offset.checked_add(count)?)?;
    let mut protected = false;
    let mut unprotected = false;
    for &i in old {
        let line = state.lines.get(i)?;
        protected |= line.protected;
        unprotected |= !line.protected;
    }
    if hunk.author == Author::Member && protected {
        return None;
    }
    let mut replacement = hunk.replacement.clone();
    if hunk.author == Author::Reference {
        for line in &mut replacement {
            line.protected = protected;
        }
    }
    let erased =
        hunk.author == Author::Reference && protected && (unprotected || replacement.is_empty());
    let removed = old
        .iter()
        .map(|&i| state.lines.get(i).map(|line| line.id))
        .collect::<Option<Vec<_>>>()?;
    let outputs = if count == 0 {
        insertion_outputs(state, hunk, (map, before, after), (&replacement, budget))?
    } else {
        let mut outputs = Vec::new();
        let first = *old.first()?;
        let last = *old.last()?;
        let middle: Vec<_> = state
            .lines
            .get(first..=last)?
            .iter()
            .enumerate()
            .filter(|(offset, _)| !old.contains(&(first + offset)))
            .map(|(_, line)| line.clone())
            .collect();
        let tomb = if hunk.author == Author::Fix {
            let deleted = old
                .iter()
                .map(|&i| state.lines.get(i).map(|line| line.text))
                .collect::<Option<Vec<_>>>()?;
            Some(Tombstone {
                before: preceding_id(&state.lines, first).ok()?,
                after: state.lines.get(last + 1).map(|l| l.id),
                deleted,
                allowed: Vec::new(),
                reference_only: false,
            })
        } else {
            None
        };
        let slots = if replacement.is_empty() {
            1
        } else {
            middle.len() + 1
        };
        for slot in 0..slots {
            budget.take()?;
            let mut output = state.lines.get(..first)?.to_vec();
            output.extend_from_slice(middle.get(..slot)?);
            output.extend_from_slice(&replacement);
            output.extend_from_slice(middle.get(slot..)?);
            output.extend_from_slice(state.lines.get(last + 1..)?);
            outputs.push((output, tomb.clone()));
        }
        outputs
    };
    Some(MappedPlacement {
        replacement,
        removed,
        erased,
        outputs,
    })
}

fn placements<'a>(
    state: &State<'a>,
    hunk: &Hunk<'a>,
    budget: &mut Budget,
) -> Option<Vec<State<'a>>> {
    let before = hunk.start.checked_sub(1);
    let after = (hunk.end < hunk.source.len()).then_some(hunk.end);
    let mut pattern = Vec::new();
    if let Some(i) = before {
        pattern.push(hunk.source.get(i)?.text);
    }
    pattern.extend(
        hunk.source
            .get(hunk.start..hunk.end)?
            .iter()
            .map(|l| l.text),
    );
    if let Some(i) = after {
        pattern.push(hunk.source.get(i)?.text);
    }
    let mut maps = Vec::new();
    embeddings(
        (&state.lines, &hunk.source, &pattern),
        &mut Vec::new(),
        &mut maps,
        budget,
    )?;
    let mut results = Vec::new();
    for map in maps {
        let MappedPlacement {
            replacement,
            removed,
            erased,
            outputs,
        } = mapped_placement(state, hunk, (&map, before, after), budget)?;
        for (output, tomb) in outputs {
            // An unterminated line followed by another token would change
            // token boundaries on serialization; refuse that intermediate.
            if output
                .iter()
                .take(output.len().saturating_sub(1))
                .any(|line| !line.text.ends_with(b"\n"))
            {
                return None;
            }
            let mut next = state.clone();
            next.erased |= erased;
            for t in &mut next.tombstones {
                for anchor in [&mut t.before, &mut t.after] {
                    if anchor.is_some_and(|id| removed.contains(&id)) {
                        if removed.len() == 1 && replacement.len() == 1 {
                            *anchor = Some(replacement.first()?.id);
                        } else {
                            next.uncertain = true;
                        }
                    }
                }
            }
            if let Some(t) = tomb {
                next.tombstones.push(t);
            }
            next.lines = output;
            if hunk.author == Author::Member && (next.uncertain || !intact(&next)) {
                return None;
            }
            results.push(next);
        }
    }
    Some(results)
}

fn apply<'a>(
    mut states: Vec<State<'a>>,
    hunks: &[Hunk<'a>],
    member: bool,
    budget: &mut Budget,
) -> Option<Vec<State<'a>>> {
    for hunk in hunks {
        let mut next = Vec::new();
        for state in states {
            let found = placements(&state, hunk, budget)?;
            if member && found.is_empty() {
                return None;
            }
            next.extend(found);
        }
        states = next;
    }
    Some(states)
}

fn prelude<'a>(
    states: Vec<State<'a>>,
    target: &'a [u8],
    author: Author,
    budget: &mut Budget,
) -> Option<Vec<State<'a>>> {
    let dest = lines(target);
    let mut out = Vec::new();
    for state in states {
        let source: Vec<_> = state.lines.iter().map(|l| l.text).collect();
        for alignment in alignments(&source, &dest, budget)? {
            let patch = hunks((&state.lines, &dest), &alignment, author, budget)?;
            for candidate in apply(vec![state.clone()], &patch, false, budget)? {
                if equal(&candidate.lines, target) {
                    out.push(candidate);
                }
            }
        }
    }
    Some(out)
}

struct Walk<'a, 'b> {
    base: &'b [Line<'a>],
    steps: &'a [(Vec<u8>, Vec<u8>)],
    after: &'a [u32],
    held: &'a [u8],
    budget: &'b mut Budget,
    order: Vec<usize>,
    found: &'b mut Found,
}

impl<'a> Walk<'a, '_> {
    /// Visit each complete placement reachable from `state`, whose members
    /// in `mask` are applied, in `self.order`. A complete placement that
    /// gives a file other than the held one is recorded and the walk goes
    /// on, so that the refusal can name a placement that gives the held
    /// file too; `None` ends the walk at a member that finds no placement,
    /// at the bound, or once it has both such placements.
    fn visit(&mut self, state: &State<'a>, mask: u32) -> Option<()> {
        self.budget.take()?;
        let full = (1u32 << self.steps.len()) - 1;
        if mask == full {
            if equal(&state.lines, self.held) {
                self.found.matched.get_or_insert_with(|| self.order.clone());
            } else if self.found.difference.is_none() {
                let (line, placed, held) = first_difference(&state.lines, self.held);
                self.found.difference = Some(Difference {
                    order: self.order.clone(),
                    line,
                    placed,
                    held,
                    matched: None,
                    exhaustive: false,
                });
            }
            // A difference beside a placement that gives the held file names
            // both placements the refusal needs; reading on adds nothing.
            if self.found.difference.is_some() && self.found.matched.is_some() {
                return None;
            }
            return Some(());
        }
        let mut visited = false;
        for index in 0..self.steps.len() {
            let bit = 1u32 << index;
            if mask & bit != 0 || *self.after.get(index)? & !mask != 0 {
                continue;
            }
            visited = true;
            let steps = self.steps;
            let (base, tip) = steps.get(index)?;
            let member_base = lines(base);
            let target = lines(tip);
            // The caller proves that each member base has the baseline's
            // line origins. Equal bytes alone are not such a proof.
            let source = self.base.to_vec();
            for alignment in alignments(&member_base, &target, self.budget)? {
                let patch = hunks((&source, &target), &alignment, Author::Member, self.budget)?;
                for next in apply(vec![state.clone()], &patch, true, self.budget)? {
                    self.order.push(index);
                    let reached = self.visit(&next, mask | bit);
                    self.order.pop();
                    reached?;
                }
            }
        }
        visited.then_some(())
    }
}

pub(super) type StepInputs<'a> = (&'a [(Vec<u8>, Vec<u8>)], &'a [u32]);

/// Whether `held` is the one file that every bounded placement of the fix
/// (`baseline` to `adopted`), the reference's later change (to `reference`)
/// and each member's change, in every permitted member order, gives: `Ok`
/// only then, and otherwise the first cause that the proof hit
/// ([`Refusal`]). A placement whose file differs from `held` outranks a
/// later conflict or bound, since it alone decides the refusal.
pub(super) fn prove<'a>(
    files: (&'a [u8], &'a [u8], &'a [u8], &'a [u8]),
    inputs: StepInputs<'a>,
    origins_certified: bool,
) -> Result<(), Refusal> {
    fn run<'a>(
        (baseline, adopted, reference, held): (&'a [u8], &'a [u8], &'a [u8], &'a [u8]),
        (steps, after): StepInputs<'a>,
        (budget, found): (&mut Budget, &mut Found),
    ) -> Option<()> {
        if steps.is_empty() || steps.len() >= 32 || steps.len() != after.len() {
            return None;
        }
        let valid_mask = (1u32 << steps.len()) - 1;
        if after.iter().any(|mask| mask & !valid_mask != 0) {
            return None;
        }
        let mut base = Vec::new();
        for text in lines(baseline) {
            base.push(Line {
                text,
                id: budget.id()?,
                protected: false,
            });
        }
        let initial = State {
            lines: base.clone(),
            tombstones: Vec::new(),
            uncertain: false,
            erased: false,
        };
        let mut fixed = prelude(vec![initial], adopted, Author::Fix, budget)?;
        if fixed.is_empty() {
            return None;
        }
        for state in &mut fixed {
            let allowed: Option<Vec<Vec<&[u8]>>> = state
                .tombstones
                .iter()
                .map(|t| {
                    Some(
                        gap(state, t)?
                            .iter()
                            .filter(|l| t.deleted.contains(&l.text))
                            .map(|l| l.text)
                            .collect(),
                    )
                })
                .collect();
            for (t, values) in state.tombstones.iter_mut().zip(allowed?) {
                t.allowed = values;
            }
        }
        let references = prelude(fixed, reference, Author::Reference, budget)?;
        if references.is_empty() {
            return None;
        }
        for mut state in references {
            if state.erased || state.uncertain || !intact(&state) {
                return None;
            }
            state.tombstones.retain(|t| !t.reference_only);
            Walk {
                base: &base,
                steps,
                after,
                held,
                budget,
                order: Vec::new(),
                found,
            }
            .visit(&state, 0)?;
        }
        Some(())
    }
    let (baseline, ..) = files;
    if !origins_certified {
        return Err(Refusal::Uncertified(None));
    }
    if let Some(index) = inputs
        .0
        .iter()
        .position(|(base, _)| base.as_slice() != baseline)
    {
        return Err(Refusal::Uncertified(Some(index)));
    }
    let mut budget = Budget {
        used: 0,
        next_id: 0,
        exhausted: None,
    };
    let mut found = Found::default();
    let complete = run(files, inputs, (&mut budget, &mut found)).is_some();
    if let Some(mut difference) = found.difference {
        difference.matched = found.matched;
        difference.exhaustive = complete;
        return Err(Refusal::Differ(difference));
    }
    match (complete, budget.exhausted) {
        (true, _) => Ok(()),
        (false, Some(limit)) => Err(Refusal::Bound(limit)),
        (false, None) => Err(Refusal::Conflict),
    }
}
