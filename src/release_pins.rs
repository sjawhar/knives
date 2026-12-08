//! Member-own-line bases from the active reader's historical evidence.
//!
//! This context never reads a ledger. Its caller supplies the same active
//! events it uses for listing references, including any history horizon.

use crate::ids::CommitId;
use crate::jj::Repo;
use crate::ledger::{Entry, Kind};
use crate::release_model::{CompositionBaseline, MemberSuccession, Relation, recorded_write_events};

#[derive(Debug)]
struct Pin {
    predecessor: CommitId,
    members: Vec<CommitId>,
}

/// Historical member associations, collected once for one applicable read.
#[derive(Debug, Default)]
pub struct Pins(Vec<Pin>);

impl Pins {
    /// Whether this reader has any active Historical evidence.
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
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
        Self(
            events
                .into_iter()
                .filter(|event| event.kind == Kind::Historical)
                .filter_map(|event| {
                    let historical = event.historical.as_ref()?;
                    Some(Pin {
                        predecessor: CommitId::new(historical.predecessor.as_str()),
                        members: event
                            .parents
                            .iter()
                            .map(|parent| CommitId::new(parent.commit.as_str()))
                            .collect(),
                    })
                })
                .collect(),
        )
    }

    /// Join a first record's checked evidence to the same context used for
    /// existing records. Git's real parents are the associated members.
    pub fn pending(&mut self, predecessor: &CommitId, members: &[CommitId]) {
        self.0.push(Pin {
            predecessor: predecessor.clone(),
            members: members.to_vec(),
        });
    }

    /// Apply eligibility before exact/succession precedence or ambiguity.
    /// None leaves the caller's complete legacy reading unchanged.
    pub fn member_base(
        &self,
        repo: &Repo,
        (tip, trunk): (&CommitId, &CommitId),
        unpinned: &CommitId,
    ) -> anyhow::Result<Option<CommitId>> {
        if self.0.is_empty() {
            return Ok(None);
        }
        let mut succession = None;
        let (mut exact, mut successors) = (Vec::new(), Vec::new());
        for pin in &self.0 {
            let predecessor = &pin.predecessor;
            // An absent predecessor cannot be an ancestor of a held tip.
            // Ineligible evidence cannot suppress or make another pin ambiguous.
            if predecessor == tip
                || repo.resolve_commit(predecessor.as_str()).is_err()
                || !repo.is_ancestor(unpinned, predecessor)?
                || !repo.is_ancestor(predecessor, tip)?
            {
                continue;
            }
            let succession = match succession.get_or_insert_with(|| {
                MemberSuccession::of(repo, std::slice::from_ref(trunk), tip)
            }) {
                Ok(succession) => succession,
                Err(error) => return Err(anyhow::anyhow!("{error}")),
            };
            for member in &pin.members {
                let candidates = match succession.relation(member)? {
                    Relation::AtTip => &mut exact,
                    Relation::Succeeds => &mut successors,
                    Relation::Landed | Relation::Unrelated => continue,
                };
                if !candidates.contains(&predecessor) {
                    candidates.push(predecessor);
                }
            }
        }
        let candidates = if exact.is_empty() {
            successors
        } else {
            exact
        };
        if candidates.is_empty() {
            return Ok(None);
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
}
