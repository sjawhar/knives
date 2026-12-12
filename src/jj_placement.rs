//! Bounded, identity-aware proof for the cut-only hand-fix fallback.
//!
//! We infer all maximum line alignments, then enumerate contextual placements
//! of their hunks. When a member base differs from the baseline, its origins
//! are unknown: treating its lines as absent from the target over-approximates
//! permitted skips, so it can refuse extra cases but cannot hide a result.
//! The quadratic alignment table is capped separately to bound memory use.

const LIMIT: usize = 4096;
const MAX_ALIGNMENT_CELLS: usize = 16_000_000;
const MAX_LINES: usize = 2048;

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

struct Budget {
    used: usize,
    next_id: usize,
}

impl Budget {
    fn take(&mut self) -> Option<()> {
        self.used = self.used.checked_add(1)?;
        (self.used <= LIMIT).then_some(())
    }
    fn id(&mut self) -> Option<usize> {
        let id = self.next_id;
        self.next_id = id.checked_add(1)?;
        Some(id)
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

// Enumerate each maximum index alignment once, not each equivalent path
// through the dynamic programming table. Skipping a line is possible only
// while the remaining suffix can still attain the required LCS length.
fn alignments(
    old: &[&[u8]],
    new: &[&[u8]],
    budget: &mut Budget,
) -> Option<Vec<Vec<(usize, usize)>>> {
    if old.len() > MAX_LINES || new.len() > MAX_LINES {
        return None;
    }
    let width = new.len().checked_add(1)?;
    let cells = old.len().checked_add(1)?.checked_mul(width)?;
    if cells > MAX_ALIGNMENT_CELLS {
        return None;
    }
    let mut dp = vec![0u32; cells];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            dp[i * width + j] = if old[i] == new[j] {
                1 + dp[(i + 1) * width + j + 1]
            } else {
                dp[(i + 1) * width + j].max(dp[i * width + j + 1])
            };
        }
    }
    fn walk(
        old: &[&[u8]],
        new: &[&[u8]],
        dp: &[u32],
        width: usize,
        i: usize,
        j: usize,
        path: &mut Vec<(usize, usize)>,
        out: &mut Vec<Vec<(usize, usize)>>,
        budget: &mut Budget,
    ) -> Option<()> {
        let remaining = dp[i * width + j];
        if remaining == 0 {
            budget.take()?;
            out.push(path.clone());
            return Some(());
        }
        let mut a = i;
        while a < old.len() && dp[a * width + j] == remaining {
            let mut b = j;
            while b < new.len() && dp[a * width + b] == remaining {
                if old[a] == new[b] && dp[(a + 1) * width + b + 1] + 1 == remaining {
                    path.push((a, b));
                    walk(old, new, dp, width, a + 1, b + 1, path, out, budget)?;
                    path.pop();
                }
                b += 1;
            }
            a += 1;
        }
        Some(())
    }
    let mut out = Vec::new();
    walk(
        old,
        new,
        &dp,
        width,
        0,
        0,
        &mut Vec::new(),
        &mut out,
        budget,
    )?;
    Some(out)
}

// An alignment describes a sequence of source-relative hunks. Their sources
// are the canonical intermediate files, not a selected target placement.
fn hunks<'a>(
    source: &[Line<'a>],
    new: &[&'a [u8]],
    alignment: &[(usize, usize)],
    author: Author,
    budget: &mut Budget,
) -> Option<Vec<Hunk<'a>>> {
    let mut canonical = source.to_vec();
    let mut result = Vec::new();
    let (mut old_at, mut new_at, mut cursor) = (0, 0, 0);
    for (old_match, new_match) in alignment
        .iter()
        .copied()
        .chain(std::iter::once((source.len(), new.len())))
    {
        if old_at != old_match || new_at != new_match {
            let end = cursor + old_match - old_at;
            let mut replacement = Vec::new();
            for text in &new[new_at..new_match] {
                replacement.push(Line {
                    text: *text,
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
            canonical.splice(cursor..end, replacement);
            cursor += new_match - new_at;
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
    target: &[Line<'_>],
    source: &[Line<'_>],
    pattern: &[&[u8]],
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
        if !positions.is_empty() && at > start && has_origin(source, target[at - 1].id) {
            break;
        }
        if target[at].text == pattern[positions.len()] {
            // Also count partial embeddings, including dead-end searches.
            budget.take()?;
            positions.push(at);
            embeddings(target, source, pattern, positions, out, budget)?;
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

fn placements<'a>(
    state: &State<'a>,
    hunk: &Hunk<'a>,
    budget: &mut Budget,
) -> Option<Vec<State<'a>>> {
    let before = hunk.start.checked_sub(1);
    let after = (hunk.end < hunk.source.len()).then_some(hunk.end);
    let mut pattern = Vec::new();
    if let Some(i) = before {
        pattern.push(hunk.source[i].text);
    }
    pattern.extend(hunk.source[hunk.start..hunk.end].iter().map(|l| l.text));
    if let Some(i) = after {
        pattern.push(hunk.source[i].text);
    }
    let mut maps = Vec::new();
    embeddings(
        &state.lines,
        &hunk.source,
        &pattern,
        &mut Vec::new(),
        &mut maps,
        budget,
    )?;
    let mut results = Vec::new();
    for map in maps {
        let count = hunk.end - hunk.start;
        let offset = usize::from(before.is_some());
        let old = &map[offset..offset + count];
        let protected = old.iter().any(|&i| state.lines[i].protected);
        let unprotected = old.iter().any(|&i| !state.lines[i].protected);
        if hunk.author == Author::Member && protected {
            return None;
        }
        let mut replacement = hunk.replacement.clone();
        if hunk.author == Author::Reference {
            for line in &mut replacement {
                line.protected = protected;
            }
        }
        let erased = hunk.author == Author::Reference
            && protected
            && (unprotected || replacement.is_empty());
        let removed: Vec<_> = old.iter().map(|&i| state.lines[i].id).collect();
        let mut outputs: Vec<(Vec<Line<'a>>, Option<Tombstone<'a>>)> = Vec::new();
        if count == 0 {
            let low = before.map_or(0, |_| map[0] + 1);
            let high = after.map_or(state.lines.len(), |_| *map.last().unwrap());
            for at in low..=high {
                let edge = if before.is_none() {
                    &state.lines[at..high]
                } else if after.is_none() {
                    &state.lines[low..at]
                } else {
                    &state.lines[at..at]
                };
                if edge.iter().any(|line| has_origin(&hunk.source, line.id)) {
                    continue;
                }
                budget.take()?;
                let mut output = state.lines.clone();
                output.splice(at..at, replacement.clone());
                let tomb = (hunk.author == Author::Fix).then(|| Tombstone {
                    before: at.checked_sub(1).map(|i| state.lines[i].id),
                    after: state.lines.get(at).map(|l| l.id),
                    deleted: Vec::new(),
                    allowed: Vec::new(),
                    reference_only: true,
                });
                outputs.push((output, tomb));
            }
        } else {
            let first = old[0];
            let last = old[count - 1];
            let middle: Vec<_> = (first..=last)
                .filter(|i| !old.contains(i))
                .map(|i| state.lines[i].clone())
                .collect();
            let tomb = (hunk.author == Author::Fix).then(|| Tombstone {
                before: first.checked_sub(1).map(|i| state.lines[i].id),
                after: state.lines.get(last + 1).map(|l| l.id),
                deleted: old.iter().map(|&i| state.lines[i].text).collect(),
                allowed: Vec::new(),
                reference_only: false,
            });
            let slots = if replacement.is_empty() {
                1
            } else {
                middle.len() + 1
            };
            for slot in 0..slots {
                budget.take()?;
                let mut output = state.lines[..first].to_vec();
                output.extend_from_slice(&middle[..slot]);
                output.extend_from_slice(&replacement);
                output.extend_from_slice(&middle[slot..]);
                output.extend_from_slice(&state.lines[last + 1..]);
                outputs.push((output, tomb.clone()));
            }
        }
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
                            *anchor = Some(replacement[0].id);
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
            let patch = hunks(&state.lines, &dest, &alignment, author, budget)?;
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
}

impl<'a, 'b> Walk<'a, 'b> {
    fn visit(&mut self, state: State<'a>, mask: u32) -> Option<()> {
        self.budget.take()?;
        let full = (1u32 << self.steps.len()) - 1;
        if mask == full {
            return equal(&state.lines, self.held).then_some(());
        }
        let mut visited = false;
        for index in 0..self.steps.len() {
            let bit = 1u32 << index;
            if mask & bit != 0 || self.after[index] & !mask != 0 {
                continue;
            }
            visited = true;
            let steps = self.steps;
            let member_base = lines(&steps[index].0);
            let target = lines(&steps[index].1);
            // The caller proves that each member base has the baseline's
            // line origins. Equal bytes alone are not such a proof.
            let source = self.base.to_vec();
            for alignment in alignments(&member_base, &target, self.budget)? {
                let patch = hunks(&source, &target, &alignment, Author::Member, self.budget)?;
                for next in apply(vec![state.clone()], &patch, true, self.budget)? {
                    self.visit(next, mask | bit)?;
                }
            }
        }
        visited.then_some(())
    }
}

pub(super) fn prove<'a>(
    (baseline, adopted, reference, held): (&'a [u8], &'a [u8], &'a [u8], &'a [u8]),
    (steps, after): (&'a [(Vec<u8>, Vec<u8>)], &'a [u32]),
    origins_certified: bool,
) -> bool {
    fn run<'a>(
        baseline: &'a [u8],
        adopted: &'a [u8],
        reference: &'a [u8],
        held: &'a [u8],
        steps: &'a [(Vec<u8>, Vec<u8>)],
        after: &'a [u32],
        origins_certified: bool,
    ) -> Option<()> {
        if !origins_certified || steps.iter().any(|(base, _)| base.as_slice() != baseline) {
            return None;
        }
        if steps.is_empty() || steps.len() >= 32 || steps.len() != after.len() {
            return None;
        }
        let valid_mask = (1u32 << steps.len()) - 1;
        if after.iter().any(|mask| mask & !valid_mask != 0) {
            return None;
        }
        let mut budget = Budget {
            used: 0,
            next_id: 0,
        };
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
        let mut fixed = prelude(vec![initial], adopted, Author::Fix, &mut budget)?;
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
        let references = prelude(fixed, reference, Author::Reference, &mut budget)?;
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
                budget: &mut budget,
            }
            .visit(state, 0)?;
        }
        Some(())
    }
    run(
        baseline,
        adopted,
        reference,
        held,
        steps,
        after,
        origins_certified,
    )
    .is_some()
}
