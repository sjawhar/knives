//! Passive observations of ownership and workspace activity.
//!
//! `seen.json` is intentionally separate from the claim store: it records
//! evidence that may describe activity, never an assertion that a claim remains
//! live. Its short write lock is best effort so a missing or contended sidecar
//! cannot make an ordinary knives command fail.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::commands::claim::Identity;
use crate::commands::wip::workspace_for;
use crate::ids::{UpstreamName, WorkspaceName};
use crate::jj::{MAX_ACTIVITY_OPS, Repo, WorkspaceActivity};
use crate::lock::{FileLock, LockWait};
use crate::store::{Claim, OwnerKind, default_state_path};

const PRUNE_AGE: jiff::SignedDuration = jiff::SignedDuration::from_hours(90 * 24);
const THROTTLE_AGE: jiff::SignedDuration = jiff::SignedDuration::from_secs(60);

/// Sidecar observations, rather than a second source of claim intent.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Seen {
    /// A name only identifies a claimant in conjunction with its source.
    #[serde(default)]
    pub owners: BTreeMap<OwnerKind, BTreeMap<String, String>>,
    /// `<upstream>/<workspace-dir-name>` → newest RFC 3339 observation, where
    /// `<upstream>` is the name the fork's claims are kept under.
    #[serde(default)]
    pub workspaces: BTreeMap<String, String>,
}

/// What the three observation streams can honestly report for one claim, and
/// the fourth answer a checkout that cannot be read leaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LastSeen {
    At(jiff::Timestamp),
    NoneSinceClaim,
    NoneWithinWindow,
    /// The operation log could not be read, so no window was ever looked at:
    /// a sighting that is missing, never one that was searched for in vain.
    Unreadable,
}

/// Records an invocation observation without ever making that invocation fail.
///
/// The owner source is part of the observation key; OS-user identities are
/// deliberately excluded because they would conflate every anonymous claimant.
/// `repo` is the fork the caller already bound `cwd` to, by the name its
/// claims are kept under (dispatch binds once per invocation; the hook has its
/// match); with it, the jj workspace `cwd` is inside contributes
/// `<repo>/<workspace-dir-name>`, the key [`last_seen`] reads for a claim.
pub fn record_observation(repo: Option<&UpstreamName>, cwd: &Path, identity: &Identity) {
    let owner =
        (identity.kind != OwnerKind::OsUser).then(|| (identity.kind, identity.owner.clone()));
    let workspace = workspace_key(repo, cwd);
    if owner.is_none() && workspace.is_none() {
        return;
    }

    let path = seen_path();
    let Ok(_lock) = FileLock::acquire(&path, LockWait::BRIEF) else {
        return;
    };
    let Ok(mut seen) = read(&path) else {
        return;
    };
    let now = jiff::Timestamp::now();
    let Ok(prune_before) = now.checked_sub(PRUNE_AGE) else {
        return;
    };
    let Ok(fresh_after) = now.checked_sub(THROTTLE_AGE) else {
        return;
    };
    let mut changed = prune(&mut seen, prune_before);
    let timestamp = now.to_string();

    if let Some((kind, owner)) = owner
        && !is_fresh(
            seen.owners.get(&kind).and_then(|owners| owners.get(&owner)),
            fresh_after,
        )
    {
        seen.owners
            .entry(kind)
            .or_default()
            .insert(owner, timestamp.clone());
        changed = true;
    }
    if let Some(workspace) = workspace
        && !is_fresh(seen.workspaces.get(&workspace), fresh_after)
    {
        seen.workspaces.insert(workspace, timestamp);
        changed = true;
    }
    if changed {
        let _ = save(&path, &seen);
    }
}

/// Loads the sidecar without taking its write lock.
pub fn load() -> Seen {
    read(&seen_path()).unwrap_or_default()
}

/// One workspace sighting `knives ledger migrate` moved from the registry key
/// an older knives kept it under to the fork's upstream name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RenamedSighting {
    pub from: String,
    pub to: String,
}

#[derive(Debug, thiserror::Error)]
pub enum SeenError {
    #[error("reading {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path} is not a sightings file: {source}")]
    Parse {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("writing {path}: {source}")]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error(transparent)]
    Lock(#[from] crate::lock::LockError),
}

/// Move each workspace sighting an older knives keyed by a fork's registry
/// key to the fork's upstream name.
///
/// `<registry key>/<workspace>` becomes `<upstream name>/<workspace>`, the
/// key [`last_seen`] reads, as [`crate::store::migration::renamed`] decides for a
/// state-file key; a key already under a current name is left alone.
///
/// Held under the sidecar's lock. Where the new key already holds a
/// sighting, the later of the two is kept: both are observations of the one
/// workspace, and [`last_seen`] takes the newest anyway. A sidecar that does
/// not exist has nothing to rename; one that cannot be read is an error, not
/// an empty file, so the migration says so.
pub fn rename_workspaces(
    path: &Path,
    former: &crate::config::FormerNames,
) -> Result<Vec<RenamedSighting>, SeenError> {
    let _lock = FileLock::acquire(path, LockWait::CLAIM)?;
    plan_workspace_renames(path, former)?.apply(path)
}

/// What [`rename_workspaces`] moves in the sidecar at `path`, read and
/// written nowhere: a dry run reports [`SightingRenames::moves`], and a
/// real one, holding the sidecar's lock, applies it.
pub fn plan_workspace_renames(
    path: &Path,
    former: &crate::config::FormerNames,
) -> Result<SightingRenames, SeenError> {
    let seen = read_to_migrate(path)?;
    let moves = seen
        .as_ref()
        .map(|seen| workspace_renames(seen, former))
        .unwrap_or_default();
    Ok(SightingRenames { seen, moves })
}

/// The sidecar as [`plan_workspace_renames`] read it, with each sighting
/// that moves.
#[derive(Debug)]
pub struct SightingRenames {
    seen: Option<Seen>,
    pub moves: Vec<RenamedSighting>,
}

impl SightingRenames {
    /// Write the sidecar at `path` with every sighting in [`Self::moves`]
    /// moved; the moves. Nothing is written when nothing moves.
    fn apply(self, path: &Path) -> Result<Vec<RenamedSighting>, SeenError> {
        let Some(mut seen) = self.seen else {
            return Ok(Vec::new());
        };
        if self.moves.is_empty() {
            return Ok(self.moves);
        }
        for moved in &self.moves {
            let Some(at) = seen.workspaces.remove(&moved.from) else {
                continue;
            };
            let kept = seen
                .workspaces
                .get(&moved.to)
                .filter(|existing| newer(existing, &at))
                .cloned()
                .unwrap_or(at);
            seen.workspaces.insert(moved.to.clone(), kept);
        }
        save(path, &seen).map_err(|source| SeenError::Write {
            path: path.to_owned(),
            source,
        })?;
        Ok(self.moves)
    }
}

/// The sidecar at `path`; `None` when there is none. One that cannot be read
/// is an error, not an empty file, so the migration says so.
fn read_to_migrate(path: &Path) -> Result<Option<Seen>, SeenError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(SeenError::Read {
                path: path.to_owned(),
                source,
            });
        }
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|source| SeenError::Parse {
            path: path.to_owned(),
            source,
        })
}

/// Each workspace sighting in `seen` keyed by a former name, with its key now.
fn workspace_renames(seen: &Seen, former: &crate::config::FormerNames) -> Vec<RenamedSighting> {
    seen.workspaces
        .keys()
        .filter_map(|key| {
            crate::store::migration::renamed(former, key, '/').map(|to| RenamedSighting {
                from: key.clone(),
                to,
            })
        })
        .collect()
}

/// Whether the RFC 3339 `one` is later than `other`; a stamp that does not
/// parse is never the later one.
fn newer(one: &str, other: &str) -> bool {
    match (
        one.parse::<jiff::Timestamp>(),
        other.parse::<jiff::Timestamp>(),
    ) {
        (Ok(one), Ok(other)) => one > other,
        (Ok(_), Err(_)) => true,
        (Err(_), _) => false,
    }
}

/// Returns the newest observation for a claim, or the honest coverage state
/// when every observation stream is empty.
pub fn last_seen(claim: &Claim, activity: &WorkspaceActivity, seen: &Seen) -> LastSeen {
    let workspace = WorkspaceName::new(workspace_for(&claim.branch));
    let workspace_key = format!("{}/{}", claim.repo, workspace.as_str());
    let timestamps = [
        activity.moves.get(&workspace).copied(),
        seen.owners
            .get(&claim.kind)
            .and_then(|owners| owners.get(&claim.owner))
            .and_then(|timestamp| timestamp.parse().ok()),
        seen.workspaces
            .get(&workspace_key)
            .and_then(|timestamp| timestamp.parse().ok()),
    ];
    if let Some(newest) = timestamps.into_iter().flatten().max() {
        return LastSeen::At(newest);
    }

    let Ok(started) = claim.started.parse::<jiff::Timestamp>() else {
        return LastSeen::NoneWithinWindow;
    };
    let Ok(seen_horizon) = jiff::Timestamp::now().checked_sub(PRUNE_AGE) else {
        return LastSeen::NoneWithinWindow;
    };
    let operation_covers_claim = activity.horizon.is_none_or(|horizon| horizon <= started);
    if operation_covers_claim && started >= seen_horizon {
        LastSeen::NoneSinceClaim
    } else {
        LastSeen::NoneWithinWindow
    }
}

/// The claim's last sighting in `checkout`, where an operation log that cannot
/// be read costs the caller its sighting and nothing else.
///
/// Who holds a claim is in the state file, so a command that must explain a
/// claim it will not touch has everything it needs without the repository.
/// Ending it on the operation walk would refuse to say who holds the branch
/// precisely where the caller cannot find out any other way, so a walk that
/// fails reports [`LastSeen::Unreadable`] instead.
pub fn last_seen_in(claim: &Claim, checkout: &Path, seen: &Seen) -> LastSeen {
    let workspace = WorkspaceName::new(workspace_for(&claim.branch));
    let walked = Repo::open(checkout).and_then(|repo| {
        repo.workspace_activity(
            &std::collections::BTreeSet::from([workspace]),
            MAX_ACTIVITY_OPS,
        )
    });
    walked.map_or(LastSeen::Unreadable, |activity| {
        last_seen(claim, &activity, seen)
    })
}

fn seen_path() -> PathBuf {
    default_state_path().with_file_name("seen.json")
}

fn workspace_key(repo: Option<&UpstreamName>, cwd: &Path) -> Option<String> {
    let repo = repo?;
    let workspace = cwd
        .ancestors()
        .find(|directory| directory.join(".jj").is_dir())?;
    let name = workspace.file_name()?.to_str()?;
    Some(format!("{repo}/{name}"))
}

fn read(path: &Path) -> Result<Seen, ()> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|_| ()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Seen::default()),
        Err(_) => Err(()),
    }
}

fn save(path: &Path, seen: &Seen) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut temporary, seen)?;
    temporary.write_all(b"\n")?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn prune(seen: &mut Seen, oldest: jiff::Timestamp) -> bool {
    let mut pruned = false;
    seen.owners.retain(|_, owners| {
        let before = owners.len();
        owners.retain(|_, timestamp| {
            timestamp
                .parse::<jiff::Timestamp>()
                .is_ok_and(|timestamp| timestamp >= oldest)
        });
        pruned |= owners.len() != before;
        !owners.is_empty()
    });
    let before = seen.workspaces.len();
    seen.workspaces.retain(|_, timestamp| {
        timestamp
            .parse::<jiff::Timestamp>()
            .is_ok_and(|timestamp| timestamp >= oldest)
    });
    pruned || seen.workspaces.len() != before
}

fn is_fresh(timestamp: Option<&String>, fresh_after: jiff::Timestamp) -> bool {
    timestamp
        .and_then(|timestamp| timestamp.parse::<jiff::Timestamp>().ok())
        .is_some_and(|timestamp| timestamp >= fresh_after)
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        reason = "fixture setup failures and assertions are test failures"
    )]

    use std::collections::BTreeMap;

    use super::{
        LastSeen, Seen, WorkspaceActivity, last_seen, load, record_observation, workspace_key,
    };
    use crate::commands::claim::Identity;
    use crate::config::test_support::{EnvironmentGuard, environment_lock};
    use crate::ids::{UpstreamName, WorkspaceName};
    use crate::store::{Claim, OwnerKind, default_state_path};

    fn ts(raw: &str) -> jiff::Timestamp {
        raw.parse().expect("valid timestamp")
    }

    fn claim(owner: &str, kind: OwnerKind, started: &str) -> Claim {
        Claim {
            repo: "a".to_owned(),
            branch: "feat/x".to_owned(),
            owner: owner.to_owned(),
            kind,
            why: "work".to_owned(),
            started: started.to_owned(),
            files: Vec::new(),
            place: None,
            boot: None,
            machine: None,
            ledger_commit: None,
        }
    }

    /// A jj workspace directory named `feat-x`, with a subdirectory to stand in.
    fn workspace(home: &tempfile::TempDir) -> std::path::PathBuf {
        let root = home.path().join("feat-x");
        std::fs::create_dir_all(root.join(".jj")).expect("create workspace marker");
        std::fs::create_dir_all(root.join("src")).expect("create a subdirectory");
        root
    }

    #[test]
    fn a_workspace_key_is_the_bound_repository_and_the_workspace_directory_name() {
        // The caller binds; this only names the workspace `cwd` is inside.
        let home = tempfile::tempdir().expect("create home");
        let root = workspace(&home);
        let repo = UpstreamName::new("a");

        assert_eq!(
            workspace_key(Some(&repo), &root.join("src")).as_deref(),
            Some("a/feat-x")
        );
        assert_eq!(workspace_key(None, &root.join("src")), None);
        assert_eq!(workspace_key(Some(&repo), home.path()), None);
    }

    #[test]
    fn an_observation_records_the_workspace_of_the_bound_repository() {
        let _lock = environment_lock();
        let environment = EnvironmentGuard::capture(&["KNIVES_CONFIG_HOME"]);
        let home = tempfile::tempdir().expect("create config home");
        environment.set(
            "KNIVES_CONFIG_HOME",
            home.path().to_str().expect("utf-8 path"),
        );
        let cwd = workspace(&home);
        let identity = Identity {
            owner: "agent-one".to_owned(),
            kind: OwnerKind::HarnessSession,
        };

        record_observation(Some(&UpstreamName::new("a")), &cwd, &identity);

        let seen = load();
        assert!(seen.workspaces.contains_key("a/feat-x"), "was: {seen:?}");
        assert!(
            seen.owners
                .get(&OwnerKind::HarnessSession)
                .is_some_and(|owners| owners.contains_key("agent-one")),
            "was: {seen:?}"
        );
    }

    #[test]
    fn last_seen_is_the_newest_of_the_three_streams() {
        let claim = claim(
            "agent-one",
            OwnerKind::HarnessSession,
            "2026-01-01T00:00:00Z",
        );
        let activity = WorkspaceActivity {
            moves: BTreeMap::from([(WorkspaceName::new("feat-x"), ts("2026-01-01T00:00:00Z"))]),
            horizon: None,
        };
        let seen = Seen {
            owners: BTreeMap::from([(
                OwnerKind::HarnessSession,
                BTreeMap::from([("agent-one".to_owned(), "2026-01-03T00:00:00Z".to_owned())]),
            )]),
            workspaces: BTreeMap::from([(
                "a/feat-x".to_owned(),
                "2026-01-02T00:00:00Z".to_owned(),
            )]),
        };

        assert_eq!(
            last_seen(&claim, &activity, &seen),
            LastSeen::At(ts("2026-01-03T00:00:00Z"))
        );
    }

    #[test]
    fn an_observation_of_the_same_string_under_another_kind_is_a_stranger() {
        let claim = claim(
            "agent-one",
            OwnerKind::HarnessSession,
            &jiff::Timestamp::now().to_string(),
        );
        let activity = WorkspaceActivity::default();
        let seen = Seen {
            owners: BTreeMap::from([(
                OwnerKind::WorkspaceDerived,
                BTreeMap::from([("agent-one".to_owned(), jiff::Timestamp::now().to_string())]),
            )]),
            workspaces: BTreeMap::new(),
        };

        assert_eq!(
            last_seen(&claim, &activity, &seen),
            LastSeen::NoneSinceClaim
        );
    }

    #[test]
    fn full_coverage_with_no_sighting_is_none_since_claim() {
        let claim = claim(
            "agent-one",
            OwnerKind::HarnessSession,
            &jiff::Timestamp::now().to_string(),
        );

        assert_eq!(
            last_seen(&claim, &WorkspaceActivity::default(), &Seen::default()),
            LastSeen::NoneSinceClaim
        );
    }

    #[test]
    fn an_exhausted_window_is_reported_as_a_window_not_as_never() {
        let bounded_claim = claim(
            "agent-one",
            OwnerKind::HarnessSession,
            "2026-01-01T00:00:00Z",
        );
        let activity = WorkspaceActivity {
            moves: BTreeMap::new(),
            horizon: Some(ts("2026-01-02T00:00:00Z")),
        };

        assert_eq!(
            last_seen(&bounded_claim, &activity, &Seen::default()),
            LastSeen::NoneWithinWindow
        );
        let expired_claim = claim(
            "agent-one",
            OwnerKind::HarnessSession,
            &jiff::Timestamp::now()
                .checked_sub(jiff::SignedDuration::from_hours(91 * 24))
                .expect("91 days is within Jiff's timestamp range")
                .to_string(),
        );
        assert_eq!(
            last_seen(
                &expired_claim,
                &WorkspaceActivity::default(),
                &Seen::default()
            ),
            LastSeen::NoneWithinWindow
        );
    }

    #[test]
    fn an_os_user_identity_is_never_recorded() {
        let _lock = environment_lock();
        let environment = EnvironmentGuard::capture(&["KNIVES_CONFIG_HOME"]);
        let home = tempfile::tempdir().expect("create config home");
        environment.set(
            "KNIVES_CONFIG_HOME",
            home.path().to_str().expect("utf-8 path"),
        );
        let cwd = workspace(&home);

        record_observation(
            Some(&UpstreamName::new("a")),
            &cwd,
            &Identity {
                owner: "terminal-user".to_owned(),
                kind: OwnerKind::OsUser,
            },
        );

        assert!(load().owners.is_empty());
    }

    #[test]
    fn a_fresh_observation_is_throttled() {
        let _lock = environment_lock();
        let environment = EnvironmentGuard::capture(&["KNIVES_CONFIG_HOME"]);
        let home = tempfile::tempdir().expect("create config home");
        environment.set(
            "KNIVES_CONFIG_HOME",
            home.path().to_str().expect("utf-8 path"),
        );
        let cwd = workspace(&home);
        let identity = Identity {
            owner: "agent-one".to_owned(),
            kind: OwnerKind::HarnessSession,
        };

        record_observation(Some(&UpstreamName::new("a")), &cwd, &identity);
        let path = default_state_path().with_file_name("seen.json");
        let first = std::fs::read_to_string(&path).expect("first observation persisted");
        record_observation(Some(&UpstreamName::new("a")), &cwd, &identity);
        let second = std::fs::read_to_string(&path).expect("second observation persisted");

        assert_eq!(first, second, "a fresh sighting must not rewrite seen.json");
    }

    #[test]
    fn recording_an_observation_prunes_entries_older_than_ninety_days() {
        let _lock = environment_lock();
        let environment = EnvironmentGuard::capture(&["KNIVES_CONFIG_HOME"]);
        let home = tempfile::tempdir().expect("create config home");
        environment.set(
            "KNIVES_CONFIG_HOME",
            home.path().to_str().expect("utf-8 path"),
        );
        let cwd = workspace(&home);
        let stale = jiff::Timestamp::now()
            .checked_sub(jiff::SignedDuration::from_hours(91 * 24))
            .expect("91 days is within Jiff's timestamp range")
            .to_string();
        let path = default_state_path().with_file_name("seen.json");
        std::fs::write(
            &path,
            serde_json::to_string(&Seen {
                owners: BTreeMap::from([(
                    OwnerKind::HarnessSession,
                    BTreeMap::from([("stale-owner".to_owned(), stale.clone())]),
                )]),
                workspaces: BTreeMap::from([("a/stale-workspace".to_owned(), stale)]),
            })
            .expect("serialize stale observations"),
        )
        .expect("write stale observations");

        record_observation(
            Some(&UpstreamName::new("a")),
            &cwd,
            &Identity {
                owner: "agent-one".to_owned(),
                kind: OwnerKind::HarnessSession,
            },
        );

        let seen = load();
        assert!(
            !seen
                .owners
                .get(&OwnerKind::HarnessSession)
                .is_some_and(|owners| owners.contains_key("stale-owner")),
            "was: {seen:?}"
        );
        assert!(
            !seen.workspaces.contains_key("a/stale-workspace"),
            "was: {seen:?}"
        );
    }

    #[test]
    fn a_sightings_rename_that_cannot_write_says_why() {
        use std::os::unix::fs::PermissionsExt as _;
        // Given: a sidecar holding a sighting under a former name, in a
        // directory nothing new can be created in once its lock file exists.
        let home = tempfile::tempdir().expect("create config home");
        let path = home.path().join("seen.json");
        std::fs::write(
            &path,
            r#"{"workspaces": {"demo/feat-x": "2026-01-01T00:00:00Z"}}"#,
        )
        .expect("write sightings");
        std::fs::write(home.path().join("seen.lock"), "").expect("create the lock file");
        let mode = |bits| std::fs::Permissions::from_mode(bits);
        std::fs::set_permissions(home.path(), mode(0o555)).expect("make read-only");
        if tempfile::NamedTempFile::new_in(home.path()).is_ok() {
            // Root writes anywhere: nothing here can fail.
            std::fs::set_permissions(home.path(), mode(0o755)).expect("restore");
            return;
        }
        let former =
            crate::config::FormerNames::from([("demo".to_owned(), UpstreamName::new("acme/demo"))]);

        // When: the migration renames it.
        let error = super::rename_workspaces(&path, &former);
        std::fs::set_permissions(home.path(), mode(0o755)).expect("restore");

        // Then: the error names the file and the cause.
        let error = error.expect_err("the write fails").to_string();
        assert!(
            error.contains("seen.json") && error.contains("Permission denied"),
            "was: {error}"
        );
    }
}
