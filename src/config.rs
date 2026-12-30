//! The registry of managed repositories.
//!
//! Everything user-specific is configuration. No user, organisation, or
//! repository name appears in this crate; remotes are addressed by role.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ids::{BookmarkRef, ReleaseScheme, RepoName, SeriesName, UpstreamName};

#[cfg(test)]
#[allow(
    clippy::redundant_pub_crate,
    reason = "crate-visible test helpers are consumed from sibling test modules"
)]
pub(crate) mod test_support {
    use std::ffi::OsString;
    use std::sync::{Mutex, MutexGuard};

    use crate::commands::claim::HARNESS_SESSION_VARIABLES;

    static ENVIRONMENT_LOCK: Mutex<()> = Mutex::new(());

    /// Serializes every test that touches the process environment — in either
    /// direction. Tests that MUTATE variables (`PATH`, `HOME`, `KNIVES_*`)
    /// hold it while an [`EnvironmentGuard`] is live, and tests that SPAWN
    /// subprocesses hold it for their whole body: a spawn resolves its binary
    /// through `PATH` and inherits the environment at that instant, so an
    /// unlocked spawn racing a mutator fails in ways that look like the
    /// production code flaking (measured: `git`/`jj` fixtures in the hook and
    /// sync tests, 3 failures in 50 parallel suite runs). A test whose result
    /// needs no child to be starting meanwhile holds it too: from its fork to
    /// its exec a child holds a copy of every file this process has open.
    pub(crate) fn environment_lock() -> MutexGuard<'static, ()> {
        ENVIRONMENT_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `jj` in `path`, which must succeed. Identity comes from the
    /// environment, not `config set --repo`: a repo-level write mints a
    /// `config-id` and a directory under `$XDG_CONFIG_HOME/jj/repos/` that
    /// outlives the temporary repository.
    pub(crate) fn run_jj(path: &std::path::Path, args: &[&str]) {
        let output = std::process::Command::new("jj")
            .current_dir(path)
            .args(args)
            .env("JJ_USER", "knives tests")
            .env("JJ_EMAIL", "tests@example.invalid")
            .output()
            .expect("run jj test fixture command");
        assert!(
            output.status.success(),
            "jj {} failed:\nstdout:\n{}\nstderr:\n{}",
            args.join(" "),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    #[derive(Debug)]
    pub(crate) struct EnvironmentGuard {
        values: Vec<(&'static str, Option<OsString>)>,
    }

    impl EnvironmentGuard {
        pub(crate) fn capture(names: &[&'static str]) -> Self {
            Self {
                values: names
                    .iter()
                    .map(|name| (*name, std::env::var_os(name)))
                    .collect(),
            }
        }

        fn assert_captures(&self, name: &str) {
            assert!(
                self.values.iter().any(|(captured, _)| *captured == name),
                "{name} was not captured"
            );
        }

        pub(crate) fn set(&self, name: &str, value: &str) {
            self.assert_captures(name);
            unsafe { std::env::set_var(name, value) };
        }

        pub(crate) fn remove(&self, name: &str) {
            self.assert_captures(name);
            unsafe { std::env::remove_var(name) };
        }
    }

    impl Drop for EnvironmentGuard {
        fn drop(&mut self) {
            for (name, value) in &self.values {
                match value {
                    Some(value) => unsafe { std::env::set_var(name, value) },
                    None => unsafe { std::env::remove_var(name) },
                }
            }
        }
    }

    /// The environment of a shell no harness names a session in: each of
    /// `HARNESS_SESSION_VARIABLES` captured and removed, and each of `others`
    /// captured, all restored when the guard drops. A test of one harness
    /// variable names it in `others` too, so that, were the list to lose it,
    /// the test fails on the identity it resolves rather than on the guard.
    pub(crate) fn no_harness_session(others: &[&'static str]) -> EnvironmentGuard {
        let names: Vec<&'static str> = HARNESS_SESSION_VARIABLES
            .iter()
            .chain(others)
            .copied()
            .collect();
        let environment = EnvironmentGuard::capture(&names);
        for name in HARNESS_SESSION_VARIABLES {
            environment.remove(name);
        }
        environment
    }
}

/// What a remote is for, rather than what it is called.
///
/// An enum, so an unknown role cannot be requested and no runtime lookup error
/// is needed. `Release` is optional and falls back to `Origin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    /// The repository we contribute to. Fetch only, including pull refs.
    Upstream,
    /// Where our branches get pushed.
    Origin,
    /// Where dated releases get pushed. Defaults to [`Role::Origin`].
    Release,
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::Upstream => "upstream",
            Self::Origin => "origin",
            Self::Release => "release",
        };
        f.write_str(text)
    }
}

/// One repository as the registry describes it: identity, remotes by role,
/// policy. Where its checkout lives on this machine is not registry content;
/// [`crate::bind`] finds it by its remotes.
///
/// `upstream` and `origin` are required by the type, so a registry missing
/// either fails to parse rather than failing later at the first query. A key
/// this type does not read is not refused: [`load`] names it in a warning and
/// ignores it, so a shared registry can carry a key a newer knives reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoEntry {
    pub upstream: String,
    pub origin: String,
    /// Upstream's trunk: the branch we fork from, measure landed against, and
    /// target pull requests at. Defaults to "main". Configurable because not
    /// every upstream calls its default branch `main`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_branch: Option<String>,
    /// A command whose output ends in the number of tests, used to check that a
    /// release cut did not drop a branch's tests.
    ///
    /// Per repo because counting tests is repo-specific: there is no portable
    /// way to ask an arbitrary project how many tests it has. Absent means the
    /// check is reported as not configured, never as passed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_count_command: Option<String>,
    /// Forge slugs for repositories that pin this repo's releases, so
    /// pinned-versus-newest can be answered without local checkouts.
    ///
    /// A list, because a fork can be consumed by several things at once and they can sit
    /// on different releases. Local checkouts are deliberately not persisted here: pass
    /// them with `--consumer` for a one-off scan.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub consumers: Vec<String>,
    /// Where this repository's branch workspaces live. Absent, they sit beside
    /// the found checkout: the `<name>/default` layout, where each workspace is
    /// a sibling of `default`.
    ///
    /// Set it for a checkout at `~/<name>`: with no `default` leaf there is no
    /// room for siblings, and each branch would land in `~` itself. A
    /// preference, valid on every machine: `~` expands, and a relative value is
    /// taken from the config directory, not the checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspaces: Option<PathBuf>,
    /// Identifiers an upstream-bound diff must not add: our org, our product,
    /// our hosts. `knives audit` reports every added line that names one;
    /// branches stated `--fork-only` are exempt. Case-insensitive substrings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forbidden: Vec<String>,
    /// The `<owner>/<name>` of the repository this fork's ledger belongs to:
    /// what carries its entries between machines. A machine shares the fork's
    /// ledger through the git repository at its ledger root whose `origin` is
    /// that repository ([`crate::ledger_sweep::destinations`]). Absent, the
    /// fork's ledger is not shared and stays on each machine that writes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger: Option<String>,
    /// Named release series beside the default one, keyed by series name. The
    /// entry's own `base` is the default series; each named series has its own
    /// base and its own dated cuts, `release/<series>/YYYY-MM-DD[.N|-<label>]`,
    /// so one fork can carry releases on two bases at once. Absent, the fork
    /// has the default series only.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub series: BTreeMap<String, SeriesEntry>,
    /// The series the release verbs act on: set by [`RepoEntry::for_series`]
    /// for one command, never read from or written to the registry. `None`
    /// is the default series, and every reader that is not a release verb
    /// sees that.
    #[serde(skip)]
    pub selected_series: Option<SeriesName>,
}

/// Which remote holds a series' base branch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BaseRemote {
    /// Upstream's own branch, as the entry's `base` is.
    #[default]
    Upstream,
    /// A branch of our fork, such as a frozen backport line upstream does not have.
    Origin,
}

impl BaseRemote {
    pub const fn role(self) -> Role {
        match self {
            Self::Upstream => Role::Upstream,
            Self::Origin => Role::Origin,
        }
    }

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde's skip_serializing_if passes the field by reference"
    )]
    const fn is_upstream(&self) -> bool {
        matches!(self, Self::Upstream)
    }
}

/// The remote that publishes a series' release bookmarks and retained writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PublishRemote {
    Origin,
    Release,
}

impl PublishRemote {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Origin => "origin",
            Self::Release => "release",
        }
    }
}

/// One named release series and its base and publish roles. Unknown keys are
/// named in a warning and ignored, as in [`RepoEntry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesEntry {
    /// The branch this series' members fork from and its cuts are measured
    /// against, as the entry's `base` is for the default series.
    pub base: String,
    /// The remote holding `base`. Defaults to upstream.
    #[serde(default, skip_serializing_if = "BaseRemote::is_upstream")]
    pub base_remote: BaseRemote,
    /// Overrides the repository's publish remote for this series.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish_remote: Option<PublishRemote>,
}

impl RepoEntry {
    /// An entry with the two required remotes and every option unset.
    pub fn new(upstream: impl Into<String>, origin: impl Into<String>) -> Self {
        Self {
            upstream: upstream.into(),
            origin: origin.into(),
            base: None,
            release: None,
            release_branch: None,
            test_count_command: None,
            consumers: Vec::new(),
            workspaces: None,
            forbidden: Vec::new(),
            ledger: None,
            series: BTreeMap::new(),
            selected_series: None,
        }
    }

    /// This entry with `series` selected for the release verbs: its base is
    /// the trunk they measure against, and its cuts are the releases they
    /// act on. The error names the series the entry has.
    pub fn for_series(&self, series: &str) -> Result<Self, String> {
        if !self.series.contains_key(series) {
            let known: Vec<&str> = self.series.keys().map(String::as_str).collect();
            return Err(if known.is_empty() {
                format!("no release series {series:?}: this entry has only its default series")
            } else {
                format!(
                    "no release series {series:?}: this entry has the default series and {}",
                    known.join(", ")
                )
            });
        }
        Ok(Self {
            selected_series: Some(SeriesName::new(series)),
            ..self.clone()
        })
    }

    /// The selected series and its entry, or `None` for the default series.
    fn selected(&self) -> Option<(&SeriesName, &SeriesEntry)> {
        let name = self.selected_series.as_ref()?;
        self.series.get(name.as_str()).map(|series| (name, series))
    }

    /// The remote for a role. Total: every role resolves.
    pub fn remote(&self, role: Role) -> &str {
        match role {
            Role::Upstream => &self.upstream,
            Role::Origin => &self.origin,
            Role::Release => self.release.as_deref().unwrap_or(&self.origin),
        }
    }

    /// The name this fork's ledger directory and its state are kept under:
    /// `<owner>/<name>` of its `upstream`, lowercased, so every machine keys
    /// them alike whatever its registry calls the fork or however it spells
    /// the owner. [`crate::ledger::default_ledger_path`] says why the case
    /// goes.
    ///
    /// An `upstream` that is not a forge URL (a filesystem path) names no
    /// repository another machine could share, and the fork is kept under its
    /// registry `key`, as spelled.
    pub fn upstream_name(&self, key: &str) -> UpstreamName {
        UpstreamName::new(
            crate::remote_url::remote_slug(&self.upstream)
                .map_or_else(|| key.to_owned(), str::to_ascii_lowercase),
        )
    }

    /// The branch upstream treats as its trunk: what we fork from, measure
    /// landed against, and target pull requests at. One field, not two, because
    /// no repo we manage has ever split them; `base` keeps its name for
    /// compatibility with existing registries.
    ///
    /// With a series selected ([`RepoEntry::for_series`]) it is that series'
    /// base instead: everything a release verb measures against the trunk, it
    /// measures against the series' base.
    pub fn trunk(&self) -> &str {
        self.selected()
            .map_or_else(|| self.default_trunk(), |(_, series)| series.base.as_str())
    }

    /// The default series' trunk, whichever series is selected.
    pub fn default_trunk(&self) -> &str {
        self.base.as_deref().unwrap_or("main")
    }

    /// The remote [`RepoEntry::trunk`] is read from: upstream, unless the
    /// selected series' base is a branch of our fork.
    pub fn trunk_remote(&self) -> Role {
        self.selected()
            .map_or(Role::Upstream, |(_, series)| series.base_remote.role())
    }

    /// How releases are named: the selected series' dated cuts, else derived
    /// from `release_branch`.
    pub fn release_scheme(&self) -> ReleaseScheme {
        if let Some((name, _)) = self.selected() {
            return ReleaseScheme::Series(name.clone());
        }
        self.release_branch
            .as_deref()
            .map_or(ReleaseScheme::Dated, |name| {
                ReleaseScheme::Fixed(crate::ids::BranchName::new(name))
            })
    }

    /// The dated cuts the selected series owns, which the reaper and the
    /// superseded-cut readers enumerate. A fixed entry's default series still
    /// owns `release/YYYY-MM-DD[.N|-<label>]`: those are its leftover dated
    /// cuts from before it moved to a fixed branch, and they are reaped as on
    /// any entry.
    pub fn dated_scheme(&self) -> ReleaseScheme {
        match self.release_scheme() {
            ReleaseScheme::Fixed(_) => ReleaseScheme::Dated,
            scheme => scheme,
        }
    }

    /// Every release series of this entry: the default one first, then each
    /// named series in name order. Each is the entry as that series selects it.
    pub fn all_series(&self) -> Vec<Self> {
        let default = Self {
            selected_series: None,
            ..self.clone()
        };
        std::iter::once(default)
            .chain(self.series.keys().map(|name| Self {
                selected_series: Some(SeriesName::new(name.as_str())),
                ..self.clone()
            }))
            .collect()
    }

    /// The selected series as a person reads it: `series 9.2 (base
    /// v9.2+typewise-isomorphism@origin)`, or `default series (base v9.3@upstream)`.
    pub fn series_label(&self) -> String {
        let base = self.trunk_ref();
        self.selected_series.as_ref().map_or_else(
            || format!("default series (base {base})"),
            |name| format!("series {name} (base {base})"),
        )
    }

    /// The trunk's remote view, e.g. `dev@upstream`, or a series' base on the
    /// remote that holds it.
    ///
    /// Every landed probe and fork point measures against this, never the local
    /// trunk: our fork's trunk answers about the wrong repository. A series
    /// whose base is our fork's branch measures against that branch on origin.
    pub fn trunk_ref(&self) -> String {
        format!("{}@{}", self.trunk(), self.trunk_remote())
    }

    /// Every series' base by name: the default trunk, then each named series'
    /// base. None of them is ever a member branch of any series.
    pub fn bases(&self) -> Vec<&str> {
        std::iter::once(self.default_trunk())
            .chain(self.series.values().map(|series| series.base.as_str()))
            .collect()
    }

    /// What `branch` is when it is no member branch of this fork: a base its
    /// members fork from, a release, or a fetched pull request head. `None`
    /// for a branch that can be a member: what `knives status` gives a row.
    pub fn non_member(&self, branch: &crate::ids::BranchName) -> Option<NonMember> {
        if self.bases().contains(&branch.as_str()) {
            Some(NonMember::Base)
        } else if crate::ids::is_release_name(branch, &self.release_scheme())
            || crate::ids::is_release_name(branch, &self.dated_scheme())
        {
            Some(NonMember::Release)
        } else if crate::ids::pull_number_from_bookmark(branch.as_str()).is_some() {
            Some(NonMember::PullHead)
        } else {
            None
        }
    }

    /// The `immutable_heads()` this fork runs under: jj's `trunk()` and
    /// `tags()`, the trunk by name on every remote knives knows — upstream,
    /// origin, and the release remote when one is configured — the fork's
    /// release branch on each remote it is published to, and every tag fetched
    /// from upstream.
    ///
    /// A published release, its tag and the release branch on the remote that
    /// publishes it, is pinned with everything beneath it, so no hand command
    /// (`jj restore --into`, `jj squash --into`, `jj rebase`) rewrites it: such a
    /// rewrite stays local, but every bookmark on the rewritten commits moves to
    /// the copies, and work pushed from them then carries a release nobody
    /// published. `knives release rebase`, which must move members beneath an
    /// old tagged release and the release itself, checks its one move under
    /// [`Self::rebase_immutable_heads`] instead, as `jj rebase -b` checks the
    /// roots it moves, behind its own checks, and restores every pushed or
    /// published name it moved; it does so only where the checkout states
    /// this rule as `knives start` wrote it.
    ///
    /// A dated or series cut (`release/<date>`) is pinned once it is tagged,
    /// and knives does not tag a cut: the fork's publishing step does. Its
    /// pushed name is not pinned, because a reap leaves superseded cuts that a
    /// fetch brings back, and pinning them would wall every hand rebase of a
    /// member beneath one.
    ///
    /// jj's default also adds `untracked_remote_bookmarks()`. In a fork, such a
    /// ref is a superseded release cut a fetch re-materialized or another
    /// fork's pull request head, and freezing its ancestors would refuse every
    /// routine `jj rebase` of a member whose old tip sits under one.
    ///
    /// Upstream's tags are pinned by where they were fetched from,
    /// `remote_tags(remote=exact:"upstream")`, since a fetch may leave them
    /// remote-only and most sit off upstream's trunk (oh-my-pi had 457).
    ///
    /// The trunks are named outright because `trunk()` need not resolve to them:
    /// `jj git clone` pins the alias to `<trunk>@origin`, and the default picks
    /// whichever trunk-named ref is newest. Each remote is named, never
    /// `remote_bookmarks(exact:"<trunk>")` alone, which also matches the `@git`
    /// export of whatever the local bookmark points at. `knives start` writes
    /// this into the repository's jj config; knives' own in-process rewrites keep
    /// jj's default pins (`jj::assert_mutable`).
    pub fn immutable_heads(&self) -> String {
        self.rule(true)
    }

    /// The `immutable_heads()` `knives release rebase` checks its move under:
    /// [`Self::immutable_heads`] without `tags()` and the release
    /// branch, so the fork's members and releases move while the trunks, the
    /// series bases and upstream's tags stay pinned.
    pub fn rebase_immutable_heads(&self) -> String {
        self.rule(false)
    }

    /// The rule, with the fork's published releases pinned when `published`.
    fn rule(&self, published: bool) -> String {
        let trunk = revset_literal(self.default_trunk());
        let mut remotes = vec![Role::Upstream, Role::Origin];
        if self.has_split_release() {
            remotes.push(Role::Release);
        }
        let bookmarks = |name: &str, remote: &str| {
            format!(
                "remote_bookmarks(exact:{name}, exact:{})",
                revset_literal(remote)
            )
        };
        // The release branch is pinned on each remote a release is published to.
        let releases: Vec<String> = self
            .release_branch
            .iter()
            .filter(|_| published)
            .flat_map(|branch| {
                let branch = revset_literal(branch);
                remotes
                    .iter()
                    .filter(|remote| **remote != Role::Upstream)
                    .map(move |remote| bookmarks(&branch, &remote.to_string()))
            })
            .collect();
        // A named series' base is pinned on the remote that holds it, for the
        // same reason as the trunk: a release rebase of that series rebuilds
        // its members, never the base they stand on.
        let pinned: Vec<String> = remotes
            .iter()
            .map(|remote| bookmarks(&trunk, &remote.to_string()))
            .chain(self.series.values().map(|series| {
                bookmarks(
                    &revset_literal(&series.base),
                    &series.base_remote.role().to_string(),
                )
            }))
            .chain(releases)
            .collect();
        format!(
            "trunk() | {}{} | remote_tags(remote=exact:{})",
            if published { "tags() | " } else { "" },
            pinned.join(" | "),
            revset_literal(&Role::Upstream.to_string())
        )
    }

    /// The branch a pull request from this repo should target.
    ///
    /// Kept for existing PR-base callers; trunk is the branch they target.
    pub fn default_base(&self) -> &str {
        self.trunk()
    }

    /// Whether release publishing has a remote distinct from the origin fork.
    ///
    /// A configured `release` URL equal to `origin` is an explicit spelling of
    /// the default topology, not a second role. Roles name ref ownership, so
    /// every downstream release decision must continue to use origin there.
    pub fn has_split_release(&self) -> bool {
        self.release
            .as_deref()
            .is_some_and(|release| release != self.origin.as_str())
    }

    fn default_publish_remote(&self) -> PublishRemote {
        if self.has_split_release() {
            PublishRemote::Release
        } else {
            PublishRemote::Origin
        }
    }

    fn selected_publish_remote(&self) -> PublishRemote {
        self.selected()
            .and_then(|(_, series)| series.publish_remote)
            .unwrap_or_else(|| self.default_publish_remote())
    }

    /// Where release verbs for the selected series publish their writes.
    pub fn publish_remote(&self) -> &'static str {
        self.selected_publish_remote().as_str()
    }

    pub(crate) fn publish_url(&self) -> &str {
        match self.selected_publish_remote() {
            PublishRemote::Release => self.remote(Role::Release),
            PublishRemote::Origin => self.remote(Role::Origin),
        }
    }

    /// The override named by `release/<series>/…`, independent of which
    /// series is selected for a command.
    pub(crate) fn series_publish_override(&self, release: &str) -> Option<PublishRemote> {
        let (series, _) = release
            .strip_prefix(crate::ids::RELEASE_PREFIX)?
            .split_once('/')?;
        self.series.get(series)?.publish_remote
    }

    pub(crate) fn publish_remote_for_release(&self, release: &str) -> PublishRemote {
        self.series_publish_override(release)
            .unwrap_or_else(|| self.default_publish_remote())
    }

    /// Each remote used by at least one series, starting with the default's.
    pub(crate) fn publish_remotes(&self) -> impl Iterator<Item = PublishRemote> {
        let default = self.default_publish_remote();
        let also_origin = default == PublishRemote::Release
            && self
                .series
                .values()
                .any(|series| series.publish_remote == Some(PublishRemote::Origin));
        std::iter::once(default).chain(also_origin.then_some(PublishRemote::Origin))
    }

    /// The name of the remote that publishes `release`, for a caller
    /// outside this module ([`Self::publish_remote_for_release`]).
    pub fn publish_remote_for_release_name(&self, release: &str) -> &'static str {
        self.publish_remote_for_release(release).as_str()
    }

    pub(crate) fn is_our_dated_cut(&self, reference: &BookmarkRef) -> bool {
        let remote = self.publish_remote_for_release(reference.branch().as_str());
        crate::ids::is_our_dated_cut(reference, remote.as_str())
    }

    /// Whether [`RepoEntry::ledger`] names the repository `slug`, an
    /// `<owner>/<name>` spelled as its [`repository_slug`]: letter case and
    /// a `.git` suffix do not matter, as they do not for any repository
    /// knives compares, and [`load`] keeps the ledger in that spelling too.
    /// `false` for a fork whose ledger is not shared.
    pub fn shares_ledger_with(&self, slug: &str) -> bool {
        self.ledger.as_deref() == Some(slug)
    }
}

/// A branch of a fork that is no member branch ([`RepoEntry::non_member`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonMember {
    /// A base the fork's members fork from: the trunk or a series' base.
    Base,
    /// A release of the fork.
    Release,
    /// A fetched pull request head, `pr-<n>`.
    PullHead,
}

impl fmt::Display for NonMember {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Base => "a base",
            Self::Release => "a release",
            Self::PullHead => "a fetched pull request head",
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustRules {
    /// Repositories trusted for guidance by identity: `owner/repo`, matched
    /// against any remote of a checkout, case-insensitively, `.git` stripped
    /// from both sides.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
    /// Directory subtrees whose repositories are all trusted for guidance.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roots: Vec<PathBuf>,
    /// Forge owners whose repositories are trusted for guidance, matched
    /// against every remote URL of a checkout case-insensitively.
    ///
    /// SECURITY: matches SELF-DECLARED remote URLs read from the candidate
    /// checkout's own jj or git configuration — not forge-authenticated; any
    /// cloned repo can claim any owner; grants guidance-as-data injection only,
    /// never fork-command access; prefer roots when in doubt. Remotes are read
    /// from the nearest repository root only, so a directory nested inside a
    /// checkout cannot inherit the enclosing checkout's identity.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owners: Vec<String>,
}

impl TrustRules {
    pub const fn is_empty(&self) -> bool {
        self.repos.is_empty() && self.roots.is_empty() && self.owners.is_empty()
    }

    /// Whether `roots` contains `root` (canonicalised, component-wise). Decided
    /// from the path alone: it needs no remotes.
    pub fn contains_root(&self, root: &Path) -> bool {
        // Trust roots are tilde-expanded at load but can be symlinked; compare
        // canonical paths when possible so a real checkout under one is not missed.
        self.roots.iter().any(|configured| {
            let trusted = configured
                .canonicalize()
                .unwrap_or_else(|_| configured.clone());
            root.strip_prefix(&trusted).is_ok()
        })
    }

    /// Whether `owners` matches any remote's owner segment, or `repos` any
    /// remote's `owner/repo` slug.
    pub fn grants_by_remotes(&self, remotes: &BTreeMap<String, String>) -> bool {
        remotes.values().any(|url| {
            let owned = crate::remote_url::url_owner(url).is_some_and(|owner| {
                self.owners
                    .iter()
                    .any(|trusted| trusted.eq_ignore_ascii_case(owner))
            });
            let listed = crate::remote_url::remote_slug(url).is_some_and(|slug| {
                self.repos.iter().any(|trusted| {
                    trusted
                        .strip_suffix(".git")
                        .unwrap_or(trusted)
                        .eq_ignore_ascii_case(slug)
                })
            });
            owned || listed
        })
    }
}

/// A canonical repository root eligible to provide agent guidance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuidanceRoot {
    pub name: String,
    pub root: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registry {
    #[serde(default)]
    pub repos: BTreeMap<String, RepoEntry>,
    /// Which repositories' instructions the hook injects as guidance. Decided
    /// by remote identity or by subtree, never by a fork entry.
    #[serde(default, skip_serializing_if = "TrustRules::is_empty")]
    pub trust: TrustRules,
}

impl Registry {
    pub fn get(&self, name: &RepoName) -> Option<&RepoEntry> {
        self.repos.get(name.as_str())
    }

    pub fn is_empty(&self) -> bool {
        self.repos.is_empty()
    }

    pub fn names(&self) -> impl Iterator<Item = RepoName> + '_ {
        self.repos.keys().map(|name| RepoName::new(name.clone()))
    }

    /// The name the fork `text` names is kept under: `text` is its registry
    /// key, or its [`RepoEntry::upstream_name`] in any letter case.
    pub fn resolve(&self, text: &str) -> Option<UpstreamName> {
        self.repos.get_key_value(text).map_or_else(
            || {
                self.repos.iter().find_map(|(key, entry)| {
                    let upstream = entry.upstream_name(key);
                    upstream
                        .as_str()
                        .eq_ignore_ascii_case(text)
                        .then_some(upstream)
                })
            },
            |(key, entry)| Some(entry.upstream_name(key)),
        )
    }

    /// The fork kept under `upstream` ([`RepoEntry::upstream_name`]): how a
    /// ledger statement names a fork, the one spelling every machine's
    /// registry agrees on. A registry key is not looked up, since another
    /// machine's registry may give it to another fork.
    pub fn kept_under(&self, upstream: &UpstreamName) -> Option<&RepoEntry> {
        self.repos
            .iter()
            .find_map(|(key, entry)| (entry.upstream_name(key) == *upstream).then_some(entry))
    }

    /// Each registry key that is not the name its fork's ledger and state are
    /// kept under, with that name: what an older knives, which kept them
    /// under the registry key, left for `knives ledger migrate` to rename. A
    /// fork whose upstream is a filesystem path is kept under its key still,
    /// and is not listed.
    pub fn former_names(&self) -> FormerNames {
        self.repos
            .iter()
            .filter_map(|(key, entry)| {
                let upstream = entry.upstream_name(key);
                (upstream.as_str() != key).then(|| (key.clone(), upstream))
            })
            .collect()
    }
}

/// Each registry key an older knives kept a fork's ledger and state under,
/// with the name they are kept under now ([`Registry::former_names`]).
pub type FormerNames = BTreeMap<String, UpstreamName>;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("reading {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path} is not a valid registry: {source}")]
    Parse {
        path: PathBuf,
        source: Box<toml::de::Error>,
    },
    #[error("{path} is not a valid registry: {detail}")]
    Invalid { path: PathBuf, detail: String },
}

/// Expand `~` and resolve a relative registry path against the config home.
///
/// With no home directory `~` stays as written; the caller that needs it
/// reports the missing home.
pub fn expand_registry_path(path: &Path, config_home: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if text == "~" {
        return home_dir().unwrap_or_else(|| path.to_owned());
    }
    if let Some(rest) = text.strip_prefix("~/") {
        return home_dir().map_or_else(|| path.to_owned(), |home| home.join(rest));
    }
    if path.is_absolute() {
        return path.to_owned();
    }
    config_home.join(path)
}

/// `$HOME`: the scan root for finding checkouts, and what `~` expands to.
///
/// `None` when unset or empty — the scan callers refuse rather than scanning
/// `/`. No password-database fallback: the refusal says `HOME is not set`, and
/// a fallback would make it unreachable on any machine with a passwd entry.
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// What the scan callers print when [`home_dir`] is `None`.
pub const NO_HOME: &str = "HOME is not set; knives scans $HOME for checkouts";

/// The directory holding the registry, the state file and the ledger.
///
/// `KNIVES_CONFIG_HOME` wins over `XDG_CONFIG_HOME` so this tool can be pointed
/// elsewhere without moving every other tool's config too. Redirecting
/// `XDG_CONFIG_HOME` to isolate this tool also hides the forge CLI's
/// credentials, which turns a working setup into an authentication failure.
pub fn default_config_home() -> PathBuf {
    if let Ok(home) = std::env::var("KNIVES_CONFIG_HOME") {
        return PathBuf::from(home);
    }
    let base = std::env::var("XDG_CONFIG_HOME").map_or_else(
        |_| {
            // Never the current directory: that silently relocates the trust
            // set, and the registry decides which repositories the plugin will
            // inject guidance from.
            home_dir()
                .unwrap_or_else(|| PathBuf::from("/nonexistent"))
                .join(".config")
        },
        PathBuf::from,
    );
    base.join("knives")
}

/// Where the registry lives, in [`default_config_home`].
pub fn default_config_path() -> PathBuf {
    default_config_home().join("repos.toml")
}

/// Read the registry and its private overlay.
///
/// The values of [`LOCAL_OVERLAY`], beside the registry, are added to the
/// entries it names. A missing registry is an empty registry, which the
/// commands surface explicitly rather than treating as "nothing to do".
///
/// An unknown key in a `[repos.<name>]` or `[repos.<name>.series.<series>]`
/// table is ignored, and one line on standard error names it. Standard
/// output stays the command's own, so a JSON or TOON report is still one
/// document.
pub fn load(path: &Path) -> Result<Registry, ConfigError> {
    let (registry, warnings) = read_registry(path)?;
    for warning in warnings {
        warn_once(warning);
    }
    Ok(registry)
}

/// Each warning [`load`] has written in this process. `knives gh` reads the
/// registry again after the dispatch has read it, and says each warning once.
static WARNED: std::sync::Mutex<std::collections::BTreeSet<String>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// Write `warning` to standard error, once in this process. A failed write
/// is dropped: a warning never fails a command, and a harness may have
/// closed a hook's standard error.
fn warn_once(warning: String) {
    use std::io::Write as _;
    // The path comes from the environment and the key from the file.
    let line = format!(
        "knives: warning: {}",
        crate::ledger::inline_human_text(&warning)
    );
    if WARNED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(warning)
    {
        let _ = writeln!(std::io::stderr(), "{line}");
    }
}

/// [`load`], with each warning it writes returned, not written: the
/// registry's path, then the table and the unknown key it names.
fn read_registry(path: &Path) -> Result<(Registry, Vec<String>), ConfigError> {
    if !path.exists() {
        let mut registry = Registry::default();
        apply_local_overlay(&mut registry, path)?;
        return Ok((registry, Vec::new()));
    }
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
        path: path.to_owned(),
        source,
    })?;
    parse_registry(&text, path)
}

/// What [`load`] would make of `text` as the file at `path`, its warnings
/// dropped: `knives register` checks the file it is about to write, with its
/// new entry, before it writes it.
///
/// # Errors
///
/// Every refusal [`load`] has, naming `path`.
pub fn parse(text: &str, path: &Path) -> Result<Registry, ConfigError> {
    parse_registry(text, path).map(|(registry, _)| registry)
}

/// [`read_registry`] of `text`, the contents of the file at `path`.
fn parse_registry(text: &str, path: &Path) -> Result<(Registry, Vec<String>), ConfigError> {
    let raw = raw_table(text, path)?;
    // A deleted field or table gets a message naming its replacement, not a
    // warning or serde's "unknown field"; both are named when both remain.
    let rejections: Vec<String> = deleted_trusted_table(&raw)
        .into_iter()
        .chain(deleted_path_field(&raw))
        .collect();
    if !rejections.is_empty() {
        return Err(ConfigError::Invalid {
            path: path.to_owned(),
            detail: rejections.join("; "),
        });
    }
    let warnings = unknown_entry_keys(&raw)
        .into_iter()
        .map(|warning| format!("{}: {warning}", path.display()))
        .collect();
    // The table keeps no positions, so a failed read is read again from the
    // text, where serde's error names the line.
    let mut registry: Registry = toml::Value::Table(raw)
        .try_into()
        .or_else(|_| toml::from_str(text))
        .map_err(|source| ConfigError::Parse {
            path: path.to_owned(),
            source: Box::new(source),
        })?;
    for (name, entry) in &registry.repos {
        // A fork whose upstream is a filesystem path is kept under its key.
        if !crate::ledger::is_ledger_component(name) {
            return Err(ConfigError::Invalid {
                path: path.to_owned(),
                detail: format!("repository key {name:?} is not a safe path component"),
            });
        }
        checked_upstream_name(name, entry, path)?;
    }
    reject_shared_upstreams(&registry, path)?;
    reject_shared_upstream_names(&registry, path)?;
    reject_tilde_paths_without_a_home(&registry, path)?;
    let config_home = path.parent().unwrap_or_else(|| Path::new(".")).to_owned();
    for (name, entry) in &mut registry.repos {
        entry.workspaces =
            checked_workspaces(name, entry.workspaces.as_deref(), &config_home, path)?;
        for (role, remote) in [
            ("upstream", entry.upstream.as_str()),
            ("origin", entry.origin.as_str()),
        ]
        .into_iter()
        .chain(entry.release.as_deref().map(|remote| ("release", remote)))
        {
            if remote.starts_with('-') {
                return Err(ConfigError::Invalid {
                    path: path.to_owned(),
                    detail: format!("{role} remote {remote:?} must not start with `-`"),
                });
            }
        }
        checked_release_branch(entry, path)?;
        checked_series(entry, path)?;
        checked_consumers(name, &entry.consumers, path)?;
        checked_forbidden(name, &entry.forbidden, path)?;
        entry.ledger = checked_ledger(name, entry, path)?;
    }
    apply_local_overlay(&mut registry, path)?;
    for slug in &registry.trust.repos {
        if !is_forge_slug(slug) {
            return Err(ConfigError::Invalid {
                path: path.to_owned(),
                detail: format!(
                    "[trust] repos takes forge slugs (\"<owner>/<repo>\"); found \"{slug}\""
                ),
            });
        }
    }
    for root in &mut registry.trust.roots {
        *root = expand_registry_path(root, &config_home);
    }
    Ok((registry, warnings))
}

/// The file beside the registry that holds the values a shared registry should
/// not carry: internal names for `forbidden`, private consumer slugs.
pub const LOCAL_OVERLAY: &str = "repos.local.toml";

/// [`LOCAL_OVERLAY`]: only `forbidden` and `consumers`, and only for entries
/// the registry already has.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalOverlay {
    #[serde(default)]
    repos: BTreeMap<String, LocalEntry>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalEntry {
    #[serde(default)]
    forbidden: Vec<String>,
    #[serde(default)]
    consumers: Vec<String>,
}

/// Append each [`LOCAL_OVERLAY`] list to its registry entry's, then check the
/// merged lists as the registry's own are checked, naming the overlay file. An
/// absent overlay changes nothing.
fn apply_local_overlay(registry: &mut Registry, path: &Path) -> Result<(), ConfigError> {
    let local = path.with_file_name(LOCAL_OVERLAY);
    // Only a missing file is absent: an unreadable one would silently drop
    // private forbidden terms, so it is refused like any other read failure.
    let text = match std::fs::read_to_string(&local) {
        Ok(text) => text,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(ConfigError::Read {
                path: local,
                source,
            });
        }
    };
    let overlay: LocalOverlay = toml::from_str(&text).map_err(|source| ConfigError::Parse {
        path: local.clone(),
        source: Box::new(source),
    })?;
    for (name, extra) in overlay.repos {
        let Some(entry) = registry.repos.get_mut(&name) else {
            return Err(ConfigError::Invalid {
                detail: format!(
                    "[repos.{name}] is not an entry of {}; an overlay only adds to an entry \
                     the registry already has",
                    path.display()
                ),
                path: local,
            });
        };
        entry.forbidden.extend(extra.forbidden);
        entry.consumers.extend(extra.consumers);
        checked_consumers(&name, &entry.consumers, &local)?;
        checked_forbidden(&name, &entry.forbidden, &local)?;
    }
    Ok(())
}

/// `consumers` once took checkout paths; a path now names its replacement.
fn checked_consumers(name: &str, consumers: &[String], path: &Path) -> Result<(), ConfigError> {
    let file = path.file_name().map_or_else(
        || path.display().to_string(),
        |file| file.to_string_lossy().into_owned(),
    );
    for consumer in consumers {
        if !is_forge_slug(consumer) {
            return Err(ConfigError::Invalid {
                path: path.to_owned(),
                detail: format!(
                    "{file}: [repos.{name}] consumers now takes forge slugs \
                     (\"<owner>/<repo>\"); found \"{consumer}\". Scan a local checkout \
                     with --consumer <path> instead."
                ),
            });
        }
    }
    Ok(())
}

/// A `~` in `workspaces` or `[trust] roots` expands through [`home_dir`]. With
/// no home it would stay as written — a *relative* path `~/…` — and `knives
/// start` would open workspaces under `<cwd>/~/…`. Refused by name instead.
fn reject_tilde_paths_without_a_home(registry: &Registry, path: &Path) -> Result<(), ConfigError> {
    if home_dir().is_some() {
        return Ok(());
    }
    let is_tilde = |value: &Path| {
        let text = value.to_string_lossy();
        text == "~" || text.starts_with("~/")
    };
    let offending = registry
        .repos
        .iter()
        .filter_map(|(name, entry)| {
            let workspaces = entry
                .workspaces
                .as_deref()
                .filter(|value| is_tilde(value))?;
            Some(format!(
                "[repos.{name}] workspaces = \"{}\" needs HOME",
                workspaces.display()
            ))
        })
        .chain(
            registry
                .trust
                .roots
                .iter()
                .filter(|root| is_tilde(root))
                .map(|root| format!("[trust] roots = \"{}\" needs HOME", root.display())),
        )
        .collect::<Vec<_>>();
    if offending.is_empty() {
        return Ok(());
    }
    Err(ConfigError::Invalid {
        path: path.to_owned(),
        detail: format!("{NO_HOME}: {}", offending.join("; ")),
    })
}

/// A release branch named for the trunk would make every trunk exclusion also
/// exclude the release, and one under the dated prefix would collide with the
/// dated scheme's namespace. Both corrupt every downstream check.
fn checked_release_branch(entry: &RepoEntry, path: &Path) -> Result<(), ConfigError> {
    let Some(name) = entry.release_branch.as_deref() else {
        return Ok(());
    };
    if name.is_empty() {
        return Err(ConfigError::Invalid {
            path: path.to_owned(),
            detail: "release_branch is empty; a fixed release scheme needs a branch name"
                .to_owned(),
        });
    }
    if name == entry.trunk() {
        return Err(ConfigError::Invalid {
            path: path.to_owned(),
            detail: format!(
                "release_branch {name:?} names the trunk; a release branch shadowing the trunk \
                 corrupts every trunk exclusion"
            ),
        });
    }
    if name.starts_with(crate::ids::RELEASE_PREFIX) {
        return Err(ConfigError::Invalid {
            path: path.to_owned(),
            detail: format!(
                "release_branch {name:?} sits in the dated {} namespace; the two schemes must \
                 not collide",
                crate::ids::RELEASE_PREFIX
            ),
        });
    }
    Ok(())
}

/// A named series is one path segment, so its cuts `release/<series>/<date>`
/// are told apart from the default series' `release/<date>` and from every
/// other series' by shape alone. Its base is a branch distinct from every other
/// series' base, the default trunk included: a member belongs to the series
/// whose base it descends from, and two series on one base would claim the
/// same members. A fixed release branch is one release, not a series of dated
/// cuts, so the two do not combine.
fn checked_series(entry: &RepoEntry, path: &Path) -> Result<(), ConfigError> {
    let invalid = |detail: String| ConfigError::Invalid {
        path: path.to_owned(),
        detail,
    };
    if entry.series.is_empty() {
        return Ok(());
    }
    if let Some(fixed) = entry.release_branch.as_deref() {
        return Err(invalid(format!(
            "release_branch {fixed:?} and [series] do not combine: a fixed release branch is \
             one release, and a series is a line of dated cuts"
        )));
    }
    let mut bases: BTreeMap<&str, String> = BTreeMap::new();
    bases.insert(entry.default_trunk(), "the default series".to_owned());
    for (name, series) in &entry.series {
        if name.contains('/') || crate::ids::BranchName::parse(name).is_err() {
            return Err(invalid(format!(
                "series {name:?} is not one branch-name segment; its cuts are named \
                 {}{name}/{}",
                crate::ids::RELEASE_PREFIX,
                crate::ids::CUT_GRAMMAR
            )));
        }
        if let Some(why) = crate::ids::ref_segment_flaw(name) {
            return Err(invalid(format!(
                "series {name:?} cannot name a git ref ({why}); its cuts are named \
                 {}{name}/{}",
                crate::ids::RELEASE_PREFIX,
                crate::ids::CUT_GRAMMAR
            )));
        }
        if crate::ids::ReleaseScheme::Dated
            .cut_key(&format!("{}{name}", crate::ids::RELEASE_PREFIX))
            .is_some()
        {
            return Err(invalid(format!(
                "series {name:?} is shaped like a dated cut; git cannot hold both \
                 {prefix}{name} and {prefix}{name}/<date>, so name the series for its base",
                prefix = crate::ids::RELEASE_PREFIX
            )));
        }
        if crate::ids::BranchName::parse(&series.base).is_err() {
            return Err(invalid(format!(
                "series {name:?} base {:?} is not a branch name",
                series.base
            )));
        }
        if series.base.starts_with(crate::ids::RELEASE_PREFIX) {
            return Err(invalid(format!(
                "series {name:?} base {:?} sits in the dated {} namespace; a base is a branch \
                 the series' members fork from, never a release",
                series.base,
                crate::ids::RELEASE_PREFIX
            )));
        }
        if let Some(other) = bases.insert(series.base.as_str(), format!("series {name:?}")) {
            return Err(invalid(format!(
                "series {name:?} base {:?} is also the base of {other}; each series needs its \
                 own base, because a member belongs to the series whose base it descends from",
                series.base
            )));
        }
        if series.publish_remote == Some(PublishRemote::Release) && !entry.has_split_release() {
            return Err(invalid(format!(
                "series {name:?} sets publish_remote = \"release\", which requires a \
                 repository release remote distinct from origin"
            )));
        }
    }
    Ok(())
}

/// A `ledger` names a repository, so it is `<owner>/<name>`, before and after
/// [`repository_slug`] makes it the one spelling it is kept as. A fork whose
/// upstream is a filesystem path is kept under its registry key, which names
/// no repository another machine checks out, so its ledger has nothing to be
/// shared as.
fn checked_ledger(
    name: &str,
    entry: &RepoEntry,
    path: &Path,
) -> Result<Option<String>, ConfigError> {
    let Some(ledger) = entry.ledger.as_deref() else {
        return Ok(None);
    };
    let invalid = |detail: String| {
        Err(ConfigError::Invalid {
            path: path.to_owned(),
            detail,
        })
    };
    let kept = repository_slug(ledger);
    if !is_forge_slug(ledger) || !is_forge_slug(&kept) {
        return invalid(format!(
            "[repos.{name}] ledger names the repository its ledger belongs to as \
             \"<owner>/<name>\"; found \"{ledger}\""
        ));
    }
    if crate::remote_url::remote_slug(&entry.upstream).is_none() {
        return invalid(format!(
            "[repos.{name}] sets ledger, but its upstream {} is not a forge URL, so its \
             ledger is kept under the registry key and no other machine can share it",
            entry.upstream
        ));
    }
    Ok(Some(kept))
}

/// The one spelling of the repository `slug`, an `<owner>/<name>`: lowercase,
/// without a `.git` suffix in any case, the two things that do not matter to
/// a forge or to any repository knives compares
/// ([`crate::remote_url::same_remote`]). What [`load`] keeps a
/// [`RepoEntry::ledger`] as, and what a repository's `origin` is compared to
/// it as ([`RepoEntry::shares_ledger_with`]).
pub(crate) fn repository_slug(slug: &str) -> String {
    crate::remote_url::without_git_suffix(slug).to_ascii_lowercase()
}

/// A fork whose upstream is a forge URL is kept under its `<owner>/<name>`
/// ([`RepoEntry::upstream_name`]), so that name is a path below the ledger
/// root: one that is not two plain directory names would put the fork's
/// entries outside the root, or in the git directory over it. A path
/// upstream is kept under its key, which [`load`] has already checked.
fn checked_upstream_name(name: &str, entry: &RepoEntry, path: &Path) -> Result<(), ConfigError> {
    let Some(slug) = crate::remote_url::remote_slug(&entry.upstream) else {
        return Ok(());
    };
    if crate::ledger::is_fork_directory(slug) {
        return Ok(());
    }
    Err(ConfigError::Invalid {
        path: path.to_owned(),
        detail: format!(
            "[repos.{name}] upstream {} names the repository {slug:?}, and a fork is kept in \
             the ledger directory <owner>/<name> of its upstream: neither may be empty, `.`, \
             `..` or `.git`, or hold a `\\` or a control character",
            entry.upstream
        ),
    })
}

/// A blank term is a substring of every line, so the scan would report every
/// added line; a term listed twice (case-insensitively, as the scan matches)
/// would report every hit twice.
fn checked_forbidden(name: &str, terms: &[String], path: &Path) -> Result<(), ConfigError> {
    let mut seen = std::collections::BTreeSet::new();
    for term in terms {
        if term.trim().is_empty() {
            return Err(ConfigError::Invalid {
                path: path.to_owned(),
                detail: format!(
                    "[repos.{name}] forbidden holds an empty term; every term must have text"
                ),
            });
        }
        if !seen.insert(term.to_lowercase()) {
            return Err(ConfigError::Invalid {
                path: path.to_owned(),
                detail: format!(
                    "[repos.{name}] forbidden lists {term:?} twice; terms match case-insensitively"
                ),
            });
        }
    }
    Ok(())
}

/// The registry as a plain TOML table: for the checks that name a deleted
/// field or table where serde only says "unknown field", and for the keys an
/// entry's type does not read ([`unknown_entry_keys`]).
fn raw_table(text: &str, path: &Path) -> Result<toml::Table, ConfigError> {
    toml::from_str(text).map_err(|source| ConfigError::Parse {
        path: path.to_owned(),
        source: Box::new(source),
    })
}

/// `[trusted.*]` was deleted with the registry's paths. A message that names the
/// replacement beats serde's "unknown field" for the one section people had.
fn deleted_trusted_table(raw: &toml::Table) -> Option<String> {
    raw.get("trusted")
        .and_then(toml::Value::as_table)
        .and_then(|trusted| trusted.keys().next())
        .map(|name| {
            format!(
                "[trusted.{name}] is no longer a registry table; move it to [trust] repos = \
                 [\"<owner>/<repo>\"]"
            )
        })
}

/// `path` left the registry: checkouts are found by their remotes. Every
/// offending entry is named, by name, with what replaced the field.
fn deleted_path_field(raw: &toml::Table) -> Option<String> {
    let repos = raw.get("repos").and_then(toml::Value::as_table)?;
    let mut names: Vec<&String> = repos
        .iter()
        .filter(|(_, entry)| {
            entry
                .as_table()
                .is_some_and(|table| table.contains_key("path"))
        })
        .map(|(name, _)| name)
        .collect();
    names.sort();
    (!names.is_empty()).then(|| {
        let listed = names
            .iter()
            .map(|name| format!("[repos.{name}]"))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{listed} path is no longer a registry field; delete it — knives finds checkouts \
             by their remotes"
        )
    })
}

/// The warning for each key of a `[repos.<name>]` table, and of each of its
/// `[repos.<name>.series.<series>]` tables, that the entry's type does not
/// read. Such a key is ignored, not refused: a shared registry can carry a key
/// that only a newer knives reads, and a machine that runs an older knives
/// must still read the entry. Every other table of the registry, and every
/// table of [`LOCAL_OVERLAY`], refuses an unknown key.
fn unknown_entry_keys(raw: &toml::Table) -> Vec<String> {
    let mut warnings = Vec::new();
    for (name, entry) in subtables(raw.get("repos")) {
        let name = header_key(name);
        for key in unknown_keys::<RepoEntry>(entry) {
            warnings.push(format!(
                "[repos.{name}] has an unknown key {key}; it is ignored"
            ));
        }
        for (series, table) in subtables(entry.get("series")) {
            let series = header_key(series);
            for key in unknown_keys::<SeriesEntry>(table) {
                warnings.push(format!(
                    "[repos.{name}.series.{series}] has an unknown key {key}; it is ignored"
                ));
            }
        }
    }
    warnings
}

/// `key` as TOML writes it in a table header: bare when it holds only
/// `A-Za-z0-9_-`, else quoted, so a series `9.2` reads as one key, not two.
fn header_key(key: &str) -> std::borrow::Cow<'_, str> {
    if !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        std::borrow::Cow::Borrowed(key)
    } else {
        std::borrow::Cow::Owned(toml::Value::String(key.to_owned()).to_string())
    }
}

/// Each value of the table `value` that is itself a table, with its key. A
/// value of another type is the typed read's to refuse.
fn subtables(value: Option<&toml::Value>) -> impl Iterator<Item = (&String, &toml::Table)> {
    value
        .and_then(toml::Value::as_table)
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| value.as_table().map(|table| (key, table)))
}

/// The keys of `table` that the struct `T` does not read.
fn unknown_keys<T: serde::de::DeserializeOwned>(
    table: &toml::Table,
) -> impl Iterator<Item = &String> {
    let known = struct_keys::<T>();
    table
        .keys()
        .filter(move |key| !known.contains(&key.as_str()))
}

/// The keys the struct `T` reads: the names its derived `Deserialize` hands
/// to `deserialize_struct`, where a skipped field has none. Read from the type
/// itself, so the list cannot drift from the fields.
fn struct_keys<T: serde::de::DeserializeOwned>() -> &'static [&'static str] {
    let mut probe = KeyProbe(&[]);
    // The probe refuses every read; only the field list it is handed counts.
    let _refused = T::deserialize(&mut probe);
    probe.0
}

/// A deserializer that reads nothing and keeps the field names a struct's
/// `Deserialize` asks it for ([`struct_keys`]).
struct KeyProbe(&'static [&'static str]);

impl<'de> serde::Deserializer<'de> for &mut KeyProbe {
    type Error = serde::de::value::Error;

    fn deserialize_any<V: serde::de::Visitor<'de>>(self, _: V) -> Result<V::Value, Self::Error> {
        Err(serde::de::Error::custom("the key probe reads no value"))
    }

    fn deserialize_struct<V: serde::de::Visitor<'de>>(
        self,
        _: &'static str,
        fields: &'static [&'static str],
        _: V,
    ) -> Result<V::Value, Self::Error> {
        self.0 = fields;
        Err(serde::de::Error::custom("the key probe reads no value"))
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map enum identifier ignored_any
    }
}

/// Identity is the `upstream` remote, so two entries naming one repository
/// could never both bind. The first pair by name is reported in `a`'s spelling.
fn reject_shared_upstreams(registry: &Registry, path: &Path) -> Result<(), ConfigError> {
    let entries: Vec<(&String, &RepoEntry)> = registry.repos.iter().collect();
    for (index, (a, first)) in entries.iter().enumerate() {
        for (b, second) in entries.iter().skip(index + 1) {
            if crate::remote_url::same_remote(&first.upstream, &second.upstream) {
                return Err(ConfigError::Invalid {
                    path: path.to_owned(),
                    detail: format!(
                        "[repos.{a}] and [repos.{b}] share upstream {}; identity must be unique",
                        first.upstream
                    ),
                });
            }
        }
    }
    Ok(())
}

/// A fork's ledger directory, its claims and every statement about its
/// branches are kept under [`RepoEntry::upstream_name`], which has no host:
/// two forges can each hold an `<owner>/<name>`, and forks of both would
/// read and write one ledger and one set of claims. The first pair by name
/// is reported.
fn reject_shared_upstream_names(registry: &Registry, path: &Path) -> Result<(), ConfigError> {
    let mut kept: BTreeMap<UpstreamName, &String> = BTreeMap::new();
    for (key, entry) in &registry.repos {
        let upstream = entry.upstream_name(key);
        if let Some(first) = kept.get(&upstream) {
            return Err(ConfigError::Invalid {
                path: path.to_owned(),
                detail: format!(
                    "[repos.{first}] and [repos.{key}] are both kept under {upstream}, so their \
                     ledgers, claims and branch statements would merge; a fork is kept under \
                     its upstream's <owner>/<name>, whatever forge holds it"
                ),
            });
        }
        kept.insert(upstream, key);
    }
    Ok(())
}

/// An entry's `workspaces`, expanded like every registry path and checked.
///
/// Empty would resolve to the config home itself, putting every branch workspace
/// beside the state file and the ledger. Whether it sits inside the checkout is
/// checked where the checkout is known: `knives start` and `finish`.
fn checked_workspaces(
    name: &str,
    raw: Option<&Path>,
    config_home: &Path,
    path: &Path,
) -> Result<Option<PathBuf>, ConfigError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.as_os_str().is_empty() {
        return Err(ConfigError::Invalid {
            path: path.to_owned(),
            detail: format!("[repos.{name}] workspaces is empty; name a directory or omit it"),
        });
    }
    Ok(Some(expand_registry_path(raw, config_home)))
}

/// `<owner>/<name>` as a forge spells a repository, and not a path.
///
/// A repository's name may start with `.` (`.github`, `.knives-ledger`); an
/// owner's may not, and neither may be `.` or `..`, which only a path spells.
/// The one rule for every slug the registry holds and every path made from
/// one ([`crate::forge_cache::consumer_cache_path`]): a slug the registry
/// takes and a cache then refuses is a consumer silently without one.
pub(crate) fn is_forge_slug(value: &str) -> bool {
    let Some((owner, repository)) = value.split_once('/') else {
        return false;
    };
    let has_path_syntax = |segment: &str| {
        segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.starts_with(['/', '~'])
            || segment.contains(['/', '\\'])
    };
    !has_path_syntax(owner) && !owner.starts_with('.') && !has_path_syntax(repository)
}

/// `value` as a jj revset string literal: in double quotes, with `\` and `"`
/// escaped as jj's string-literal grammar reads them. A Git branch name may
/// hold a `"`, and one quoted bare would end the literal early and make the
/// whole alias invalid.
fn revset_literal(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "indexing a result in a test is the assertion; a panic is the failure"
    )]
    use super::test_support::{EnvironmentGuard, environment_lock};
    use super::*;

    const SAMPLE: &str = r#"
[repos.example]
upstream = "https://example.invalid/upstream.git"
origin = "https://example.invalid/origin.git"

[repos.split]
upstream = "https://example.invalid/upstream2.git"
origin = "https://example.invalid/branches.git"
release = "https://example.invalid/releases.git"
"#;

    fn write(dir: &Path, text: &str) -> PathBuf {
        let path = dir.join("repos.toml");
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn a_registry_parses_one_entry_per_repo() {
        let dir = tempfile::tempdir().unwrap();
        let registry = load(&write(dir.path(), SAMPLE)).unwrap();
        assert_eq!(registry.repos.len(), 2);
        assert_eq!(
            registry.repos["example"].upstream,
            "https://example.invalid/upstream.git"
        );
    }

    #[test]
    fn a_repo_name_that_escapes_the_ledger_directory_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let text = "[repos.\"../escape\"]\nupstream = \"u\"\norigin = \"o\"\n";

        let error = load(&write(dir.path(), text)).unwrap_err().to_string();
        assert!(error.contains("../escape"), "was: {error}");
    }

    #[test]
    fn an_upstream_whose_name_leaves_the_ledger_root_is_rejected() {
        // The ledger keeps a fork under its upstream's `<owner>/<name>`, so
        // the URL spells a directory: `..` would leave the ledger root, and
        // `.git` would reach into the git directory of the repository over it.
        let dir = tempfile::tempdir().unwrap();
        for upstream in [
            "https://forge.example/../..",
            "https://forge.example/acme/..",
            "https://forge.example/.git/hooks",
            "git@forge.example:acme/.GIT.git",
            "https://forge.example/acme/back\\slash",
        ] {
            let text = format!("[repos.tool]\nupstream = \"{upstream}\"\norigin = \"o\"\n")
                .replace('\\', "\\\\");
            let error = load(&write(dir.path(), &text)).unwrap_err().to_string();
            assert!(
                error.contains("[repos.tool] upstream") && error.contains("ledger directory"),
                "{upstream}: {error}"
            );
        }
        // TOML holds a control character only as an escape.
        let text = "[repos.tool]\nupstream = \"https://forge.example/ac\\u001bme/tool\"\n\
                    origin = \"o\"\n";
        let error = load(&write(dir.path(), text)).unwrap_err().to_string();
        assert!(
            error.contains("[repos.tool] upstream") && error.contains("control character"),
            "{error}"
        );
        // A repository name may still start with a dot, as a forge allows.
        let text =
            "[repos.tool]\nupstream = \"https://forge.example/acme/.github\"\norigin = \"o\"\n";
        assert!(load(&write(dir.path(), text)).is_ok());
    }

    #[test]
    fn the_release_role_falls_back_to_origin() {
        let dir = tempfile::tempdir().unwrap();
        let registry = load(&write(dir.path(), SAMPLE)).unwrap();
        let entry = &registry.repos["example"];
        assert_eq!(entry.remote(Role::Release), entry.remote(Role::Origin));
        assert_eq!(entry.publish_remote(), "origin");
        assert!(!entry.has_split_release());
    }

    #[test]
    fn the_release_scheme_is_dated_unless_a_fixed_branch_is_stated() {
        let dir = tempfile::tempdir().unwrap();
        let plain = "[repos.demo]\nupstream = \"u\"\norigin = \"o\"\n";
        let registry = load(&write(dir.path(), plain)).unwrap();
        assert_eq!(
            registry.repos["demo"].release_scheme(),
            crate::ids::ReleaseScheme::Dated
        );

        let fixed = "[repos.demo]\nupstream = \"u\"\norigin = \"o\"\n\
                     release_branch = \"integration\"\n";
        let registry = load(&write(dir.path(), fixed)).unwrap();
        assert_eq!(
            registry.repos["demo"].release_scheme(),
            crate::ids::ReleaseScheme::Fixed(crate::ids::BranchName::new("integration"))
        );
    }

    #[test]
    fn forbidden_identifiers_parse_and_default_to_empty() {
        // The list is kept as written: the scan lowercases at match time, so the
        // registry may spell a term the way its owner writes it.
        let dir = tempfile::tempdir().unwrap();
        let with = "[repos.demo]\nupstream = \"u\"\norigin = \"o\"\n\
                    forbidden = [\"Widgets-Inc\", \"acme-corp\"]\n";
        let registry = load(&write(dir.path(), with)).unwrap();
        assert_eq!(
            registry.repos["demo"].forbidden,
            ["Widgets-Inc", "acme-corp"]
        );

        let without = "[repos.demo]\nupstream = \"u\"\norigin = \"o\"\n";
        let registry = load(&write(dir.path(), without)).unwrap();
        assert_eq!(registry.repos["demo"].forbidden, Vec::<String>::new());
        assert_eq!(RepoEntry::new("u", "o").forbidden, Vec::<String>::new());
    }

    #[test]
    fn the_rule_pins_tags_and_the_release_branch_on_each_remote_that_publishes_it() {
        let plain = RepoEntry::new(
            "https://forge.invalid/up/tool",
            "https://forge.invalid/me/tool",
        );
        assert_eq!(
            plain.immutable_heads(),
            "trunk() | tags() | remote_bookmarks(exact:\"main\", exact:\"upstream\") | \
             remote_bookmarks(exact:\"main\", exact:\"origin\") | \
             remote_tags(remote=exact:\"upstream\")"
        );
        let published = RepoEntry {
            release_branch: Some("sami".to_owned()),
            release: Some("https://forge.invalid/me/tool-releases".to_owned()),
            ..plain
        };
        assert_eq!(
            published.immutable_heads(),
            "trunk() | tags() | remote_bookmarks(exact:\"main\", exact:\"upstream\") | \
             remote_bookmarks(exact:\"main\", exact:\"origin\") | \
             remote_bookmarks(exact:\"main\", exact:\"release\") | \
             remote_bookmarks(exact:\"sami\", exact:\"origin\") | \
             remote_bookmarks(exact:\"sami\", exact:\"release\") | \
             remote_tags(remote=exact:\"upstream\")"
        );
    }

    #[test]
    fn a_blank_forbidden_term_is_a_loud_config_error_naming_the_entry() {
        let dir = tempfile::tempdir().unwrap();
        let text = "[repos.demo]\nupstream = \"u\"\norigin = \"o\"\n\
                    forbidden = [\"acme-corp\", \"  \"]\n";
        let error = load(&write(dir.path(), text)).unwrap_err().to_string();
        assert!(error.contains("[repos.demo]"), "was: {error}");
        assert!(error.contains("empty term"), "was: {error}");
    }

    #[test]
    fn a_forbidden_term_listed_twice_in_any_case_is_a_loud_config_error() {
        let dir = tempfile::tempdir().unwrap();
        let text = "[repos.demo]\nupstream = \"u\"\norigin = \"o\"\n\
                    forbidden = [\"acme-corp\", \"ACME-Corp\"]\n";
        let error = load(&write(dir.path(), text)).unwrap_err().to_string();
        assert!(error.contains("[repos.demo]"), "was: {error}");
        assert!(error.contains("\"ACME-Corp\" twice"), "was: {error}");
    }

    #[test]
    fn an_invalid_release_branch_fails_to_parse() {
        // A release branch named for the trunk would make every trunk exclusion
        // also exclude the release, and one under release/ would collide with the
        // dated scheme's namespace. Both corrupt every downstream check, so the
        // registry refuses at parse time, the same place a missing role fails.
        let dir = tempfile::tempdir().unwrap();
        for (text, needle) in [
            (
                "[repos.d]\nupstream = \"u\"\norigin = \"o\"\n\
                 release_branch = \"\"\n",
                "empty",
            ),
            (
                "[repos.d]\nupstream = \"u\"\norigin = \"o\"\n\
                 release_branch = \"main\"\n",
                "trunk",
            ),
            (
                "[repos.d]\nupstream = \"u\"\norigin = \"o\"\n\
                 base = \"dev\"\nrelease_branch = \"dev\"\n",
                "trunk",
            ),
            (
                "[repos.d]\nupstream = \"u\"\norigin = \"o\"\n\
                 release_branch = \"release/2026-01-01\"\n",
                "release/",
            ),
        ] {
            let message = load(&write(dir.path(), text)).unwrap_err().to_string();
            assert!(message.contains(needle), "for {text}: was {message}");
        }
    }

    #[test]
    fn the_expected_base_is_the_trunk_unless_stated() {
        // A pull request against our own fork's main never reaches the maintainer, so the
        // expected base has to be knowable. Configurable because not every upstream calls
        // its default branch main.
        let dir = tempfile::tempdir().unwrap();
        let plain = "[repos.demo]\nupstream = \"u\"\norigin = \"o\"\n";
        let registry = load(&write(dir.path(), plain)).unwrap();
        assert_eq!(registry.repos["demo"].default_base(), "main");

        let stated = "[repos.demo]\nupstream = \"u\"\norigin = \"o\"\n\
                      base = \"develop\"\n";
        let registry = load(&write(dir.path(), stated)).unwrap();
        assert_eq!(registry.repos["demo"].default_base(), "develop");
    }

    #[test]
    fn the_trunk_is_the_base_field_and_defaults_to_main() {
        // The trunk we fork from, measure landed against, and target PRs at are the
        // same branch in every repo we know of, so one field serves both meanings.
        let dir = tempfile::tempdir().unwrap();
        let plain = "[repos.demo]\nupstream = \"u\"\norigin = \"o\"\n";
        let registry = load(&write(dir.path(), plain)).unwrap();
        assert_eq!(registry.repos["demo"].trunk(), "main");
        assert_eq!(registry.repos["demo"].trunk_ref(), "main@upstream");

        let stated = "[repos.demo]\nupstream = \"u\"\norigin = \"o\"\n\
                      base = \"dev\"\n";
        let registry = load(&write(dir.path(), stated)).unwrap();
        assert_eq!(registry.repos["demo"].trunk(), "dev");
        assert_eq!(registry.repos["demo"].trunk_ref(), "dev@upstream");
        assert_eq!(registry.repos["demo"].default_base(), "dev");
    }

    #[test]
    fn a_split_release_remote_is_used_when_present() {
        let dir = tempfile::tempdir().unwrap();
        let registry = load(&write(dir.path(), SAMPLE)).unwrap();
        let entry = &registry.repos["split"];
        assert_eq!(
            entry.remote(Role::Release),
            "https://example.invalid/releases.git"
        );
        assert_eq!(entry.publish_remote(), "release");
        assert!(entry.has_split_release());
    }

    #[test]
    fn an_equal_release_url_is_not_a_split_publish_role() {
        let dir = tempfile::tempdir().unwrap();
        let text = "\
            [repos.demo]\n\
            upstream = \"https://forge.invalid/up/demo.git\"\n\
            origin = \"https://forge.invalid/ours/demo.git\"\n\
            release = \"https://forge.invalid/ours/demo.git\"\n";

        let registry = load(&write(dir.path(), text)).expect("equal release URL parses");
        let entry = &registry.repos["demo"];

        assert_eq!(entry.publish_remote(), "origin");
        assert!(!entry.has_split_release());
    }

    #[test]
    fn a_registry_missing_a_required_role_fails_to_parse() {
        // Given: an entry with no upstream
        let dir = tempfile::tempdir().unwrap();
        let text = "[repos.broken]\norigin = \"o\"\n";
        // When: it is loaded
        let result = load(&write(dir.path(), text));
        // Then: it fails at parse time, naming the field, not later at query time
        let message = result.unwrap_err().to_string();
        assert!(message.contains("upstream"), "message was: {message}");
    }

    #[test]
    fn a_ledger_names_the_repository_a_forks_ledger_belongs_to() {
        let dir = tempfile::tempdir().unwrap();
        let text = "[repos.demo]\nupstream = \"https://forge.example/org/demo\"\n\
                    origin = \"o\"\nledger = \"Company/Ledger.git\"\n\n\
                    [repos.shouted]\nupstream = \"https://forge.example/org/shouted\"\n\
                    origin = \"q\"\nledger = \"company/ledger.GIT\"\n\n\
                    [repos.other]\nupstream = \"https://forge.example/org/other\"\norigin = \"p\"\n";
        let registry = load(&write(dir.path(), text)).unwrap();
        // Every spelling of one repository is kept as one value: lowercase,
        // with a `.git` suffix in any case gone.
        for name in ["demo", "shouted"] {
            let entry = &registry.repos[name];
            assert_eq!(entry.ledger.as_deref(), Some("company/ledger"), "{name}");
            assert!(entry.shares_ledger_with("company/ledger"), "{name}");
            assert!(!entry.shares_ledger_with("company/elsewhere"), "{name}");
        }
        assert_eq!(registry.repos["other"].ledger, None);
        assert!(!registry.repos["other"].shares_ledger_with("company/ledger"));
    }

    #[test]
    fn a_ledger_that_is_only_a_git_suffix_is_refused() {
        // `acme/.GIT` passes as a name, but without its suffix it names no
        // repository.
        let dir = tempfile::tempdir().unwrap();
        let text = "[repos.demo]\nupstream = \"https://forge.example/org/demo\"\n\
                    origin = \"o\"\nledger = \"acme/.GIT\"\n";
        let error = load(&write(dir.path(), text)).unwrap_err().to_string();
        assert!(error.contains("found \"acme/.GIT\""), "was: {error}");
    }

    #[test]
    fn a_ledger_repository_whose_name_starts_with_a_dot_loads() {
        // Given: a fork sharing its ledger with a dot-named repository, as a
        // personal ledger repository is named.
        let dir = tempfile::tempdir().unwrap();
        let text = "[repos.demo]\nupstream = \"https://forge.example/org/demo\"\n\
                    origin = \"o\"\nledger = \"sjawhar/.knives-ledger\"\n";

        // Then: it loads and names that repository.
        let registry = load(&write(dir.path(), text)).unwrap();
        assert!(registry.repos["demo"].shares_ledger_with("sjawhar/.knives-ledger"));

        // And: `.` and `..`, which only a path spells, are still refused,
        // as is an owner a path would spell.
        for refused in [
            "sjawhar/.",
            "sjawhar/..",
            "./ledger",
            "../ledger",
            ".hidden/ledger",
        ] {
            let text = format!(
                "[repos.demo]\nupstream = \"https://forge.example/org/demo\"\n\
                 origin = \"o\"\nledger = \"{refused}\"\n"
            );
            let error = load(&write(dir.path(), &text)).unwrap_err().to_string();
            assert!(
                error.contains(&format!("found \"{refused}\"")),
                "{refused}: {error}"
            );
        }
    }

    #[test]
    fn a_ledger_that_is_not_a_repository_or_has_no_forge_upstream_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let not_a_slug = "[repos.demo]\nupstream = \"https://forge.example/org/demo\"\n\
                          origin = \"o\"\nledger = \"~/ledger\"\n";
        let error = load(&write(dir.path(), not_a_slug))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("[repos.demo] ledger names the repository")
                && error.contains("found \"~/ledger\""),
            "was: {error}"
        );

        let path_upstream = "[repos.demo]\nupstream = \"/srv/upstream\"\n\
                             origin = \"o\"\nledger = \"company/ledger\"\n";
        let error = load(&write(dir.path(), path_upstream))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("[repos.demo] sets ledger, but its upstream /srv/upstream"),
            "was: {error}"
        );
    }

    #[test]
    fn a_remote_url_that_looks_like_an_option_is_rejected_at_config_load() {
        let dir = tempfile::tempdir().unwrap();
        let text = "[repos.demo]\nupstream = \"u\"\norigin = \"--upload-pack=x\"\n";

        let error = load(&write(dir.path(), text)).unwrap_err().to_string();
        assert!(error.contains("origin remote"), "was: {error}");
        assert!(error.contains("must not start with `-`"), "was: {error}");
    }

    #[test]
    fn consumer_slugs_load_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let text = "[repos.demo]\nupstream = \"u\"\norigin = \"o\"\n\
                    consumers = [\"an-org/a-consumer\"]\n";
        let registry = load(&write(dir.path(), text)).unwrap();
        assert_eq!(
            registry.repos["demo"].consumers,
            vec!["an-org/a-consumer".to_owned()]
        );
    }

    #[test]
    fn a_path_in_consumers_is_a_loud_config_error_naming_the_new_form() {
        let dir = tempfile::tempdir().unwrap();
        let text = "[repos.demo]\nupstream = \"u\"\norigin = \"o\"\n\
                    consumers = [\"~/one/default\"]\n";
        let error = load(&write(dir.path(), text)).unwrap_err().to_string();
        assert!(error.contains("forge slugs"), "was: {error}");
        assert!(error.contains("--consumer"), "was: {error}");
    }

    const OVERLAY_BASE: &str = "[repos.demo]\nupstream = \"u\"\norigin = \"o\"\n\
                                forbidden = [\"widgets-inc\"]\n\
                                consumers = [\"an-org/a-consumer\"]\n";

    /// Write `registry` as `repos.toml` and `overlay` as `repos.local.toml`
    /// beside it, and load the registry.
    fn load_with_overlay(registry: &str, overlay: &str) -> Result<Registry, ConfigError> {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), registry);
        std::fs::write(dir.path().join(LOCAL_OVERLAY), overlay).unwrap();
        load(&path)
    }

    #[test]
    fn an_absent_local_overlay_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let registry = load(&write(dir.path(), OVERLAY_BASE)).unwrap();
        assert_eq!(registry.repos["demo"].forbidden, ["widgets-inc"]);
        assert_eq!(registry.repos["demo"].consumers, ["an-org/a-consumer"]);
    }

    #[test]
    fn a_local_overlay_appends_forbidden_terms() {
        let registry =
            load_with_overlay(OVERLAY_BASE, "[repos.demo]\nforbidden = [\"acme-corp\"]\n").unwrap();
        assert_eq!(
            registry.repos["demo"].forbidden,
            ["widgets-inc", "acme-corp"]
        );
        assert_eq!(registry.repos["demo"].consumers, ["an-org/a-consumer"]);
    }

    #[test]
    fn a_local_overlay_appends_consumers() {
        let registry = load_with_overlay(
            OVERLAY_BASE,
            "[repos.demo]\nconsumers = [\"another-org/b-consumer\"]\n",
        )
        .unwrap();
        assert_eq!(
            registry.repos["demo"].consumers,
            ["an-org/a-consumer", "another-org/b-consumer"]
        );
        assert_eq!(registry.repos["demo"].forbidden, ["widgets-inc"]);
    }

    #[test]
    fn a_local_overlay_naming_no_registry_entry_is_refused_naming_both_files() {
        let error = load_with_overlay(OVERLAY_BASE, "[repos.other]\nforbidden = [\"acme-corp\"]\n")
            .unwrap_err()
            .to_string();
        assert!(error.contains(LOCAL_OVERLAY), "was: {error}");
        assert!(error.contains("repos.toml"), "was: {error}");
        assert!(error.contains("[repos.other]"), "was: {error}");
    }

    #[test]
    fn a_local_overlay_key_or_table_other_than_forbidden_and_consumers_is_refused() {
        for overlay in [
            "[repos.demo]\nupstream = \"x\"\n",
            "[trust]\nowners = [\"an-org\"]\n",
        ] {
            let error = load_with_overlay(OVERLAY_BASE, overlay)
                .unwrap_err()
                .to_string();
            assert!(error.contains(LOCAL_OVERLAY), "was: {error}");
            assert!(error.contains("unknown field"), "was: {error}");
        }
    }

    #[test]
    fn a_forbidden_term_in_both_files_is_refused_as_a_duplicate() {
        let error = load_with_overlay(
            OVERLAY_BASE,
            "[repos.demo]\nforbidden = [\"Widgets-Inc\"]\n",
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains(LOCAL_OVERLAY), "was: {error}");
        assert!(error.contains("\"Widgets-Inc\" twice"), "was: {error}");
    }

    #[test]
    fn a_local_overlay_consumer_that_is_not_a_slug_is_refused() {
        let error = load_with_overlay(
            OVERLAY_BASE,
            "[repos.demo]\nconsumers = [\"~/one/default\"]\n",
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains(LOCAL_OVERLAY), "was: {error}");
        assert!(error.contains("forge slugs"), "was: {error}");
    }

    #[test]
    fn an_unreadable_local_overlay_is_refused_not_skipped() {
        // Skipping it would drop its forbidden terms without a word.
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), OVERLAY_BASE);
        std::fs::create_dir(dir.path().join(LOCAL_OVERLAY)).unwrap();
        let error = load(&path).unwrap_err().to_string();
        assert!(error.contains("reading"), "was: {error}");
        assert!(error.contains(LOCAL_OVERLAY), "was: {error}");
    }

    #[test]
    fn a_local_overlay_without_a_registry_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(LOCAL_OVERLAY),
            "[repos.demo]\nforbidden = [\"acme-corp\"]\n",
        )
        .unwrap();
        let error = load(&dir.path().join("repos.toml"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("[repos.demo]"), "was: {error}");
        assert!(error.contains(LOCAL_OVERLAY), "was: {error}");
    }

    #[test]
    fn trust_repos_are_forge_slugs_and_grant_by_any_remote() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repos.toml");
        std::fs::write(
            &path,
            "[trust]\nrepos = [\"Company/Tool\", \"company/other.git\"]\nowners = [\"someone\"]\n",
        )
        .unwrap();
        let registry = load(&path).unwrap();
        let by_repo = BTreeMap::from([(
            "origin".to_owned(),
            "git@forge.example:company/tool.git".to_owned(),
        )]);
        assert!(registry.trust.grants_by_remotes(&by_repo));
        let by_repo_with_git_suffix_configured = BTreeMap::from([(
            "origin".to_owned(),
            "https://forge.example/company/other".to_owned(),
        )]);
        assert!(
            registry
                .trust
                .grants_by_remotes(&by_repo_with_git_suffix_configured)
        );
        let other = BTreeMap::from([(
            "origin".to_owned(),
            "https://forge.example/company/third".to_owned(),
        )]);
        assert!(!registry.trust.grants_by_remotes(&other));
        let by_owner = BTreeMap::from([(
            "upstream".to_owned(),
            "https://forge.example/someone/anything".to_owned(),
        )]);
        assert!(registry.trust.grants_by_remotes(&by_owner));
    }

    #[test]
    fn a_trust_repo_that_is_not_a_slug_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repos.toml");
        std::fs::write(&path, "[trust]\nrepos = [\"~/somewhere\"]\n").unwrap();
        let error = load(&path).unwrap_err().to_string();
        assert!(
            error.contains(
                "[trust] repos takes forge slugs (\"<owner>/<repo>\"); found \"~/somewhere\""
            ),
            "{error}"
        );
    }

    #[test]
    fn a_trusted_table_names_its_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repos.toml");
        std::fs::write(&path, "[trusted.work]\n").unwrap();
        let error = load(&path).unwrap_err().to_string();
        assert!(
            error.contains(
                "[trusted.work] is no longer a registry table; move it to [trust] repos = [\"<owner>/<repo>\"]"
            ),
            "{error}"
        );
    }

    #[test]
    fn a_path_field_names_its_removal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repos.toml");
        std::fs::write(
            &path,
            "[repos.tool]\npath = \"~/tool\"\nupstream = \"https://forge.example/org/tool\"\n\
             origin = \"https://forge.example/ours/tool\"\n",
        )
        .unwrap();
        let error = load(&path).unwrap_err().to_string();
        assert!(
            error.contains(
                "[repos.tool] path is no longer a registry field; delete it — knives finds checkouts by their remotes"
            ),
            "{error}"
        );
    }

    #[test]
    fn every_entry_carrying_a_path_field_is_named_at_once() {
        // Naming the first would take one load per entry to migrate a registry.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repos.toml");
        std::fs::write(
            &path,
            "[repos.zeta]\npath = \"~/z\"\nupstream = \"u1\"\norigin = \"o\"\n\n\
             [repos.alpha]\npath = \"~/a\"\nupstream = \"u2\"\norigin = \"o\"\n\n\
             [repos.clean]\nupstream = \"u3\"\norigin = \"o\"\n",
        )
        .unwrap();
        let error = load(&path).unwrap_err().to_string();
        assert!(
            error.contains(
                "[repos.alpha], [repos.zeta] path is no longer a registry field; delete it — knives finds checkouts by their remotes"
            ),
            "{error}"
        );
        assert!(!error.contains("[repos.clean]"), "{error}");
    }

    #[test]
    fn a_registry_with_both_a_path_field_and_a_trusted_table_names_both_at_once() {
        // The registry that predates this shape has both; naming one per load
        // would take two rounds to migrate it.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repos.toml");
        std::fs::write(
            &path,
            "[repos.tool]\npath = \"~/tool\"\nupstream = \"u\"\norigin = \"o\"\n\n[trusted.work]\n",
        )
        .unwrap();
        let error = load(&path).unwrap_err().to_string();
        assert!(
            error.contains("[trusted.work] is no longer a registry table"),
            "{error}"
        );
        assert!(
            error.contains("[repos.tool] path is no longer a registry field"),
            "{error}"
        );
    }

    #[test]
    fn an_unknown_entry_or_series_key_warns_and_any_other_unknown_key_is_refused() {
        // An entry or a series table names a key it does not read and ignores
        // it, so a shared registry can carry a key only a newer knives reads.
        // The warning quotes a series name that is not a bare TOML key, so it
        // names the table the file has. Every other table keeps
        // `deny_unknown_fields`: a misspelt key would otherwise silently mean
        // its default.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repos.toml");
        std::fs::write(
            &path,
            "[repos.x]\nupstream = \"u\"\norigin = \"o\"\nreleas = \"r\"\n\n\
             [repos.x.series.\"9.2\"]\nbase = \"old\"\nstacked2 = true\n",
        )
        .unwrap();
        let (registry, warnings) = read_registry(&path).unwrap();
        let entry = &registry.repos["x"];
        assert_eq!(entry.release, None);
        assert_eq!(entry.series["9.2"].base, "old");
        assert_eq!(
            warnings,
            [
                format!(
                    "{}: [repos.x] has an unknown key releas; it is ignored",
                    path.display()
                ),
                format!(
                    "{}: [repos.x.series.\"9.2\"] has an unknown key stacked2; it is ignored",
                    path.display()
                ),
            ]
        );
        assert_eq!(load(&path).unwrap(), registry);

        std::fs::write(&path, "[trust]\nrepo = [\"a/b\"]\n").unwrap();
        let error = load(&path).unwrap_err().to_string();
        assert!(error.contains("unknown field"), "{error}");
        assert!(error.contains("repo"), "{error}");

        std::fs::write(&path, "[bogus]\nkey = 1\n").unwrap();
        let error = load(&path).unwrap_err().to_string();
        assert!(error.contains("unknown field"), "{error}");
        assert!(error.contains("bogus"), "{error}");
    }

    #[test]
    fn a_registry_that_sets_every_entry_and_series_key_warns_of_none() {
        // The known keys are read from the types; a key they do not list
        // would be warned of as unknown although knives reads it.
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            dir.path(),
            "[repos.x]\nupstream = \"https://forge.example/org/x\"\norigin = \"o\"\n\
             base = \"dev\"\nrelease = \"r\"\ntest_count_command = \"true\"\n\
             consumers = [\"org/consumer\"]\nworkspaces = \"/w\"\nforbidden = [\"term\"]\n\
             ledger = \"org/ledger\"\n\n\
             [repos.x.series.old]\nbase = \"old\"\nbase_remote = \"origin\"\n\
             publish_remote = \"origin\"\n\n\
             [repos.x.series.stable]\nbase = \"stable\"\npublish_remote = \"release\"\n\n\
             [repos.y]\nupstream = \"https://forge.example/org/y\"\norigin = \"o\"\n\
             release_branch = \"integration\"\n",
        );
        let (registry, warnings) = read_registry(&path).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let entry = &registry.repos["x"];
        assert_eq!(entry.publish_remote(), "release");
        assert_eq!(entry.for_series("old").unwrap().publish_remote(), "origin");
        assert_eq!(
            entry.for_series("stable").unwrap().publish_remote(),
            "release"
        );
    }

    #[test]
    fn a_series_requires_a_distinct_release_remote_to_select_it_explicitly() {
        let path = Path::new("repos.toml");
        for release in ["", "release = \"o\"\n"] {
            let text = format!(
                "[repos.x]\nupstream = \"u\"\norigin = \"o\"\n{release}\
                 [repos.x.series.old]\nbase = \"old\"\npublish_remote = \"release\"\n"
            );
            let error = parse(&text, path).unwrap_err().to_string();
            assert!(
                error.contains("repository release remote distinct from origin"),
                "{error}"
            );
        }
    }

    #[test]
    fn two_entries_sharing_an_upstream_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repos.toml");
        std::fs::write(
            &path,
            "[repos.a]\nupstream = \"https://forge.example/org/tool\"\n\
             origin = \"https://forge.example/ours/tool\"\n\
             [repos.b]\nupstream = \"git@forge.example:org/tool.git\"\n\
             origin = \"https://forge.example/theirs/tool\"\n",
        )
        .unwrap();
        let error = load(&path).unwrap_err().to_string();
        assert!(
            error.contains(
                "[repos.a] and [repos.b] share upstream https://forge.example/org/tool; identity must be unique"
            ),
            "{error}"
        );
    }

    #[test]
    fn two_upstreams_with_one_owner_and_name_on_different_hosts_are_rejected() {
        // Two forges can each hold an `acme/tool`; the ledger and the state
        // keep a fork under `<owner>/<name>` alone, so both would read and
        // write one ledger directory and one set of claims.
        let dir = tempfile::tempdir().unwrap();
        let text = "[repos.a]\nupstream = \"https://forge.example/Acme/Tool\"\n\
                    origin = \"https://forge.example/ours/tool\"\n\
                    [repos.b]\nupstream = \"git@other.example:acme/tool.git\"\n\
                    origin = \"https://other.example/theirs/tool\"\n";
        let error = load(&write(dir.path(), text)).unwrap_err().to_string();
        assert!(
            error.contains("[repos.a] and [repos.b] are both kept under acme/tool"),
            "{error}"
        );
    }

    #[test]
    fn an_entry_without_path_loads_and_workspaces_is_a_preference() {
        let _lock = environment_lock();
        let environment = EnvironmentGuard::capture(&["HOME"]);
        let dir = tempfile::tempdir().unwrap();
        environment.set("HOME", dir.path().to_str().unwrap());
        let path = dir.path().join("repos.toml");
        std::fs::write(
            &path,
            "[repos.tool]\nupstream = \"https://forge.example/org/tool\"\n\
             origin = \"https://forge.example/ours/tool\"\nworkspaces = \"~/.worktrees/tool\"\n",
        )
        .unwrap();
        let registry = load(&path).unwrap();
        let entry = &registry.repos["tool"];
        assert_eq!(
            entry.workspaces.as_deref(),
            Some(dir.path().join(".worktrees/tool").as_path())
        );
    }

    #[test]
    fn a_relative_workspaces_directory_is_resolved_against_the_config_home() {
        // One resolution for every registry path, so a value that works for a
        // trust root cannot silently mean something else for `workspaces`.
        let dir = tempfile::tempdir().unwrap();
        let text = "[repos.tool]\nupstream = \"u\"\norigin = \"o\"\n\
                    workspaces = \"worktrees/tool\"\n";
        let registry = load(&write(dir.path(), text)).unwrap();
        assert_eq!(
            registry.repos["tool"].workspaces.as_deref(),
            Some(dir.path().join("worktrees").join("tool").as_path())
        );
    }

    #[test]
    fn an_empty_workspaces_directory_is_a_config_error() {
        // Empty resolves to the config home itself, which would put every branch
        // workspace beside the state file and the ledger.
        let dir = tempfile::tempdir().unwrap();
        let text = "[repos.tool]\nupstream = \"u\"\norigin = \"o\"\n\
                    workspaces = \"\"\n";
        let error = load(&write(dir.path(), text)).unwrap_err().to_string();
        assert!(error.contains("workspaces"), "was: {error}");
        assert!(error.contains("empty"), "was: {error}");
    }

    #[test]
    fn trust_rules_parse_and_expand() {
        let _lock = environment_lock();
        let environment = EnvironmentGuard::capture(&["HOME"]);
        environment.set("HOME", "/home/someone");
        let dir = tempfile::tempdir().unwrap();
        let text = "[trust]\nroots = [\"~/agent-c\"]\nowners = [\"some-owner\", \"some-org\"]\n";
        let path = write(dir.path(), text);
        let registry = load(&path).unwrap();
        assert_eq!(
            registry.trust.roots,
            vec![PathBuf::from("/home/someone/agent-c")]
        );
        assert_eq!(
            registry.trust.owners,
            vec!["some-owner".to_owned(), "some-org".to_owned()]
        );
    }

    #[test]
    fn a_tilde_path_is_refused_by_name_when_there_is_no_home_to_expand_it() {
        // Left unexpanded, `~/ws` is a relative path and `knives start` would
        // open workspaces under `<cwd>/~/ws`. Every offending key is named.
        let _lock = environment_lock();
        let environment = EnvironmentGuard::capture(&["HOME"]);
        environment.remove("HOME");
        let dir = tempfile::tempdir().unwrap();
        let text = "[repos.demo]\nupstream = \"u\"\norigin = \"o\"\nworkspaces = \"~/ws/demo\"\n\n\
                    [repos.plain]\nupstream = \"u2\"\norigin = \"o\"\nworkspaces = \"/abs/plain\"\n\n\
                    [trust]\nroots = [\"~\", \"/abs/root\"]\n";
        let error = load(&write(dir.path(), text)).unwrap_err().to_string();
        assert!(error.contains(NO_HOME), "{error}");
        assert!(
            error.contains("[repos.demo] workspaces = \"~/ws/demo\" needs HOME"),
            "{error}"
        );
        assert!(
            error.contains("[trust] roots = \"~\" needs HOME"),
            "{error}"
        );
        assert!(!error.contains("plain"), "{error}");
        assert!(!error.contains("/abs/root"), "{error}");

        // Without a tilde anywhere, a missing home is not the registry's problem.
        let absolute = "[repos.plain]\nupstream = \"u\"\norigin = \"o\"\nworkspaces = \"/abs/plain\"\n\
                        [trust]\nroots = [\"/abs/root\"]\n";
        let registry = load(&write(dir.path(), absolute)).unwrap();
        assert_eq!(
            registry.repos["plain"].workspaces,
            Some(PathBuf::from("/abs/plain"))
        );
    }

    #[test]
    fn a_tilde_path_resolves_the_same_way_the_plugin_resolves_it() {
        // `workspaces` and `[trust] roots` go through this expansion, and the
        // plugin's tool-argument matcher expands `~` the same way. The two sides
        // disagreeing once meant a `~/...` entry was a working allowlist entry
        // and a broken CLI entry, so the trust set and the tool covered
        // different directories.
        let _lock = environment_lock();
        let environment = EnvironmentGuard::capture(&["HOME"]);
        environment.set("HOME", "/home/someone");
        assert_eq!(
            expand_registry_path(Path::new("~/repos/x"), Path::new("/cfg")),
            PathBuf::from("/home/someone/repos/x")
        );
        assert_eq!(
            expand_registry_path(Path::new("~"), Path::new("/cfg")),
            PathBuf::from("/home/someone")
        );
    }

    #[test]
    fn a_relative_path_resolves_against_the_config_home_not_the_cwd() {
        assert_eq!(
            expand_registry_path(Path::new("repos/x"), Path::new("/cfg")),
            PathBuf::from("/cfg/repos/x")
        );
    }

    #[test]
    fn an_absolute_path_is_left_alone() {
        assert_eq!(
            expand_registry_path(Path::new("/abs/x"), Path::new("/cfg")),
            PathBuf::from("/abs/x")
        );
    }

    #[test]
    fn a_missing_file_is_an_empty_registry() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(&dir.path().join("absent.toml")).unwrap().is_empty());
    }
}
