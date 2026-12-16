//! Member-own-line bases from the active reader's historical evidence.
//!
//! This context never reads a ledger. Its caller supplies the same active
//! events it uses for listing references, including any history horizon.

use crate::ids::CommitId;
use crate::jj::Repo;
use crate::ledger::{Entry, Kind};
use crate::release_model::{
    CompositionBaseline, MemberSuccession, Relation, recorded_write, recorded_write_events,
};

#[derive(Debug)]
struct Pin {
    predecessor: CommitId,
    members: Vec<CommitId>,
}

/// Historical member associations, collected once for one applicable read.
#[derive(Debug, Default)]
pub struct Pins {
    pins: Vec<Pin>,
    /// Each recorded write of the reader's events, as its event gives it:
    /// what a member built below a Historical predecessor is read from
    /// ([`Pins::member_base`]).
    writes: Vec<CommitId>,
}

impl Pins {
    /// Whether this reader has any active Historical evidence.
    pub const fn is_empty(&self) -> bool {
        self.pins.is_empty()
    }

    /// The baseline's active events, after its subject, series, withdrawal
    /// and `read_against` filtering. No raw or global ledger scan is made.
    pub fn of_baseline(baseline: &CompositionBaseline<'_>) -> Self {
        Self::of_events(
            baseline
                .events
                .iter()
                .enumerate()
                .filter_map(|(at, event)| {
                    baseline
                        .read_against
                        .as_ref()
                        .is_none_or(|kept| kept.get(at) == Some(&true))
                        .then_some(*event)
                }),
        )
    }

    /// The active recorded writes of this release in the caller's ledger.
    pub fn for_release(entries: &[Entry], release: &str) -> Self {
        Self::of_events(recorded_write_events(entries, release).map(|(event, _)| event))
    }

    fn of_events<'a>(events: impl IntoIterator<Item = &'a Entry>) -> Self {
        let mut pins = Vec::new();
        let mut writes = Vec::new();
        for event in events {
            if let Some(write) = event
                .subject
                .as_deref()
                .and_then(|subject| recorded_write(event, subject))
            {
                writes.push(write.commit);
            }
            if event.kind == Kind::Historical
                && let Some(historical) = event.historical.as_ref()
            {
                pins.push(Pin {
                    predecessor: CommitId::new(historical.predecessor.as_str()),
                    members: event
                        .parents
                        .iter()
                        .map(|parent| CommitId::new(parent.commit.as_str()))
                        .collect(),
                });
            }
        }
        Self { pins, writes }
    }

    /// Join a first record's checked evidence to the same context used for
    /// existing records. Git's real parents are the associated members.
    pub fn pending(&mut self, predecessor: &CommitId, members: &[CommitId]) {
        self.pins.push(Pin {
            predecessor: predecessor.clone(),
            members: members.to_vec(),
        });
    }

    /// Apply eligibility before exact/succession precedence or ambiguity.
    /// None leaves the caller's complete legacy reading unchanged.
    ///
    /// A tip that no eligible predecessor reaches, but that is a member, or
    /// succeeds a member, of a Historical record whose predecessor its
    /// history does not hold, is a member built below that predecessor
    /// ([`Self::below_base`]).
    pub fn member_base(
        &self,
        repo: &Repo,
        (tip, trunk): (&CommitId, &CommitId),
        unpinned: &CommitId,
    ) -> anyhow::Result<Option<CommitId>> {
        if self.pins.is_empty() {
            return Ok(None);
        }
        let mut succession = None;
        let (mut exact, mut successors) = (Vec::new(), Vec::new());
        let mut below = Vec::new();
        for pin in &self.pins {
            let predecessor = &pin.predecessor;
            // An absent predecessor cannot be an ancestor of a held tip.
            // Ineligible evidence cannot suppress or make another pin ambiguous.
            if predecessor == tip || repo.resolve_commit(predecessor.as_str()).is_err() {
                continue;
            }
            let reaches = repo.is_ancestor(predecessor, tip)?;
            if reaches && !repo.is_ancestor(unpinned, predecessor)? {
                continue;
            }
            let succession = match succession
                .get_or_insert_with(|| MemberSuccession::of(repo, std::slice::from_ref(trunk), tip))
            {
                Ok(succession) => succession,
                Err(error) => return Err(anyhow::anyhow!("{error}")),
            };
            for member in &pin.members {
                let candidates = match succession.relation(member)? {
                    Relation::AtTip if reaches => &mut exact,
                    Relation::Succeeds if reaches => &mut successors,
                    Relation::AtTip | Relation::Succeeds => &mut below,
                    Relation::Landed | Relation::Unrelated => continue,
                };
                if !candidates.contains(&predecessor) {
                    candidates.push(predecessor);
                }
            }
        }
        let candidates = if exact.is_empty() { successors } else { exact };
        if candidates.is_empty() {
            return self.below_base(repo, (tip, unpinned), &below);
        }
        'candidates: for candidate in &candidates {
            for other in &candidates {
                if candidate != other && !repo.is_ancestor(other, candidate)? {
                    continue 'candidates;
                }
            }
            return Ok(Some((*candidate).clone()));
        }
        let mut identities: Vec<&str> = candidates.iter().map(|pin| pin.as_str()).collect();
        identities.sort_unstable();
        anyhow::bail!(
            "refusing to read member {tip}: incomparable eligible historical predecessors {}. \
             No member base was chosen",
            identities.join(", ")
        )
    }

    /// The base of `tip`, a member built below each of `predecessors`: the
    /// newest recorded write in its history, which each of them holds, as
    /// the record of the composition read it (it holds only writes its
    /// predecessor holds). `None`, the caller's legacy reading, where
    /// `predecessors` is empty, no write is in its history, the writes in
    /// its history are not one line, or that write is below `unpinned` or
    /// is not held by each predecessor.
    fn below_base(
        &self,
        repo: &Repo,
        (tip, unpinned): (&CommitId, &CommitId),
        predecessors: &[&CommitId],
    ) -> anyhow::Result<Option<CommitId>> {
        if predecessors.is_empty() {
            return Ok(None);
        }
        let writes: Vec<&CommitId> = self.writes.iter().collect();
        let mut newest: Option<&CommitId> = None;
        for (write, held) in writes.iter().zip(repo.in_history_of(&writes, tip)?) {
            if !held {
                continue;
            }
            newest = match newest {
                None => Some(*write),
                Some(best) if repo.is_ancestor(best, write)? => Some(*write),
                Some(best) if repo.is_ancestor(write, best)? => Some(best),
                Some(_) => return Ok(None),
            };
        }
        let Some(base) = newest else {
            return Ok(None);
        };
        if !repo.is_ancestor(unpinned, base)? {
            return Ok(None);
        }
        for predecessor in predecessors {
            if !repo.is_ancestor(base, predecessor)? {
                return Ok(None);
            }
        }
        Ok(Some(repo.resolve_commit(base.as_str())?))
    }
}
