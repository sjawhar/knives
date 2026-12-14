#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "fixture construction and assertions belong to the test"
)]

use std::collections::BTreeSet;

// A line's identity is assigned by the change which introduced it. Matching
// is by value, never by identity: identities only tell us which intervening
// lines were inserted after the hunk's source, and whether a member removes a
// line protected by the fix. Every fixture line is newline-terminated.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum Origin {
    Baseline(usize),
    Fix(usize),
    Reference(usize),
    Member(usize, usize),
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Line {
    text: &'static str,
    origin: Origin,
    protected: bool,
}

type File = Vec<Line>;
type Text = Vec<&'static str>;

#[derive(Clone, Copy, Debug)]
enum Author {
    Fix,
    Reference,
    Member(usize),
}

impl Author {
    fn origin(self, index: usize) -> Origin {
        match self {
            Self::Fix => Origin::Fix(index),
            Self::Reference => Origin::Reference(index),
            Self::Member(member) => Origin::Member(member, index),
        }
    }
}

fn baseline(text: &[&'static str]) -> File {
    text.iter()
        .enumerate()
        .map(|(i, line)| Line {
            text: line,
            origin: Origin::Baseline(i),
            protected: false,
        })
        .collect()
}

fn text(file: &[Line]) -> Text {
    file.iter().map(|line| line.text).collect()
}

fn bytes(lines: &[&str]) -> Vec<u8> {
    lines.concat().into_bytes()
}

#[derive(Clone, Debug)]
struct Hunk {
    // The whole source establishes which target origins are earlier insertions.
    // The actual context is its one immediately adjacent line on either side.
    source: File,
    start: usize,
    end: usize,
    new: File,
    author: Author,
}

#[derive(Clone, Debug)]
struct Change {
    base: File,
    tip: File,
    hunks: Vec<Hunk>,
}

// Each operation is indexed in the file after the preceding operation. This
// explicitly specifies the patch; it does not ask the production diff to infer
// one from the two endpoints.
fn change(base: File, author: Author, operations: &[(usize, usize, Text)]) -> Change {
    let mut tip = base.clone();
    let mut hunks = Vec::new();
    let mut serial = 0;
    for (start, end, replacement) in operations {
        let inherits = matches!(author, Author::Reference)
            && tip[*start..*end].iter().any(|line| line.protected);
        let new: File = replacement
            .iter()
            .map(|line| {
                let result = Line {
                    text: line,
                    origin: author.origin(serial),
                    protected: matches!(author, Author::Fix) || inherits,
                };
                serial += 1;
                result
            })
            .collect();
        hunks.push(Hunk {
            source: tip.clone(),
            start: *start,
            end: *end,
            new: new.clone(),
            author,
        });
        tip.splice(*start..*end, new);
    }
    Change { base, tip, hunks }
}

#[derive(Clone, Debug)]
struct Tombstone {
    before: Option<Origin>,
    after: Option<Origin>,
    deleted: Text,
    allowed: Text,
    reference_only: bool,
}

#[derive(Clone, Debug)]
struct State {
    file: File,
    tombstones: Vec<Tombstone>,
    uncertain: bool,
    erased_protection: bool,
}

impl State {
    fn new(file: File) -> Self {
        Self {
            file,
            tombstones: Vec::new(),
            uncertain: false,
            erased_protection: false,
        }
    }
}

#[derive(Debug)]
struct Placement {
    output: File,
    removes_protected: bool,
    reference_erases_protection: bool,
    removed_origins: Vec<Origin>,
    replacement_origins: Vec<Origin>,
    tombstone: Option<Tombstone>,
}

// Exceeding either the per-hunk or total-case limit leaves the proof unproven.
const ORACLE_PLACEMENT_LIMIT: usize = 4096;

// Enumerate embeddings of the hunk's context and removed lines. Between two
// matched lines only an origin absent from this hunk's source may be skipped.
// An inserted duplicate is still eligible to MATCH; filtering it out would
// miss exactly the ambiguity these tests are intended to expose.
fn embeddings(
    (target, pattern, source_origins): (&[Line], &[&str], &BTreeSet<Origin>),
    positions: &mut Vec<usize>,
    out: &mut Vec<Vec<usize>>,
) {
    if out.len() > ORACLE_PLACEMENT_LIMIT {
        return;
    }
    if positions.len() == pattern.len() {
        out.push(positions.clone());
        return;
    }
    let start = positions.last().map_or(0, |at| at + 1);
    for at in start..target.len() {
        if !positions.is_empty() && at > start && source_origins.contains(&target[at - 1].origin) {
            break;
        }
        if target[at].text == pattern[positions.len()] {
            positions.push(at);
            embeddings((target, pattern, source_origins), positions, out);
            positions.pop();
        }
    }
}

fn placement_mappings(
    target: &[Line],
    hunk: &Hunk,
    source_origins: &BTreeSet<Origin>,
    (before, after): (Option<usize>, Option<usize>),
) -> Vec<Vec<usize>> {
    let mut pattern = Vec::new();
    if let Some(i) = before {
        pattern.push(hunk.source[i].text);
    }
    pattern.extend(
        hunk.source[hunk.start..hunk.end]
            .iter()
            .map(|line| line.text),
    );
    if let Some(i) = after {
        pattern.push(hunk.source[i].text);
    }
    let mut mappings = Vec::new();
    embeddings(
        (target, &pattern, source_origins),
        &mut Vec::new(),
        &mut mappings,
    );
    mappings
}

fn placement_replacement(
    hunk: &Hunk,
    target: &[Line],
    old_positions: &[usize],
) -> (File, bool, bool) {
    let removed_protected = old_positions.iter().any(|at| target[*at].protected);
    let removed_unprotected = old_positions.iter().any(|at| !target[*at].protected);
    let mut replacement = hunk.new.clone();
    if matches!(hunk.author, Author::Reference) {
        for line in &mut replacement {
            line.protected = removed_protected;
        }
    }
    // A mixed replacement does not establish which new lines refine the
    // fix and which replace unrelated content. Keep that case unproven.
    let reference_erases_protection = matches!(hunk.author, Author::Reference)
        && removed_protected
        && (replacement.is_empty() || removed_unprotected);
    (replacement, removed_protected, reference_erases_protection)
}
fn placements(target: &[Line], hunk: &Hunk) -> (Vec<Placement>, bool) {
    let source_origins: BTreeSet<_> = hunk.source.iter().map(|line| line.origin).collect();
    let before = hunk.start.checked_sub(1);
    let after = (hunk.end < hunk.source.len()).then_some(hunk.end);
    let mappings = placement_mappings(target, hunk, &source_origins, (before, after));
    if mappings.len() > ORACLE_PLACEMENT_LIMIT {
        return (Vec::new(), true);
    }
    let mut result = Vec::new();
    for positions in mappings {
        let old_count = hunk.end - hunk.start;
        let old_offset = usize::from(before.is_some());
        let old_positions = &positions[old_offset..old_offset + old_count];
        let (replacement, removed_protected, reference_erases_protection) =
            placement_replacement(hunk, target, old_positions);
        let removed_origins: Vec<_> = old_positions.iter().map(|at| target[*at].origin).collect();
        let replacement_origins: Vec<_> = replacement.iter().map(|line| line.origin).collect();
        if old_count == 0 {
            // Each gap between mapped anchors is a distinct insertion placement.
            let low = before.map_or(0, |_| positions[0] + 1);
            let high = after.map_or(target.len(), |_| *positions.last().expect("after context"));
            for gap in low..=high {
                // With a missing edge anchor, lines between the chosen gap and
                // the present anchor still have to be earlier insertions.
                let edge_skip = if before.is_none() {
                    &target[gap..high]
                } else if after.is_none() {
                    &target[low..gap]
                } else {
                    &target[gap..gap]
                };
                if edge_skip
                    .iter()
                    .any(|line| source_origins.contains(&line.origin))
                {
                    continue;
                }
                let mut output = target[..gap].to_vec();
                output.extend(replacement.iter().cloned());
                output.extend_from_slice(&target[gap..]);
                result.push(Placement {
                    output,
                    removes_protected: false,
                    reference_erases_protection,
                    removed_origins: removed_origins.clone(),
                    replacement_origins: replacement_origins.clone(),
                    tombstone: matches!(hunk.author, Author::Fix).then(|| Tombstone {
                        before: gap.checked_sub(1).map(|at| target[at].origin),
                        after: target.get(gap).map(|line| line.origin),
                        deleted: Vec::new(),
                        allowed: Vec::new(),
                        reference_only: true,
                    }),
                });
                if result.len() > ORACLE_PLACEMENT_LIMIT {
                    return (Vec::new(), true);
                }
            }
        } else {
            let first = old_positions[0];
            let last = *old_positions.last().expect("nonempty old hunk");
            let tombstone = if matches!(hunk.author, Author::Fix) {
                Some(Tombstone {
                    before: first.checked_sub(1).map(|at| target[at].origin),
                    after: target.get(last + 1).map(|line| line.origin),
                    deleted: old_positions.iter().map(|at| target[*at].text).collect(),
                    allowed: Vec::new(),
                    reference_only: false,
                })
            } else {
                None
            };
            let intervening: File = target[first..=last]
                .iter()
                .enumerate()
                .filter(|(offset, _)| !old_positions.contains(&(first + offset)))
                .map(|(_, line)| line.clone())
                .collect();
            // A replacement may be on either side of any intervening inserted
            // line. Deletion has no insertion point to distinguish.
            let slots = if replacement.is_empty() {
                1
            } else {
                intervening.len() + 1
            };
            for slot in 0..slots {
                let mut output = target[..first].to_vec();
                output.extend_from_slice(&intervening[..slot]);
                output.extend(replacement.iter().cloned());
                output.extend_from_slice(&intervening[slot..]);
                output.extend_from_slice(&target[last + 1..]);
                result.push(Placement {
                    output,
                    removes_protected: removed_protected,
                    reference_erases_protection,
                    removed_origins: removed_origins.clone(),
                    replacement_origins: replacement_origins.clone(),
                    tombstone: tombstone.clone(),
                });
                if result.len() > ORACLE_PLACEMENT_LIMIT {
                    return (Vec::new(), true);
                }
            }
        }
    }
    (result, false)
}

#[derive(Debug, Default)]
struct Evidence {
    valid: bool,
    missing: usize,
    ambiguous: usize,
    member_ambiguous: usize,
    protected_edits: usize,
    erased_protection: usize,
    restored_tombstones: usize,
    uncertain_tombstones: usize,
    over_bound: usize,
    placements: usize,
}

impl Evidence {
    fn new() -> Self {
        Self {
            valid: true,
            ..Self::default()
        }
    }
}

// Return None when a tombstone's original gap no longer has identifiable
// anchors. Such a branch is unproven, not evidence that the fix survived.
fn tombstone_gap<'a>(state: &'a State, tombstone: &Tombstone) -> Option<&'a [Line]> {
    let locate = |origin| state.file.iter().position(|line| line.origin == origin);
    let start = match tombstone.before {
        Some(origin) => locate(origin)? + 1,
        None => 0,
    };
    let end = match tombstone.after {
        Some(origin) => locate(origin)?,
        None => state.file.len(),
    };
    state.file.get(start..end)
}

fn tombstone_restored(state: &State, tombstone: &Tombstone) -> Option<bool> {
    let gap = tombstone_gap(state, tombstone)?;
    let mut allowed = tombstone.allowed.iter();
    for line in gap
        .iter()
        .filter(|line| tombstone.deleted.contains(&line.text))
    {
        if !allowed.any(|old| *old == line.text) {
            return Some(true);
        }
    }
    Some(false)
}

fn apply(
    states: Vec<State>,
    hunks: &[Hunk],
    member_target: bool,
    evidence: &mut Evidence,
) -> Vec<State> {
    let mut states = states;
    for hunk in hunks {
        let mut next = Vec::new();
        for state in states {
            let (found, exceeded) = placements(&state.file, hunk);
            if exceeded || evidence.placements + found.len() > ORACLE_PLACEMENT_LIMIT {
                evidence.valid = false;
                evidence.over_bound += 1;
                return Vec::new();
            }
            evidence.placements += found.len();
            if found.is_empty() {
                // An incomplete prelude cannot be a history of the observed
                // A or R. A missing member placement, however, fails an order.
                if member_target {
                    evidence.valid = false;
                    evidence.missing += 1;
                }
            } else if found.len() > 1 {
                evidence.ambiguous += 1;
                if member_target {
                    evidence.member_ambiguous += 1;
                }
            }
            for placement in found {
                let mut next_state = state.clone();
                if member_target && placement.removes_protected {
                    evidence.valid = false;
                    evidence.protected_edits += 1;
                }
                next_state.erased_protection |= placement.reference_erases_protection;
                for tombstone in &mut next_state.tombstones {
                    for anchor in [&mut tombstone.before, &mut tombstone.after] {
                        if anchor.is_some_and(|id| placement.removed_origins.contains(&id)) {
                            if placement.removed_origins.len() == 1
                                && placement.replacement_origins.len() == 1
                            {
                                *anchor = Some(placement.replacement_origins[0]);
                            } else {
                                next_state.uncertain = true;
                            }
                        }
                    }
                }
                if let Some(tombstone) = placement.tombstone {
                    next_state.tombstones.push(tombstone);
                }
                next_state.file = placement.output;
                if member_target {
                    for tombstone in &next_state.tombstones {
                        match tombstone_restored(&next_state, tombstone) {
                            Some(true) => {
                                evidence.valid = false;
                                evidence.restored_tombstones += 1;
                            }
                            None => {
                                next_state.uncertain = true;
                            }
                            Some(false) => {}
                        }
                    }
                    if next_state.uncertain {
                        evidence.valid = false;
                        evidence.uncertain_tombstones += 1;
                    }
                }
                next.push(next_state);
            }
        }
        states = next;
    }
    states
}

#[derive(Debug)]
struct Case {
    name: &'static str,
    fix: Change,
    reference: Change,
    members: Vec<Change>,
    after: Vec<u32>,
    candidates: Vec<Text>,
}

struct Fixture {
    name: &'static str,
    fix: Change,
    reference: Change,
}

fn fixture(
    Fixture {
        name,
        fix,
        reference,
    }: Fixture,
    members: Vec<Change>,
    after: Vec<u32>,
    candidates: Vec<Text>,
) -> Case {
    assert_eq!(text(&fix.tip), text(&reference.base));
    assert_eq!(members.len(), after.len());
    Case {
        name,
        fix,
        reference,
        members,
        after,
        candidates,
    }
}

/// Outside the live reader's domain: `adopted_fixes` ends a file's hold
/// when its recorded reference no longer holds the fix
/// (`src/commands/release.rs:6398-6405,6595-6625`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InactiveFix {
    ExactReversion,
    MissingIntroducedLine,
}

fn inactive_fix(case: &Case) -> Option<InactiveFix> {
    let baseline = text(&case.fix.base);
    let adopted = text(&case.fix.tip);
    let reference = text(&case.reference.tip);
    if adopted != baseline && reference == baseline {
        return Some(InactiveFix::ExactReversion);
    }
    if case
        .fix
        .hunks
        .iter()
        .flat_map(|hunk| &hunk.new)
        .any(|line| {
            adopted.contains(&line.text)
                && !baseline.contains(&line.text)
                && !reference.contains(&line.text)
        })
    {
        return Some(InactiveFix::MissingIntroducedLine);
    }
    None
}

// Never merge identical states: different embeddings must remain distinct.
fn orders(
    case: &Case,
    applied: u32,
    state: State,
    (evidence, results): (&mut Evidence, &mut Vec<State>),
) {
    if applied == (1u32 << case.members.len()) - 1 {
        results.push(state);
        return;
    }
    let mut visited = false;
    for (index, member) in case.members.iter().enumerate() {
        let bit = 1u32 << index;
        if applied & bit != 0 || case.after[index] & !applied != 0 {
            continue;
        }
        visited = true;
        for next in apply(vec![state.clone()], &member.hunks, true, evidence) {
            orders(case, applied | bit, next, (evidence, results));
        }
    }
    if !visited {
        evidence.valid = false;
    }
}

struct Oracle {
    unique: Option<Text>,
    outcomes: BTreeSet<Text>,
    evidence: Evidence,
}

fn oracle(case: &Case) -> Oracle {
    let mut evidence = Evidence::new();
    let mut fixed = apply(
        vec![State::new(case.fix.base.clone())],
        &case.fix.hunks,
        false,
        &mut evidence,
    );
    fixed.retain(|state| text(&state.file) == text(&case.fix.tip));
    for state in &mut fixed {
        let allowed: Vec<Option<Text>> = state
            .tombstones
            .iter()
            .map(|tombstone| {
                Some(
                    tombstone_gap(state, tombstone)?
                        .iter()
                        .filter(|line| tombstone.deleted.contains(&line.text))
                        .map(|line| line.text)
                        .collect(),
                )
            })
            .collect();
        for (tombstone, allowed) in state.tombstones.iter_mut().zip(allowed) {
            if let Some(allowed) = allowed {
                tombstone.allowed = allowed;
            } else {
                state.uncertain = true;
            }
        }
    }
    if fixed.is_empty() {
        evidence.valid = false;
        evidence.missing += 1;
    }
    let mut references = apply(fixed, &case.reference.hunks, false, &mut evidence);
    references.retain(|state| text(&state.file) == text(&case.reference.tip));
    if references.is_empty() {
        evidence.valid = false;
        evidence.missing += 1;
    }
    let mut results = Vec::new();
    for mut reference in references {
        if reference.erased_protection {
            evidence.valid = false;
            evidence.erased_protection += 1;
        }
        // If the recorded reference already contains the deleted sequence
        // in the original gap, whether it intentionally superseded the
        // deletion is not established by this model.
        if reference
            .tombstones
            .iter()
            .any(|tombstone| tombstone_restored(&reference, tombstone) != Some(false))
        {
            evidence.valid = false;
            evidence.uncertain_tombstones += 1;
        }
        if reference.uncertain {
            evidence.valid = false;
            evidence.uncertain_tombstones += 1;
        }
        reference
            .tombstones
            .retain(|tombstone| !tombstone.reference_only);
        orders(case, 0, reference, (&mut evidence, &mut results));
    }
    let outcomes: BTreeSet<_> = results.iter().map(|state| text(&state.file)).collect();
    let unique = if evidence.valid && !results.is_empty() && outcomes.len() == 1 {
        outcomes.iter().next().cloned()
    } else {
        None
    };
    Oracle {
        unique,
        outcomes,
        evidence,
    }
}

// Also provide candidate cut bytes generated by matching only removed lines.
// This deliberately over-approximates placements and never decides the proof.
fn candidate_orders(case: &Case, applied: u32, state: Text, results: &mut BTreeSet<Text>) {
    if applied == (1u32 << case.members.len()) - 1 {
        results.insert(state);
        return;
    }
    for (index, member) in case.members.iter().enumerate() {
        let bit = 1u32 << index;
        if applied & bit != 0 || case.after[index] & !applied != 0 {
            continue;
        }
        let mut states = vec![state.clone()];
        for hunk in &member.hunks {
            let old: Text = hunk.source[hunk.start..hunk.end]
                .iter()
                .map(|line| line.text)
                .collect();
            let new = text(&hunk.new);
            let mut next = Vec::new();
            for current in states {
                if old.len() > current.len() {
                    continue;
                }
                for start in 0..=current.len() - old.len() {
                    if current[start..start + old.len()] != old {
                        continue;
                    }
                    let mut output = current[..start].to_vec();
                    output.extend_from_slice(&new);
                    output.extend_from_slice(&current[start + old.len()..]);
                    next.push(output);
                }
            }
            states = next;
        }
        for next in states {
            candidate_orders(case, applied | bit, next, results);
        }
    }
}

// Reachability probe only: model the ordinary file merge used by OrderWalk,
// separately from the placement oracle. A complete clean order bypasses the
// supplemental reader, so it is not a counterexample to that path.
fn clean_order_exists(
    case: &Case,
    applied: u32,
    current: &[u8],
    options: &jj_lib::tree_merge::MergeOptions,
) -> bool {
    if applied == (1u32 << case.members.len()) - 1 {
        return true;
    }
    for (index, member) in case.members.iter().enumerate() {
        let bit = 1u32 << index;
        if applied & bit != 0 || case.after[index] & !applied != 0 {
            continue;
        }
        let base = bytes(&text(&member.base));
        let tip = bytes(&text(&member.tip));
        let next = if current == base.as_slice() {
            Some(tip)
        } else if current == tip.as_slice() || base == tip {
            Some(current.to_vec())
        } else {
            let merge = super::Merge::from_vec(vec![current, base.as_slice(), tip.as_slice()]);
            match super::merge_hunks(&merge, options) {
                super::MergeResult::Resolved(result) => Some(result.to_vec()),
                super::MergeResult::Conflict(_) => None,
            }
        };
        if let Some(next) = next
            && clean_order_exists(case, applied | bit, &next, options)
        {
            return true;
        }
    }
    false
}

fn fixed_rows() -> Vec<Case> {
    let mut rows = Vec::new();
    let base = baseline(&["x\n", "y\n"]);
    let fix = change(base.clone(), Author::Fix, &[(0, 0, vec!["x\n"])]);
    rows.push(fixture(
        Fixture {
            name: "internal duplicate",
            fix: fix.clone(),
            reference: change(fix.tip, Author::Reference, &[]),
        },
        vec![change(base, Author::Member(0), &[(0, 2, vec!["z\n"])])],
        vec![0],
        vec![vec!["x\n", "z\n"]],
    ));

    let base = baseline(&["a\n", "x\n", "b\n", "s0\n", "s1\n", "anchor\n", "end\n"]);
    let fix = change(
        base.clone(),
        Author::Fix,
        &[(0, 0, vec!["a\n", "x\n", "b\n"]), (8, 8, vec!["fix\n"])],
    );
    let member = change(
        base,
        Author::Member(0),
        &[(1, 2, vec!["y\n"]), (5, 6, vec![])],
    );
    rows.push(fixture(
        Fixture {
            name: "duplicate block outside conflict",
            fix: fix.clone(),
            reference: change(fix.tip, Author::Reference, &[]),
        },
        vec![member],
        vec![0],
        vec![
            vec![
                "a\n", "y\n", "b\n", "a\n", "x\n", "b\n", "s0\n", "s1\n", "fix\n", "end\n",
            ],
            vec![
                "a\n", "x\n", "b\n", "a\n", "y\n", "b\n", "s0\n", "s1\n", "fix\n", "end\n",
            ],
        ],
    ));

    let base = baseline(&["a\n", "b\n"]);
    let fix = change(base.clone(), Author::Fix, &[(1, 2, vec!["B\n"])]);
    rows.push(fixture(
        Fixture {
            name: "adjacent replacement",
            fix: fix.clone(),
            reference: change(fix.tip, Author::Reference, &[]),
        },
        vec![change(base, Author::Member(0), &[(0, 1, vec![])])],
        vec![0],
        vec![vec!["B\n"]],
    ));

    let base = baseline(&["old\n", "s0\n", "s1\n", "anchor\n", "end\n"]);
    let fix = change(
        base.clone(),
        Author::Fix,
        &[(0, 1, vec!["new\n"]), (3, 3, vec!["fix\n"])],
    );
    let lower = change(
        base,
        Author::Member(0),
        &[(0, 1, vec!["new\n"]), (3, 4, vec![])],
    );
    let upper = change(
        lower.tip.clone(),
        Author::Member(1),
        &[(0, 1, vec!["old\n"])],
    );
    rows.push(fixture(
        Fixture {
            name: "stacked reversion",
            fix: fix.clone(),
            reference: change(fix.tip, Author::Reference, &[]),
        },
        vec![lower, upper],
        vec![0, 1],
        vec![vec!["old\n", "s0\n", "s1\n", "fix\n", "end\n"]],
    ));

    let base = baseline(&["a\n", "x\n", "x\n", "b\n"]);
    let fix = change(base.clone(), Author::Fix, &[(2, 2, vec!["fix\n"])]);
    rows.push(fixture(
        Fixture {
            name: "repeated deletion",
            fix: fix.clone(),
            reference: change(fix.tip, Author::Reference, &[]),
        },
        vec![change(base, Author::Member(0), &[(1, 2, vec![])])],
        vec![0],
        vec![
            vec!["a\n", "fix\n", "x\n", "b\n"],
            vec!["a\n", "x\n", "fix\n", "b\n"],
        ],
    ));
    rows.extend(fixed_insertion_rows());
    rows.extend(fixed_reference_rows());
    rows
}

fn fixed_insertion_rows() -> Vec<Case> {
    let mut rows = Vec::new();

    // Positive control: the inserted fix is immediately before the line the
    // member deletes. The member's left context survives across that insertion.
    let base = baseline(&["a\n", "b\n", "c\n", "d\n"]);
    let fix = change(base.clone(), Author::Fix, &[(1, 1, vec!["fix\n"])]);
    rows.push(fixture(
        Fixture {
            name: "adjacent insertion positive",
            fix: fix.clone(),
            reference: change(fix.tip, Author::Reference, &[]),
        },
        vec![change(base, Author::Member(0), &[(1, 2, vec![])])],
        vec![0],
        vec![vec!["a\n", "fix\n", "c\n", "d\n"]],
    ));

    let base = baseline(&["a\n", "b\n", "c\n", "d\n", "e\n"]);
    let fix = change(base.clone(), Author::Fix, &[(5, 5, vec!["fix\n"])]);
    rows.push(fixture(
        Fixture {
            name: "separated positive",
            fix: fix.clone(),
            reference: change(fix.tip, Author::Reference, &[]),
        },
        vec![change(base, Author::Member(0), &[(1, 2, vec!["x\n"])])],
        vec![0],
        vec![vec!["a\n", "x\n", "c\n", "d\n", "e\n", "fix\n"]],
    ));

    // Both matches of the member's left context produce the same bytes.
    let base = baseline(&["a\n", "b\n"]);
    let fix = change(base.clone(), Author::Fix, &[(1, 1, vec!["a\n"])]);
    rows.push(fixture(
        Fixture {
            name: "coincident placements control",
            fix: fix.clone(),
            reference: change(fix.tip, Author::Reference, &[]),
        },
        vec![change(base, Author::Member(0), &[(1, 2, vec!["c\n"])])],
        vec![0],
        vec![vec!["a\n", "a\n", "c\n"]],
    ));

    // Two members can insert in either order at the same gap.
    let base = baseline(&["a\n", "b\n"]);
    let fix = change(base.clone(), Author::Fix, &[(2, 2, vec!["fix\n"])]);
    rows.push(fixture(
        Fixture {
            name: "divergent placements control",
            fix: fix.clone(),
            reference: change(fix.tip, Author::Reference, &[]),
        },
        vec![
            change(base.clone(), Author::Member(0), &[(1, 1, vec!["x\n"])]),
            change(base, Author::Member(1), &[(1, 1, vec!["y\n"])]),
        ],
        vec![0, 0],
        vec![],
    ));

    // One member insertion can occupy every gap among an earlier insertion.
    let base = baseline(&["head\n", "anchor\n"]);
    let fix = change(base.clone(), Author::Fix, &[(1, 1, vec!["x\n", "y\n"])]);
    let member = change(base, Author::Member(0), &[(1, 1, vec!["u\n", "v\n"])]);
    rows.push(fixture(
        Fixture {
            name: "one insertion has three results",
            fix: fix.clone(),
            reference: change(fix.tip, Author::Reference, &[]),
        },
        vec![member],
        vec![0],
        vec![vec!["head\n", "x\n", "y\n", "u\n", "v\n", "anchor\n"]],
    ));

    // Two different insertion gaps can still give exactly the same bytes.
    let base = baseline(&["head\n", "anchor\n"]);
    let fix = change(base.clone(), Author::Fix, &[(1, 1, vec!["x\n"])]);
    let member = change(base, Author::Member(0), &[(1, 1, vec!["x\n"])]);
    rows.push(fixture(
        Fixture {
            name: "two gaps one result",
            fix: fix.clone(),
            reference: change(fix.tip, Author::Reference, &[]),
        },
        vec![member],
        vec![0],
        vec![vec!["head\n", "x\n", "x\n", "anchor\n"]],
    ));
    rows
}

fn fixed_reference_rows() -> Vec<Case> {
    let mut rows = Vec::new();

    // Only reference placements which reconstruct the recorded R are legal.
    let base = baseline(&["b\n", "a\n", "a\n"]);
    let fix = change(base.clone(), Author::Fix, &[(3, 3, vec!["a\n"])]);
    let reference = change(fix.tip.clone(), Author::Reference, &[(3, 4, vec!["b\n"])]);
    rows.push(fixture(
        Fixture {
            name: "observed reference filter control",
            fix,
            reference,
        },
        vec![change(base, Author::Member(0), &[(0, 1, vec![])])],
        vec![0],
        vec![vec!["a\n", "a\n", "b\n"]],
    ));

    // A member must not restore the line a pure-deletion fix removed.
    let base = baseline(&["a\n", "b\n", "c\n"]);
    let fix = change(base, Author::Fix, &[(1, 2, vec![])]);
    let member = change(fix.tip.clone(), Author::Member(0), &[(1, 1, vec!["b\n"])]);
    rows.push(fixture(
        Fixture {
            name: "deletion tombstone control",
            fix: fix.clone(),
            reference: change(fix.tip, Author::Reference, &[]),
        },
        vec![member],
        vec![0],
        vec![vec!["a\n", "b\n", "c\n"]],
    ));

    // Restoring only one line of a multi-line deletion still loses part of the
    // hand fix.
    let base = baseline(&["p\n", "a\n", "b\n", "q\n"]);
    let fix = change(base, Author::Fix, &[(1, 3, vec![])]);
    let member = change(fix.tip.clone(), Author::Member(0), &[(1, 1, vec!["a\n"])]);
    rows.push(fixture(
        Fixture {
            name: "partial deletion tombstone control",
            fix: fix.clone(),
            reference: change(fix.tip, Author::Reference, &[]),
        },
        vec![member],
        vec![0],
        vec![vec!["p\n", "a\n", "q\n"]],
    ));

    let base = baseline(&["a\n", "b\n", "c\n", "d\n", "e\n", "f\n", "g\n", "h\n"]);
    let fix = change(base.clone(), Author::Fix, &[(8, 8, vec!["fix\n"])]);
    let reference = change(fix.tip.clone(), Author::Reference, &[(8, 9, vec!["ref\n"])]);
    let members = vec![
        change(base.clone(), Author::Member(0), &[(1, 2, vec!["B\n"])]),
        change(base.clone(), Author::Member(1), &[(3, 4, vec!["D\n"])]),
        change(base, Author::Member(2), &[(5, 6, vec!["F\n"])]),
    ];
    rows.push(fixture(
        Fixture {
            name: "six member orders with reference refinement",
            fix,
            reference,
        },
        members,
        vec![0, 0, 0],
        vec![vec![
            "a\n", "B\n", "c\n", "D\n", "e\n", "F\n", "g\n", "h\n", "ref\n",
        ]],
    ));
    rows
}

// Exhaust the 3- and 4-line alphabets and a deterministic spread of 5-line
// bases, all insertion gaps/values, positions, and one to three members.
// Alternate generated reference changes refine the fix-inserted line.
fn generated_rows() -> Vec<Case> {
    const ALPHABET: [&str; 3] = ["a\n", "b\n", "c\n"];
    let mut rows = Vec::new();
    for (length, count) in [(3usize, 27usize), (4, 81), (5, 27)] {
        for sample in 0..count {
            let encoded = if length == 5 {
                sample * 31 % 243
            } else {
                sample
            };
            let mut number = encoded;
            let mut values = Vec::new();
            for _ in 0..length {
                values.push(ALPHABET[number % 3]);
                number /= 3;
            }
            let base = baseline(&values);
            for gap in 0..=length {
                for (symbol, inserted) in ALPHABET.iter().enumerate() {
                    let fix = change(base.clone(), Author::Fix, &[(gap, gap, vec![*inserted])]);
                    let reference = if (encoded + gap + symbol) % 2 == 0 {
                        change(
                            fix.tip.clone(),
                            Author::Reference,
                            &[(gap, gap + 1, vec![ALPHABET[(symbol + 1) % 3]])],
                        )
                    } else {
                        change(fix.tip.clone(), Author::Reference, &[])
                    };
                    for position in 0..length {
                        for member_count in 1..=3 {
                            let mut members = Vec::new();
                            for n in 0..member_count {
                                let at = (position + 2 * n) % length;
                                let old_symbol = ALPHABET
                                    .iter()
                                    .position(|line| *line == values[at])
                                    .expect("alphabet line");
                                let replacement = if n % 2 == 0 {
                                    vec![]
                                } else {
                                    vec![ALPHABET[(old_symbol + 1) % 3]]
                                };
                                members.push(change(
                                    base.clone(),
                                    Author::Member(n),
                                    &[(at, at + 1, replacement)],
                                ));
                            }
                            rows.push(fixture(
                                Fixture {
                                    name: "generated",
                                    fix: fix.clone(),
                                    reference: reference.clone(),
                                },
                                members,
                                vec![0; member_count],
                                vec![],
                            ));
                        }
                    }
                }
            }
        }
    }
    rows.extend(generated_duplicate_rows());
    rows.extend(origin_reset_rows());
    rows
}

fn generated_duplicate_rows() -> Vec<Case> {
    let mut rows = Vec::new();
    // Systematically relabel and vary the spacer length of the repeated-block
    // shape. These are generated rows, not copies of the fixed fixture.
    let symbols = ["p\n", "q\n", "r\n", "s\n"];
    for &left in &symbols {
        for &middle in &symbols {
            for &right in &symbols {
                if left == middle || left == right || middle == right {
                    continue;
                }
                for extra in 0..=1 {
                    let mut values = vec![left, middle, right, "spacer0\n", "spacer1\n"];
                    if extra == 1 {
                        values.push("spacer2\n");
                    }
                    values.extend(["anchor\n", "end\n"]);
                    let base = baseline(&values);
                    let anchor = values.len() - 2;
                    let fix = change(
                        base.clone(),
                        Author::Fix,
                        &[
                            (0, 0, vec![left, middle, right]),
                            (anchor + 3, anchor + 3, vec!["fix\n"]),
                        ],
                    );
                    let member = change(
                        base,
                        Author::Member(0),
                        &[(1, 2, vec!["changed\n"]), (anchor, anchor + 1, vec![])],
                    );
                    rows.push(fixture(
                        Fixture {
                            name: "generated duplicate block",
                            fix: fix.clone(),
                            reference: change(fix.tip, Author::Reference, &[]),
                        },
                        vec![member],
                        vec![0],
                        vec![],
                    ));
                }
            }
        }
    }
    rows
}

/// Relabel the stacked history that recreates baseline bytes with new origins.
fn origin_reset_rows() -> Vec<Case> {
    let symbols = ["l\n", "a\n", "r\n", "s\n"];
    let mut rows = Vec::new();
    for &left in &symbols {
        for &middle in &symbols {
            for &right in &symbols {
                for &spacer in &symbols {
                    if [left, middle, right, spacer]
                        .iter()
                        .copied()
                        .collect::<BTreeSet<_>>()
                        .len()
                        != 4
                    {
                        continue;
                    }
                    let base = baseline(&[left, middle, right, spacer, left, middle, right, right]);
                    let fix = change(base.clone(), Author::Fix, &[(0, 1, vec![right])]);
                    let lower = change(base, Author::Member(0), &[(0, 2, vec!["q\n"])]);
                    let upper = change(
                        lower.tip.clone(),
                        Author::Member(1),
                        &[(0, 1, vec![left, middle])],
                    );
                    let last = change(upper.tip.clone(), Author::Member(2), &[(7, 7, vec!["y\n"])]);
                    let candidate = vec![
                        right, middle, right, spacer, left, middle, right, "y\n", right,
                    ];
                    rows.push(fixture(
                        Fixture {
                            name: "generated origin reset",
                            fix: fix.clone(),
                            reference: change(fix.tip, Author::Reference, &[]),
                        },
                        vec![lower, upper, last],
                        vec![0, 1, 2],
                        vec![candidate],
                    ));
                }
            }
        }
    }
    rows
}

#[derive(Debug, Default)]
struct Counts {
    cases: usize,
    not_excluded: usize,
    reference_identical: usize,
    excluded_exact_reversion: usize,
    excluded_missing_introduced_line: usize,
    candidates: usize,
    placements: usize,
    unique: usize,
    ambiguous: usize,
    missing: usize,
    protected: usize,
    restored_tombstones: usize,
    uncertain_tombstones: usize,
    no_clean_known_active_unique: usize,
    no_clean_known_active_carried: usize,
    no_clean_known_active_refused: usize,
    over_bound: usize,
    carried: usize,
    no_clean_unique: usize,
    no_clean_supplemental_unique: usize,
    no_clean_supplemental_carried: usize,
    no_clean_supplemental_refused: usize,
    conservative_refusals: usize,
    bypassed_claims: usize,
    false_claims: usize,
    divergent_false_claims: usize,
}

fn check_fixed_controls(case: &Case, proof: &Oracle, options: &jj_lib::tree_merge::MergeOptions) {
    if case.name == "adjacent insertion positive" {
        assert_eq!(proof.unique, Some(vec!["a\n", "fix\n", "c\n", "d\n"]));
        assert!(
            !clean_order_exists(case, 0, &bytes(&text(&case.reference.tip)), options),
            "adjacent insertion control must reach a conflicting ordinary merge"
        );
    }
    if case.name == "coincident placements control" {
        assert!(proof.evidence.ambiguous > 0);
        assert_eq!(proof.unique, Some(vec!["a\n", "a\n", "c\n"]));
    }
    if case.name == "divergent placements control" {
        assert!(proof.evidence.ambiguous > 0 && proof.outcomes.len() > 1);
        assert!(proof.unique.is_none());
    }
    if case.name == "one insertion has three results" {
        assert_eq!(proof.outcomes.len(), 3);
        assert!(proof.unique.is_none());
    }
    if case.name == "two gaps one result" {
        assert!(proof.evidence.member_ambiguous > 0);
        assert_eq!(proof.unique, Some(vec!["head\n", "x\n", "x\n", "anchor\n"]));
    }
    if case.name == "observed reference filter control" {
        assert_eq!(proof.outcomes, BTreeSet::from([vec!["a\n", "a\n", "b\n"]]));
        assert_eq!(proof.unique, Some(vec!["a\n", "a\n", "b\n"]));
    }
    if case.name == "deletion tombstone control" {
        assert!(proof.evidence.restored_tombstones > 0);
        assert!(proof.unique.is_none());
    }
    if case.name == "partial deletion tombstone control" {
        assert!(proof.evidence.restored_tombstones > 0);
        assert!(proof.unique.is_none());
    }
}

fn count_active_case(case: &Case, proof: &Oracle, counts: &mut Counts) -> bool {
    counts.cases += 1;
    match inactive_fix(case) {
        Some(InactiveFix::ExactReversion) => {
            counts.excluded_exact_reversion += 1;
            return false;
        }
        Some(InactiveFix::MissingIntroducedLine) => {
            counts.excluded_missing_introduced_line += 1;
            return false;
        }
        None => counts.not_excluded += 1,
    }
    counts.placements += proof.evidence.placements;
    counts.reference_identical += usize::from(text(&case.fix.tip) == text(&case.reference.tip));
    counts.unique += usize::from(proof.unique.is_some());
    counts.ambiguous += usize::from(proof.evidence.ambiguous > 0);
    counts.missing += usize::from(proof.evidence.missing > 0);
    counts.protected += usize::from(proof.evidence.protected_edits > 0);
    counts.restored_tombstones += usize::from(proof.evidence.restored_tombstones > 0);
    counts.uncertain_tombstones += usize::from(proof.evidence.uncertain_tombstones > 0);
    counts.over_bound += usize::from(proof.evidence.over_bound > 0);
    true
}

fn record_false_claim(
    (case, proof, candidate): (&Case, &Oracle, &[&'static str]),
    (counts, first, first_generated_divergence): (
        &mut Counts,
        &mut Option<(usize, String)>,
        &mut Option<String>,
    ),
) {
    counts.false_claims += 1;
    let size = case.fix.base.len()
        + case.fix.tip.len()
        + case.reference.tip.len()
        + case
            .members
            .iter()
            .map(|member| member.base.len() + member.tip.len())
            .sum::<usize>()
        + candidate.len();
    let detail = format!(
        "case={case:#?}\ncandidate={candidate:?}\noutcomes={:?}\noracle unique={:?}, evidence={:?}",
        proof.outcomes, proof.unique, proof.evidence
    );
    // With one member there is only one order; distinct terminal
    // files therefore witness divergent placement branches.
    let divergent = case.members.len() == 1
        && proof.evidence.member_ambiguous > 0
        && proof.evidence.over_bound == 0
        && proof.outcomes.len() > 1
        && proof.outcomes.contains(candidate);
    if divergent {
        counts.divergent_false_claims += 1;
        if case.name.starts_with("generated") && first_generated_divergence.is_none() {
            *first_generated_divergence = Some(detail.clone());
        }
    }
    if first
        .as_ref()
        .is_none_or(|(old_size, old)| (size, &detail) < (*old_size, old))
    {
        *first = Some((size, detail));
    }
}

fn case_candidates(case: &Case, proof: &Oracle) -> BTreeSet<Text> {
    let mut candidates: BTreeSet<Text> = case.candidates.iter().cloned().collect();
    candidates.extend(proof.outcomes.iter().cloned());
    candidates.insert(text(&case.fix.base));
    candidates.insert(text(&case.fix.tip));
    candidates.insert(text(&case.reference.tip));
    candidate_orders(case, 0, text(&case.reference.tip), &mut candidates);
    candidates
}

#[test]
fn carried_claims_require_unique_identity_aware_hunk_results() {
    let options = crate::changelog_union::test_support::merge_options();
    let mut cases = fixed_rows();
    cases.extend(generated_rows());
    let mut fixed = Counts::default();
    let mut generated = Counts::default();
    let mut first: Option<(usize, String)> = None;
    let mut first_generated_divergence: Option<String> = None;
    for case in &cases {
        let proof = oracle(case);
        check_fixed_controls(case, &proof, &options);
        let is_generated = case.name.starts_with("generated");
        let counts = if is_generated {
            &mut generated
        } else {
            &mut fixed
        };
        if !count_active_case(case, &proof, counts) {
            continue;
        }
        let candidates = case_candidates(case, &proof);
        let steps: Vec<_> = case
            .members
            .iter()
            .map(|member| (bytes(&text(&member.base)), bytes(&text(&member.tip))))
            .collect();
        let baseline = bytes(&text(&case.fix.base));
        let adopted = bytes(&text(&case.fix.tip));
        let reference = bytes(&text(&case.reference.tip));
        let mut clean = None;
        if let Some(candidate) = &proof.unique
            && !*clean.get_or_insert_with(|| clean_order_exists(case, 0, &reference, &options))
        {
            counts.no_clean_unique += 1;
            if adopted == reference && adopted != baseline && bytes(candidate) != reference {
                counts.no_clean_known_active_unique += 1;
            }
            if bytes(candidate) != reference {
                counts.no_clean_supplemental_unique += 1;
            }
        }
        for candidate in candidates {
            counts.candidates += 1;
            let held = bytes(&candidate);
            let origins_certified = case
                .members
                .iter()
                .all(|member| member.base == case.fix.base);
            let carried = super::placement::prove(
                (&baseline, &adopted, &reference, &held),
                (&steps, &case.after),
                origins_certified,
            )
            .is_ok();
            let proven = proof.unique.as_ref() == Some(&candidate);
            if proven && carried {
                counts.carried += 1;
                if held != reference
                    && !*clean
                        .get_or_insert_with(|| clean_order_exists(case, 0, &reference, &options))
                {
                    counts.no_clean_supplemental_carried += 1;
                    if adopted == reference && adopted != baseline {
                        counts.no_clean_known_active_carried += 1;
                    }
                }
            }
            if proven && !carried {
                counts.conservative_refusals += 1;
                if held != reference
                    && !*clean
                        .get_or_insert_with(|| clean_order_exists(case, 0, &reference, &options))
                {
                    if adopted == reference && adopted != baseline {
                        counts.no_clean_known_active_refused += 1;
                    }
                    counts.no_clean_supplemental_refused += 1;
                }
            }
            if carried && !proven {
                let has_clean_order =
                    *clean.get_or_insert_with(|| clean_order_exists(case, 0, &reference, &options));
                if has_clean_order || held == reference {
                    counts.bypassed_claims += 1;
                    continue;
                }
                record_false_claim(
                    (case, &proof, &candidate),
                    (counts, &mut first, &mut first_generated_divergence),
                );
            }
        }
    }
    report_claims(
        &fixed,
        &generated,
        first.as_ref(),
        first_generated_divergence.as_deref(),
    );
    assert_oracle_counts(&fixed, &generated);
}

fn report_claims(
    fixed: &Counts,
    generated: &Counts,
    first: Option<&(usize, String)>,
    first_generated_divergence: Option<&str>,
) {
    println!("fixed rows: {fixed:#?}\ngenerated rows: {generated:#?}");
    if let Some((size, detail)) = first {
        println!("first minimum-size counterexample (total input lines {size}):\n{detail}");
    }
    if let Some(detail) = first_generated_divergence {
        println!(
            "first generated divergent-placement false claim with ordinary merge conflict:\n{detail}"
        );
    } else if fixed.false_claims + generated.false_claims > 0 {
        panic!("BLIND: old reader made false claims but no generated divergent witness was found");
    } else {
        println!("no generated divergent violation in this reader");
    }
}

fn assert_oracle_counts(fixed: &Counts, generated: &Counts) {
    // The bound control uses the same placement enumerator as the oracle.
    let source = baseline(&["a\n"]);
    let edit = change(source, Author::Member(0), &[(0, 1, vec!["b\n"])]);
    let target = baseline(&vec!["a\n"; ORACLE_PLACEMENT_LIMIT + 1]);
    let (_, exceeded) = placements(&target, &edit.hunks[0]);
    assert!(exceeded, "placement bound must refuse rather than truncate");
    let mut bounded = Evidence::new();
    assert!(apply(vec![State::new(target)], &edit.hunks, true, &mut bounded).is_empty());
    assert!(
        generated.no_clean_known_active_unique > 0,
        "generator lacks known-active no-clean cases"
    );
    assert!(
        fixed.no_clean_known_active_carried + generated.no_clean_known_active_carried > 0,
        "reader never carries a known-active no-clean case"
    );
    assert!(
        !bounded.valid && bounded.over_bound > 0,
        "overflow cannot prove a result"
    );
    assert!(
        generated.cases > 1_000,
        "generator did not exercise its intended domain"
    );
    assert!(
        generated.not_excluded > 1_000,
        "active-fix filters removed the oracle population"
    );
    assert!(
        fixed.unique + generated.unique > 0 && fixed.ambiguous + generated.ambiguous > 0,
        "oracle lacks positive or ambiguous witnesses"
    );
    assert!(
        generated.no_clean_unique > 0,
        "generator did not produce an oracle-proven no-clean case"
    );
    assert!(
        fixed.no_clean_supplemental_carried + generated.no_clean_supplemental_carried > 0,
        "reader did not carry any oracle-proven case through the no-clean supplemental path"
    );
    assert!(
        fixed.carried + generated.carried > 0,
        "reader was never exercised on a proven carried candidate"
    );
    assert_eq!(
        fixed.false_claims + generated.false_claims,
        0,
        "reader made a carried claim the independent oracle cannot prove; see counterexample above"
    );
}

#[test]
fn generated_origin_reset_histories_cannot_hide_divergent_placements() {
    let options = crate::changelog_union::test_support::merge_options();
    let mut checked = 0;
    let mut falsely_carried = 0;
    let mut first = None;
    for case in origin_reset_rows() {
        let proof = oracle(&case);
        let reference = bytes(&text(&case.reference.tip));
        if proof.outcomes.len() < 2 || clean_order_exists(&case, 0, &reference, &options) {
            continue;
        }
        checked += 1;
        let steps: Vec<_> = case
            .members
            .iter()
            .map(|member| (bytes(&text(&member.base)), bytes(&text(&member.tip))))
            .collect();
        for candidate in &case.candidates {
            let origins_certified = case
                .members
                .iter()
                .all(|member| member.base == case.fix.base);
            if super::placement::prove(
                (
                    &bytes(&text(&case.fix.base)),
                    &bytes(&text(&case.fix.tip)),
                    &reference,
                    &bytes(candidate),
                ),
                (&steps, &case.after),
                origins_certified,
            )
            .is_ok()
            {
                falsely_carried += 1;
                if first.is_none() {
                    first = Some(format!(
                        "case={case:#?}\ncandidate={candidate:?}\noutcomes={:?}",
                        proof.outcomes
                    ));
                }
            }
        }
    }
    println!(
        "generated no-clean divergent origin-reset cases: {checked}; false carried claims: {falsely_carried}"
    );
    if let Some(first) = first {
        println!("first generated origin-reset counterexample:\n{first}");
    }
    assert!(
        checked > 0,
        "origin-reset generator did not exercise a divergent no-clean case"
    );
    assert_eq!(
        falsely_carried, 0,
        "reader carried a generated origin-reset ambiguity"
    );
}

#[test]
fn active_fix_filter_keeps_unrelated_reference_edits() {
    let base = baseline(&["a\n", "b\n"]);
    let fix = change(base, Author::Fix, &[(1, 1, vec!["f\n"])]);
    let unchanged = change(fix.tip.clone(), Author::Reference, &[]);
    let member = change(fix.base.clone(), Author::Member(0), &[(0, 1, vec![])]);
    let keep = fixture(
        Fixture {
            name: "active",
            fix: fix.clone(),
            reference: unchanged,
        },
        vec![member.clone()],
        vec![0],
        vec![],
    );
    assert_eq!(inactive_fix(&keep), None);
    let reference = change(fix.tip.clone(), Author::Reference, &[(1, 2, vec![])]);
    let reverted = fixture(
        Fixture {
            name: "reverted",
            fix: fix.clone(),
            reference,
        },
        vec![member.clone()],
        vec![0],
        vec![],
    );
    assert_eq!(inactive_fix(&reverted), Some(InactiveFix::ExactReversion));
    let reference = change(fix.tip.clone(), Author::Reference, &[(1, 2, vec!["g\n"])]);
    let replaced = fixture(
        Fixture {
            name: "replaced",
            fix: fix.clone(),
            reference,
        },
        vec![member.clone()],
        vec![0],
        vec![],
    );
    assert_eq!(
        inactive_fix(&replaced),
        Some(InactiveFix::MissingIntroducedLine)
    );
    let reference = change(fix.tip.clone(), Author::Reference, &[(3, 3, vec!["u\n"])]);
    let unrelated = fixture(
        Fixture {
            name: "unrelated",
            fix,
            reference,
        },
        vec![member],
        vec![0],
        vec![],
    );
    assert_eq!(inactive_fix(&unrelated), None);
}

#[test]
fn oracle_refuses_restoring_a_line_removed_by_replacement() {
    let base = baseline(&["old\n", "tail\n"]);
    let fix = change(base, Author::Fix, &[(0, 1, vec!["new\n"])]);
    let member = change(fix.tip.clone(), Author::Member(0), &[(1, 1, vec!["old\n"])]);
    let case = fixture(
        Fixture {
            name: "replacement tombstone",
            fix: fix.clone(),
            reference: change(fix.tip, Author::Reference, &[]),
        },
        vec![member],
        vec![0],
        vec![vec!["new\n", "old\n", "tail\n"]],
    );
    let proof = oracle(&case);
    assert!(proof.evidence.restored_tombstones > 0);
    assert!(proof.unique.is_none());
}

#[test]
fn oracle_keeps_a_line_intentionally_retained_by_a_fix_replacement() {
    let base = baseline(&["a\n", "b\n"]);
    let fix = change(base, Author::Fix, &[(0, 2, vec!["a\n", "c\n"])]);
    let member = change(fix.tip.clone(), Author::Member(0), &[(2, 2, vec!["m\n"])]);
    let case = fixture(
        Fixture {
            name: "replacement retains an old line",
            fix: fix.clone(),
            reference: change(fix.tip, Author::Reference, &[]),
        },
        vec![member],
        vec![0],
        vec![vec!["a\n", "c\n", "m\n"]],
    );
    assert_eq!(oracle(&case).unique, Some(vec!["a\n", "c\n", "m\n"]));
}

#[test]
fn oracle_keeps_retained_text_through_reference_refinement() {
    let base = baseline(&["a\n", "b\n"]);
    let fix = change(base, Author::Fix, &[(0, 2, vec!["a\n", "c\n"])]);
    let reference = change(
        fix.tip.clone(),
        Author::Reference,
        &[(0, 2, vec!["a\n", "d\n"])],
    );
    let member = change(
        reference.tip.clone(),
        Author::Member(0),
        &[(2, 2, vec!["m\n"])],
    );
    let case = fixture(
        Fixture {
            name: "reference retains an old line",
            fix,
            reference,
        },
        vec![member],
        vec![0],
        vec![vec!["a\n", "d\n", "m\n"]],
    );
    assert_eq!(oracle(&case).unique, Some(vec!["a\n", "d\n", "m\n"]));
}

#[test]
fn oracle_refuses_when_reference_restores_a_deleted_fix_line() {
    let base = baseline(&["old\n", "tail\n"]);
    let fix = change(base, Author::Fix, &[(0, 1, vec!["new\n"])]);
    let reference = change(
        fix.tip.clone(),
        Author::Reference,
        &[(0, 1, vec!["new\n", "old\n"])],
    );
    let member = change(
        reference.tip.clone(),
        Author::Member(0),
        &[(3, 3, vec!["m\n"])],
    );
    let case = fixture(
        Fixture {
            name: "reference restores deleted text",
            fix,
            reference,
        },
        vec![member],
        vec![0],
        vec![vec!["new\n", "old\n", "tail\n", "m\n"]],
    );
    assert!(oracle(&case).unique.is_none());
}

#[test]
fn oracle_refuses_when_reference_reverts_a_reordering_fix() {
    let base = baseline(&["a\n", "b\n"]);
    let fix = change(base, Author::Fix, &[(0, 2, vec!["b\n", "a\n"])]);
    let reference = change(
        fix.tip.clone(),
        Author::Reference,
        &[(0, 2, vec!["a\n", "b\n"])],
    );
    let member = change(
        reference.tip.clone(),
        Author::Member(0),
        &[(2, 2, vec!["m\n"])],
    );
    let case = fixture(
        Fixture {
            name: "reference reverts ordering",
            fix,
            reference,
        },
        vec![member],
        vec![0],
        vec![vec!["a\n", "b\n", "m\n"]],
    );
    assert!(oracle(&case).unique.is_none());
}

#[test]
fn oracle_refuses_reference_deleting_fix_with_unrelated_edit() {
    let base = baseline(&["a\n", "s\n"]);
    let fix = change(base, Author::Fix, &[(1, 1, vec!["f\n"])]);
    let reference = change(
        fix.tip.clone(),
        Author::Reference,
        &[(0, 2, vec!["a\n"]), (1, 2, vec!["S\n"])],
    );
    let member = change(
        reference.tip.clone(),
        Author::Member(0),
        &[(2, 2, vec!["m\n"])],
    );
    let case = fixture(
        Fixture {
            name: "reference deletes fix with unrelated edit",
            fix,
            reference,
        },
        vec![member],
        vec![0],
        vec![vec!["a\n", "S\n", "m\n"]],
    );
    assert!(oracle(&case).unique.is_none());
}

#[test]
fn oracle_does_not_transfer_fix_protection_across_an_unchanged_anchor() {
    let base = baseline(&["a\n", "b\n"]);
    let fix = change(base, Author::Fix, &[(0, 0, vec!["f\n"])]);
    let reference = change(
        fix.tip.clone(),
        Author::Reference,
        &[(0, 3, vec!["a\n", "B\n"])],
    );
    let member = change(
        reference.tip.clone(),
        Author::Member(0),
        &[(2, 2, vec!["m\n"])],
    );
    let case = fixture(
        Fixture {
            name: "reference deletes fix across an anchor",
            fix,
            reference,
        },
        vec![member],
        vec![0],
        vec![vec!["a\n", "B\n", "m\n"]],
    );
    assert!(oracle(&case).unique.is_none());
}

#[test]
fn oracle_refuses_reference_laundering_fix_through_two_hunks() {
    let base = baseline(&["a\n"]);
    let fix = change(base, Author::Fix, &[(0, 0, vec!["f\n"])]);
    let reference = change(
        fix.tip.clone(),
        Author::Reference,
        &[(0, 1, vec!["a\n"]), (1, 2, vec![])],
    );
    let member = change(
        reference.tip.clone(),
        Author::Member(0),
        &[(1, 1, vec!["m\n"])],
    );
    let case = fixture(
        Fixture {
            name: "reference launders fix",
            fix,
            reference,
        },
        vec![member],
        vec![0],
        vec![vec!["a\n", "m\n"]],
    );
    assert!(oracle(&case).unique.is_none());
}

#[test]
fn oracle_reference_protection_follows_each_actual_placement() {
    let base = baseline(&["L\n", "L\n", "x\n", "L\n"]);
    let fix = change(base, Author::Fix, &[(1, 1, vec!["x\n"])]);
    let reference = change(
        fix.tip.clone(),
        Author::Reference,
        &[
            (1, 2, vec!["y\n"]),
            (3, 4, vec!["y\n"]),
            (0, 1, vec!["P\n"]),
        ],
    );
    let member = change(
        reference.tip.clone(),
        Author::Member(0),
        &[(3, 4, vec!["z\n"])],
    );
    let case = fixture(
        Fixture {
            name: "reference placement protection",
            fix,
            reference,
        },
        vec![member],
        vec![0],
        vec![vec!["P\n", "y\n", "L\n", "z\n", "L\n"]],
    );
    let proof = oracle(&case);
    assert_eq!(proof.unique, Some(vec!["P\n", "y\n", "L\n", "z\n", "L\n"]));
}
