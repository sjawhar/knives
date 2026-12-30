#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]
#![allow(
    clippy::unused_self,
    unreachable_pub,
    dead_code,
    reason = "a test fixture included by path: method form keeps call sites readable, and not every test target uses every helper"
)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

/// The environment every git, jj and knives a test starts runs in, set once for
/// the whole process before `main`.
#[path = "isolation.rs"]
mod isolation;

#[path = "historical_capture.rs"]
pub mod historical_capture;

pub struct Lab {
    temp: TempDir,
    trunk: String,
    pub(crate) upstream: PathBuf,
    pub(crate) work: PathBuf,
    pub(crate) second: PathBuf,
    pub(crate) maintainer: PathBuf,
}

impl Lab {
    pub(crate) fn new() -> Self {
        Self::with_trunk("main")
    }

    pub(crate) fn with_trunk(trunk: &str) -> Self {
        let temp = TempDir::new().expect("create lab directory");
        Self::build(temp, trunk)
    }

    /// [`Self::new`] in a directory under `parent`, so that one scan root
    /// (`HOME`) holds the checkouts of several labs, each its own fork.
    pub(crate) fn new_in(parent: &Path) -> Self {
        let temp = TempDir::new_in(parent).expect("create lab directory");
        Self::build(temp, "main")
    }

    fn build(temp: TempDir, trunk: &str) -> Self {
        let temp = historical_capture::retained(temp, "lab");
        let upstream = temp.path().join("upstream.git");
        let origin = temp.path().join("origin.git");
        let seed = temp.path().join("seed");
        let maintainer = temp.path().join("maintainer");
        let work = temp.path().join("work");
        let second = temp.path().join("second");

        git(
            temp.path(),
            trunk,
            ["init", "--bare", upstream.to_str().expect("utf-8 path")],
        );
        git(
            temp.path(),
            trunk,
            ["init", "--bare", origin.to_str().expect("utf-8 path")],
        );
        git(
            temp.path(),
            trunk,
            [
                "clone",
                upstream.to_str().expect("utf-8 path"),
                seed.to_str().expect("utf-8 path"),
            ],
        );
        std::fs::write(seed.join("README.md"), "seed\n").expect("write seed");
        git(&seed, trunk, ["add", "README.md"]);
        git(&seed, trunk, ["commit", "-m", "seed"]);
        git(&seed, trunk, ["branch", "-M", trunk]);
        git(&seed, trunk, ["push", "origin", trunk]);
        git(
            &seed,
            trunk,
            [
                "remote",
                "add",
                "fork",
                origin.to_str().expect("utf-8 path"),
            ],
        );
        git(&seed, trunk, ["push", "fork", trunk]);
        git(
            temp.path(),
            trunk,
            [
                "clone",
                upstream.to_str().expect("utf-8 path"),
                maintainer.to_str().expect("utf-8 path"),
            ],
        );
        jj(
            temp.path(),
            [
                "git",
                "clone",
                origin.to_str().expect("utf-8 path"),
                work.to_str().expect("utf-8 path"),
            ],
        );
        configure_jj_repo_identity(&work);
        jj(
            &work,
            [
                "git",
                "remote",
                "add",
                "upstream",
                upstream.to_str().expect("utf-8 path"),
            ],
        );
        jj(&work, ["git", "fetch", "--remote", "upstream"]);
        jj(
            temp.path(),
            [
                "git",
                "clone",
                origin.to_str().expect("utf-8 path"),
                second.to_str().expect("utf-8 path"),
            ],
        );
        configure_jj_repo_identity(&second);

        Self {
            temp,
            trunk: trunk.to_owned(),
            upstream,
            work,
            second,
            maintainer,
        }
    }

    pub(crate) fn branch(&self, name: &str, file: &str, content: &str) {
        self.branch_with_bytes(name, file, content.as_bytes());
    }

    /// [`Self::branch`] with content that need not be UTF-8.
    pub(crate) fn branch_with_bytes(&self, name: &str, file: &str, content: &[u8]) {
        let origin_trunk = format!("{}@origin", self.trunk);
        jj(&self.work, ["new", "-r", &origin_trunk, "-m", name]);
        std::fs::write(self.work.join(file), content).expect("write branch content");
        jj(&self.work, ["bookmark", "create", name, "-r", "@"]);
        jj(&self.work, ["new"]);
    }

    pub(crate) fn push_branch(&self, name: &str) {
        jj(
            &self.work,
            ["git", "push", "--remote", "origin", "--bookmark", name],
        );
    }

    pub(crate) fn advance_origin_branch(&self, name: &str, content: &str) {
        jj(&self.second, ["git", "fetch", "--remote", "origin"]);
        jj(
            &self.second,
            ["bookmark", "track", name, "--remote", "origin"],
        );
        let remote_branch = format!("{name}@origin");
        jj(
            &self.second,
            ["new", "-r", &remote_branch, "-m", "origin advance"],
        );
        std::fs::write(self.second.join("origin-advance.txt"), content)
            .expect("write origin advance");
        jj(&self.second, ["bookmark", "set", name, "-r", "@"]);
        jj(&self.second, ["new"]);
        jj(
            &self.second,
            ["git", "push", "--remote", "origin", "--bookmark", name],
        );
    }

    /// A branch some other clone pushed to origin, forked from `base` — a revset
    /// in the second clone, such as `main@origin` or `feat/ours@origin` — and
    /// touching `<name>.txt`. After the work checkout fetches, it is
    /// `<name>@origin` there: an untracked remote bookmark, which jj's default
    /// `immutable_heads()` pins along with every commit beneath it.
    pub(crate) fn foreign_origin_branch(&self, base: &str, name: &str, content: &str) {
        jj(&self.second, ["git", "fetch", "--remote", "origin"]);
        jj(&self.second, ["new", "-r", base, "-m", name]);
        std::fs::write(self.second.join(format!("{name}.txt")), content)
            .expect("write foreign branch");
        jj(&self.second, ["bookmark", "create", name, "-r", "@"]);
        jj(&self.second, ["new"]);
        jj(
            &self.second,
            ["git", "push", "--remote", "origin", "--bookmark", name],
        );
    }

    pub(crate) fn publish_pull(&self, branch: &str, number: u64) {
        let destination = format!("refs/heads/{branch}:refs/pull/{number}/head");
        git(&self.work, &self.trunk, ["push", "upstream", &destination]);
    }

    pub(crate) fn squash_merge_pull(&self, number: u64, changed_content: Option<&str>) {
        let pull = format!("refs/pull/{number}/head:refs/remotes/origin/pull/{number}/head");
        git(&self.maintainer, &self.trunk, ["fetch", "origin", &pull]);
        git(
            &self.maintainer,
            &self.trunk,
            ["checkout", self.trunk.as_str()],
        );
        let pull = format!("origin/pull/{number}/head");
        git(&self.maintainer, &self.trunk, ["merge", "--squash", &pull]);
        if let Some(content) = changed_content {
            std::fs::write(self.maintainer.join("feature.txt"), content)
                .expect("alter squashed content");
            git(&self.maintainer, &self.trunk, ["add", "feature.txt"]);
        }
        git(
            &self.maintainer,
            &self.trunk,
            ["commit", "-m", "squash merge"],
        );
        git(
            &self.maintainer,
            &self.trunk,
            ["push", "origin", self.trunk.as_str()],
        );
        jj(&self.work, ["git", "fetch", "--remote", "upstream"]);
    }

    /// Merge a published pull into upstream's trunk with a real merge commit,
    /// the way a merge-commit forge button does: the branch tip itself becomes
    /// an ancestor of the trunk.
    pub(crate) fn merge_pull_with_merge_commit(&self, number: u64) {
        self.merge_pull_with_merge_commit_unfetched(number);
        jj(&self.work, ["git", "fetch", "--remote", "upstream"]);
    }

    /// [`Self::merge_pull_with_merge_commit`] without the work checkout
    /// fetching upstream afterwards: its `main@upstream` view stays behind.
    pub(crate) fn merge_pull_with_merge_commit_unfetched(&self, number: u64) {
        let pull = format!("refs/pull/{number}/head:refs/remotes/origin/pull/{number}/head");
        git(&self.maintainer, &self.trunk, ["fetch", "origin", &pull]);
        git(
            &self.maintainer,
            &self.trunk,
            ["checkout", self.trunk.as_str()],
        );
        let pull = format!("origin/pull/{number}/head");
        git(
            &self.maintainer,
            &self.trunk,
            ["merge", "--no-ff", "-m", "merge pull", &pull],
        );
        git(
            &self.maintainer,
            &self.trunk,
            ["push", "origin", self.trunk.as_str()],
        );
    }

    /// Fast-forward upstream's trunk to a published pull, as a fast-forward
    /// merge or a direct push lands it: the branch's commits become the
    /// trunk's own first-parent line, with no merge commit.
    pub(crate) fn fast_forward_pull(&self, number: u64) {
        let pull = format!("refs/pull/{number}/head:refs/remotes/origin/pull/{number}/head");
        git(&self.maintainer, &self.trunk, ["fetch", "origin", &pull]);
        git(
            &self.maintainer,
            &self.trunk,
            ["checkout", self.trunk.as_str()],
        );
        let pull = format!("origin/pull/{number}/head");
        git(&self.maintainer, &self.trunk, ["merge", "--ff-only", &pull]);
        git(
            &self.maintainer,
            &self.trunk,
            ["push", "origin", self.trunk.as_str()],
        );
        jj(&self.work, ["git", "fetch", "--remote", "upstream"]);
    }

    /// Bring the fork's trunk up to upstream's and fetch it into the work
    /// checkout, so `main@origin` is ahead of a `main@upstream` view nobody
    /// refreshed.
    pub(crate) fn mirror_upstream_trunk_to_origin(&self) {
        let refspec = format!("{0}:{0}", self.trunk);
        git(
            &self.maintainer,
            &self.trunk,
            [
                "push",
                self.temp_origin().to_str().expect("utf-8 path"),
                &refspec,
            ],
        );
        jj(&self.work, ["git", "fetch", "--remote", "origin"]);
    }

    pub(crate) fn rebase_and_force_push(&self, branch: &str) {
        jj(&self.work, ["git", "fetch", "--remote", "upstream"]);
        let upstream_trunk = format!("{}@upstream", self.trunk);
        jj(&self.work, ["rebase", "-b", branch, "-o", &upstream_trunk]);
        jj(
            &self.work,
            ["git", "push", "--remote", "origin", "--bookmark", branch],
        );
    }

    pub(crate) fn advance_upstream(&self, content: &str) {
        self.advance_upstream_unfetched(content);
        jj(&self.work, ["git", "fetch", "--remote", "upstream"]);
    }

    /// Commit `file` on upstream's trunk (creating its directories) and fetch it into
    /// the work checkout, so `<trunk>@upstream` carries it.
    pub(crate) fn upstream_trunk_file(&self, file: &str, content: &str) {
        let path = self.maintainer.join(file);
        std::fs::create_dir_all(path.parent().expect("file has a parent")).expect("create dirs");
        std::fs::write(&path, content).expect("write upstream trunk file");
        git(&self.maintainer, &self.trunk, ["add", file]);
        git(
            &self.maintainer,
            &self.trunk,
            ["commit", "-m", "upstream trunk file"],
        );
        git(
            &self.maintainer,
            &self.trunk,
            ["push", "origin", self.trunk.as_str()],
        );
        jj(&self.work, ["git", "fetch", "--remote", "upstream"]);
    }

    /// A branch of upstream's own, forked from its trunk tip and pushed there:
    /// somebody else's work, visible here as `<name>@upstream` after the fetch.
    pub(crate) fn upstream_branch(&self, name: &str, file: &str, content: &str) {
        git(
            &self.maintainer,
            &self.trunk,
            ["checkout", "-b", name, self.trunk.as_str()],
        );
        std::fs::write(self.maintainer.join(file), content).expect("write upstream branch");
        git(&self.maintainer, &self.trunk, ["add", file]);
        git(&self.maintainer, &self.trunk, ["commit", "-m", name]);
        git(&self.maintainer, &self.trunk, ["push", "origin", name]);
        git(
            &self.maintainer,
            &self.trunk,
            ["checkout", self.trunk.as_str()],
        );
        jj(&self.work, ["git", "fetch", "--remote", "upstream"]);
    }

    /// An annotated tag of upstream's own on `revision` in its repository, pushed
    /// there and fetched: `<name>` and `<name>@upstream` here.
    pub(crate) fn upstream_tag(&self, name: &str, revision: &str) {
        git(
            &self.maintainer,
            &self.trunk,
            [
                "-c",
                "tag.gpgSign=false",
                "tag",
                "-a",
                "-m",
                name,
                name,
                revision,
            ],
        );
        git(&self.maintainer, &self.trunk, ["push", "origin", name]);
        jj(&self.work, ["git", "fetch", "--remote", "upstream"]);
    }

    /// A commit on upstream's own branch `name`, pushed there, without the
    /// work checkout fetching upstream afterwards: its `<name>@upstream`
    /// view stays behind.
    pub(crate) fn advance_upstream_branch_unfetched(&self, name: &str, content: &str) {
        git(&self.maintainer, &self.trunk, ["checkout", name]);
        std::fs::write(self.maintainer.join("UPSTREAM.md"), content)
            .expect("write upstream branch advance");
        git(&self.maintainer, &self.trunk, ["add", "UPSTREAM.md"]);
        git(
            &self.maintainer,
            &self.trunk,
            ["commit", "-m", "advance the upstream branch"],
        );
        git(&self.maintainer, &self.trunk, ["push", "origin", name]);
        git(
            &self.maintainer,
            &self.trunk,
            ["checkout", self.trunk.as_str()],
        );
    }

    /// [`Self::advance_upstream`] without the work checkout fetching upstream
    /// afterwards: its `main@upstream` view stays behind.
    pub(crate) fn advance_upstream_unfetched(&self, content: &str) {
        std::fs::write(self.maintainer.join("UPSTREAM.md"), content)
            .expect("write upstream advance");
        git(&self.maintainer, &self.trunk, ["add", "UPSTREAM.md"]);
        git(
            &self.maintainer,
            &self.trunk,
            ["commit", "-m", "advance upstream"],
        );
        git(
            &self.maintainer,
            &self.trunk,
            ["push", "origin", self.trunk.as_str()],
        );
    }

    pub(crate) fn consumer_with_pin_history(
        &self,
        file: &str,
        checkout_content: &str,
        origin_content: &str,
    ) -> PathBuf {
        let origin = self.temp.path().join("consumer-origin.git");
        let seed = self.temp.path().join("consumer-seed");
        let consumer = self.temp.path().join("consumer");
        git(
            self.temp.path(),
            &self.trunk,
            ["init", "--bare", origin.to_str().expect("utf-8 path")],
        );
        git(
            self.temp.path(),
            &self.trunk,
            [
                "clone",
                origin.to_str().expect("utf-8 path"),
                seed.to_str().expect("utf-8 path"),
            ],
        );
        std::fs::write(seed.join("README.md"), "seed\n").expect("write consumer seed");
        git(&seed, &self.trunk, ["add", "README.md"]);
        git(&seed, &self.trunk, ["commit", "-m", "seed consumer"]);
        git(&seed, &self.trunk, ["push", "origin", self.trunk.as_str()]);
        git(
            self.temp.path(),
            &self.trunk,
            [
                "clone",
                origin.to_str().expect("utf-8 path"),
                consumer.to_str().expect("utf-8 path"),
            ],
        );

        std::fs::write(consumer.join(file), checkout_content).expect("write checkout pin");
        git(&consumer, &self.trunk, ["add", file]);
        git(&consumer, &self.trunk, ["commit", "-m", "old pin"]);
        git(
            &consumer,
            &self.trunk,
            ["push", "origin", self.trunk.as_str()],
        );

        std::fs::write(consumer.join(file), origin_content).expect("write origin pin");
        git(&consumer, &self.trunk, ["add", file]);
        git(&consumer, &self.trunk, ["commit", "-m", "new pin"]);
        git(
            &consumer,
            &self.trunk,
            ["push", "origin", self.trunk.as_str()],
        );
        git(&consumer, &self.trunk, ["reset", "--hard", "HEAD~1"]);
        git(&consumer, &self.trunk, ["fetch"]);

        consumer
    }

    pub(crate) fn octopus(&self, name: &str, first: &str, second: &str) {
        let origin_trunk = format!("{}@origin", self.trunk);
        jj(
            &self.work,
            [
                "new",
                "-r",
                &origin_trunk,
                "-r",
                first,
                "-r",
                second,
                "-m",
                name,
            ],
        );
        jj(&self.work, ["bookmark", "create", name, "-r", "@"]);
        jj(&self.work, ["new"]);
    }

    /// [`Self::octopus`], its conflicts then written with `second`'s side
    /// before `first`'s: what jj writes for that merge where `second`'s commit
    /// id sorts below `first`'s, as the sjawhar/jj fork from 0.46.0 merges three
    /// or more commits in the order of their commit ids (sjawhar/jj#4). Written
    /// in process with the sides in that order, so a test does not depend on
    /// which commit id sorts first; the working copy is left on the trunk.
    pub(crate) fn octopus_with_second_side_first(&self, name: &str, first: &str, second: &str) {
        use jj_lib::repo::Repo as _;

        self.octopus(name, first, second);
        jj(&self.work, ["new", &format!("{}@origin", self.trunk)]);
        let settings = jj_lib::settings::UserSettings::from_config_and_home_dir(
            jj_lib::config::StackedConfig::with_defaults(),
            None,
        )
        .expect("default jj settings");
        let workspace = jj_lib::default_backend_factories::default_workspace_loader_factory()
            .create(&self.work)
            .expect("find the work checkout")
            .load(
                &settings,
                &jj_lib::default_backend_factories::default_backend_factories(),
                &jj_lib::default_backend_factories::default_working_copy_factories(),
            )
            .expect("load the work checkout");
        let repo = ready(workspace.repo_loader().load_at_head(None)).expect("load the repository");
        let octopus = repo
            .view()
            .get_local_bookmark(jj_lib::ref_name::RefName::new(name))
            .as_normal()
            .map(|id| repo.store().get_commit(id).expect("read the octopus"))
            .expect("the octopus's bookmark names one commit");
        let parents = ready(octopus.parents()).expect("read the octopus's parents");
        let [trunk, first, second] = parents.as_slice() else {
            panic!("the octopus has the trunk and two members as parents");
        };
        let sides = jj_lib::merge::Merge::from_vec(vec![
            (second.tree(), second.conflict_label()),
            (trunk.tree(), trunk.conflict_label()),
            (first.tree(), first.conflict_label()),
        ]);
        let tree = ready(jj_lib::merged_tree::MergedTree::merge_no_resolve(sides).resolve())
            .expect("merge the octopus's parents");
        assert!(tree.has_conflict(), "the members conflict");
        let mut tx = repo.start_transaction();
        let builder = ready(tx.repo_mut().rewrite_commit(&octopus));
        ready(builder.set_tree(tree).write()).expect("write the octopus again");
        ready(tx.repo_mut().rebase_descendants()).expect("move the octopus's bookmark");
        ready(tx.commit("octopus with the second member's side first"))
            .expect("commit the octopus");
    }

    pub(crate) fn rewrite_local_branch(&self, branch: &str, content: &str) {
        jj(&self.work, ["edit", branch]);
        std::fs::write(self.work.join("feature.txt"), content).expect("rewrite branch");
        jj(&self.work, ["bookmark", "set", branch, "-r", "@"]);
        jj(&self.work, ["new"]);
    }

    /// Push `branch` from the work checkout and track it in the second clone,
    /// so both clones can rewrite it.
    pub(crate) fn track_in_second_clone(&self, branch: &str) {
        self.push_branch(branch);
        jj(&self.second, ["git", "fetch", "--remote", "origin"]);
        let remote_branch = format!("{branch}@origin");
        jj(&self.second, ["bookmark", "track", &remote_branch]);
    }

    /// Rewrite `branch` in the second clone and push it: the shape another
    /// agent's force-push leaves, which the next fetch in the work checkout
    /// turns into a divergent bookmark when the work checkout rewrote it too.
    pub(crate) fn rewrite_in_second_clone(&self, branch: &str, content: &str) {
        jj(&self.second, ["edit", "--ignore-immutable", branch]);
        std::fs::write(self.second.join("feature.txt"), content).expect("rewrite second clone");
        jj(&self.second, ["bookmark", "set", branch, "-r", "@"]);
        jj(&self.second, ["new"]);
        jj(
            &self.second,
            ["git", "push", "--remote", "origin", "--bookmark", branch],
        );
    }

    pub(crate) fn rewrite_in_both_clones(&self, branch: &str) {
        self.track_in_second_clone(branch);
        self.rewrite_local_branch(branch, "work rewrite\n");
        self.rewrite_in_second_clone(branch, "second rewrite\n");
        jj(&self.work, ["git", "fetch", "--remote", "origin"]);
    }

    pub(crate) fn revision(&self, directory: &Path, revision: &str, template: &str) -> String {
        jj_output(
            directory,
            [
                "--ignore-working-copy",
                "log",
                "--no-graph",
                "-r",
                revision,
                "-T",
                template,
            ],
        )
    }

    pub(crate) fn work_path(&self) -> &Path {
        &self.work
    }

    pub fn temp_path(&self) -> &Path {
        self.temp.path()
    }

    pub(crate) fn temp_origin(&self) -> PathBuf {
        self.temp.path().join("origin.git")
    }

    pub(crate) fn repo_entry_with_release_branch(&self, name: &str) -> knives::config::RepoEntry {
        knives::config::RepoEntry {
            release_branch: Some(name.to_owned()),
            // The work directory deliberately stands in for origin, per lab convention.
            ..knives::config::RepoEntry::new(
                self.upstream.display().to_string(),
                self.work.display().to_string(),
            )
        }
    }

    /// Point the work checkout's `upstream` remote at the forge URL `url`,
    /// which git rewrites to the lab's upstream repository when it fetches.
    ///
    /// Every other lab fork's upstream is a filesystem path, which names no
    /// forge repository, so its claims, sightings and ledger are kept under
    /// its registry key and a reader keyed by that key looks right. A fork
    /// whose upstream is a forge URL, as every real one is, is kept under
    /// the URL's lowercase `<owner>/<name>` instead.
    pub(crate) fn upstream_at_forge_url(&self, url: &str) {
        let rewrite = format!("url.{}.insteadOf", self.upstream.display());
        git(&self.work, &self.trunk, ["config", &rewrite, url]);
        git(
            &self.work,
            &self.trunk,
            ["remote", "set-url", "upstream", url],
        );
    }

    /// Point the work checkout's `origin` remote at the forge URL `url`,
    /// which git rewrites to the lab's origin repository when it fetches or
    /// pushes: the spelling a real fork's `origin` remote and its registry
    /// entry share.
    pub(crate) fn origin_at_forge_url(&self, url: &str) {
        let rewrite = format!("url.{}.insteadOf", self.temp_origin().display());
        git(&self.work, &self.trunk, ["config", &rewrite, url]);
        git(
            &self.work,
            &self.trunk,
            ["remote", "set-url", "origin", url],
        );
    }
}
/// A registry entry for the lab's work checkout, which stands in for origin.
pub fn lab_entry(lab: &Lab) -> knives::config::RepoEntry {
    knives::config::RepoEntry::new(
        lab.upstream.display().to_string(),
        lab.work.display().to_string(),
    )
}

/// The lab's work checkout bound to `entry` under the registry name `name`, with
/// the remotes the checkout really declares.
pub fn lab_fork<'a>(
    lab: &Lab,
    name: &str,
    entry: &'a knives::config::RepoEntry,
) -> knives::bind::Fork<'a> {
    knives::bind::Fork {
        name: knives::ids::RepoName::new(name),
        upstream: entry.upstream_name(name),
        entry,
        checkout: knives::bind::Checkout {
            path: lab.work.clone(),
            remotes: knives::bind::remotes(&lab.work).expect("read the work checkout's remotes"),
        },
    }
}
/// Registry home plus a local consumer for release tests. The registry deliberately
/// keeps no local consumer path: command helpers supply this checkout via
/// `--consumer`, as production callers must.
pub fn release_test_home(lab: &Lab) -> (tempfile::TempDir, std::path::PathBuf) {
    release_test_home_pinned(
        lab,
        "branch = \"release/2026-08-03\"",
        "branch = \"release/2026-08-04\"",
    )
}

/// [`release_test_home`] with the consumer's checkout and origin pins spelled by
/// the caller: `branch = "…"` follows a release, `rev = "…"` freezes on one.
pub fn release_test_home_pinned(
    lab: &Lab,
    checkout_pin: &str,
    origin_pin: &str,
) -> (tempfile::TempDir, std::path::PathBuf) {
    let consumer = lab.consumer_with_pin_history(
        "pyproject.toml",
        &format!("work = {{ git = \"https://forge.invalid/acme/work.git\", {checkout_pin} }}\n"),
        &format!("work = {{ git = \"https://forge.invalid/acme/work.git\", {origin_pin} }}\n"),
    );
    let home = tempfile::tempdir().expect("create config home");
    let home = historical_capture::retained(home, "config-home");
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.demo]\nupstream = \"{}\"\norigin = \"https://forge.invalid/acme/work.git\"\n",
            lab.upstream.display(),
        ),
    )
    .expect("write registry");
    std::fs::write(
        home.path().join("local-consumer"),
        consumer.display().to_string(),
    )
    .expect("write local consumer fixture path");
    (home, consumer)
}
/// The commit `revision` resolves to in the work checkout right now.
pub fn commit_at(lab: &Lab, revision: &str) -> knives::ids::CommitId {
    knives::jj::Repo::open(&lab.work)
        .expect("open to resolve a revision")
        .resolve_commit(revision)
        .expect("resolve revision")
}

/// The commits a release named `name` has as parents right now.
pub fn release_parents(lab: &Lab, name: &str) -> Vec<knives::ids::CommitId> {
    knives::jj::Repo::open(&lab.work)
        .expect("open for release parents")
        .parents_of(name)
        .expect("read release parents")
        .into_iter()
        .map(|parent| parent.commit)
        .collect()
}

/// Operation ids in the shared op log, newest first.
pub fn operation_ids(repo: &std::path::Path) -> Vec<String> {
    let output = Command::new("jj")
        .args([
            "--ignore-working-copy",
            "op",
            "log",
            "--no-graph",
            "-T",
            "id ++ \"\\n\"",
        ])
        .current_dir(repo)
        .env("JJ_USER", "Knives Lab")
        .env("JJ_EMAIL", "knives-lab@example.test")
        .output()
        .expect("read op log");
    assert!(output.status.success(), "read op log");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// How many operations of the op log at `repo` merge others: jj makes one
/// where two operations were made on the same operation and a later jj
/// command, or knives' own load, reconciles them.
pub fn merge_operations(repo: &Path) -> usize {
    let output = Command::new("jj")
        .args([
            "--ignore-working-copy",
            "op",
            "log",
            "--no-graph",
            "-T",
            "parents.len() ++ \"\\n\"",
        ])
        .current_dir(repo)
        .output()
        .expect("read op log");
    assert!(output.status.success(), "read op log");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| {
            line.trim()
                .parse::<usize>()
                .is_ok_and(|parents| parents > 1)
        })
        .count()
}

/// Make the op log at `repo` hold an operation that merges two others: one
/// operation made on its head, and one more made with `jj --at-operation`
/// on that same head, as two sessions committing at once make them; the
/// next jj command reconciles them into a merge operation, which it asserts.
/// Each makes a bookmark at the trunk, and that next command deletes both,
/// so the bookmarks are as they were.
pub fn merge_two_operations(repo: &Path) {
    let head = operation_ids(repo)
        .into_iter()
        .next()
        .expect("the op log has a head");
    let before = merge_operations(repo);
    jj(
        repo,
        [
            "--ignore-working-copy",
            "bookmark",
            "create",
            "merged-one",
            "-r",
            "trunk()",
        ],
    );
    jj(
        repo,
        [
            "--ignore-working-copy",
            "--at-operation",
            head.as_str(),
            "bookmark",
            "create",
            "merged-two",
            "-r",
            "trunk()",
        ],
    );
    jj(
        repo,
        [
            "--ignore-working-copy",
            "bookmark",
            "delete",
            "merged-one",
            "merged-two",
        ],
    );
    assert_eq!(
        merge_operations(repo),
        before + 1,
        "fixture: the op log holds one more merge operation"
    );
}
#[derive(Clone, Copy)]
pub enum ReleaseOutput {
    Text,
    Json,
}

impl ReleaseOutput {
    const fn flag(self) -> &'static str {
        match self {
            Self::Text => "--text",
            Self::Json => "--json",
        }
    }
}

pub fn release_command(
    lab: &Lab,
    home: &tempfile::TempDir,
    output: ReleaseOutput,
    args: &[&str],
) -> Command {
    release_command_with_binary((lab, home), output, args, &knives_binary())
}

/// The same isolated release command, borrowing its lab and configuration home
/// together and using an actual supplied binary.
pub fn release_command_with_binary(
    (lab, home): (&Lab, &tempfile::TempDir),
    output: ReleaseOutput,
    args: &[&str],
    binary: &Path,
) -> Command {
    let mut command = Command::new(binary);
    command.args([output.flag(), "release", "--repo", "demo"]);
    let local_consumer = home.path().join("local-consumer");
    if local_consumer.exists() {
        let consumer =
            std::fs::read_to_string(&local_consumer).expect("read local consumer fixture path");
        command.args(["--consumer", consumer.trim()]);
    }
    command.args(args);
    command
        .current_dir(&lab.work)
        .env("KNIVES_CONFIG_HOME", home.path())
        .env("HOME", lab.temp_path());
    command
}

/// `knives start <branch> --repo demo --why test` from the work checkout, for
/// callers that add an environment variable before running it.
pub fn start_command(lab: &Lab, home: &tempfile::TempDir, branch: &str) -> Command {
    let mut command = Command::new(knives_binary());
    command
        .args(["--text", "start", branch, "--repo", "demo", "--why", "test"])
        .current_dir(&lab.work)
        .env("KNIVES_CONFIG_HOME", home.path())
        .env("HOME", lab.temp_path());
    command
}

/// Run `knives start <branch> --repo demo --why test` from the work checkout.
pub fn knives_start(lab: &Lab, home: &tempfile::TempDir, branch: &str) -> std::process::Output {
    historical_capture::output(&mut start_command(lab, home, branch)).expect("run knives start")
}

/// Run the knives binary's release command for the `demo` repo in `lab`.
pub fn knives_release(lab: &Lab, home: &tempfile::TempDir, args: &[&str]) -> std::process::Output {
    historical_capture::output(&mut release_command(lab, home, ReleaseOutput::Text, args))
        .expect("run knives release")
}

/// [`knives_release`] of `args`, run again with the `--allow-drop` of each
/// drop a refusal names (its `  name each drop: ` line) until no refusal
/// names one more, for a test whose drops are not what it checks: an older
/// knives took a bare `--allow-drop` for every drop at once. Returns the
/// last run and the drops it named, in the order named.
pub fn knives_release_naming_each_drop(
    lab: &Lab,
    home: &tempfile::TempDir,
    args: &[&str],
) -> (std::process::Output, Vec<String>) {
    let mut drops: Vec<String> = Vec::new();
    loop {
        let mut all: Vec<&str> = args.to_vec();
        for drop in &drops {
            all.extend(["--allow-drop", drop.as_str()]);
        }
        let output = knives_release(lab, home, &all);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let new: Vec<String> = stdout
            .lines()
            .filter_map(|line| line.strip_prefix("  name each drop: "))
            .flat_map(|flags| flags.split("--allow-drop "))
            .map(str::trim)
            .filter(|drop| !drop.is_empty())
            .map(|drop| {
                drop.strip_prefix('\'')
                    .and_then(|quoted| quoted.strip_suffix('\''))
                    .map_or_else(|| drop.to_owned(), |quoted| quoted.replace("'\\''", "'"))
            })
            .filter(|drop| !drops.contains(drop))
            .collect();
        if output.status.code() != Some(3) || new.is_empty() {
            return (output, drops);
        }
        drops.extend(new);
    }
}

fn git<const N: usize>(directory: &Path, trunk: &str, args: [&str; N]) {
    let status = git_command(directory, trunk)
        .args(args)
        .status()
        .expect("run git");
    assert!(status.success(), "git command failed");
}

/// `git` in `directory` with the lab's identity and initial branch pinned.
fn git_command(directory: &Path, trunk: &str) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(directory)
        .env("GIT_AUTHOR_NAME", "Knives Lab")
        .env("GIT_AUTHOR_EMAIL", "knives-lab@example.test")
        .env("GIT_COMMITTER_NAME", "Knives Lab")
        .env("GIT_COMMITTER_EMAIL", "knives-lab@example.test")
        // Pin the initial branch name instead of inheriting `init.defaultBranch` from
        // whoever is running the tests. Without this the lab's branch varies by machine,
        // so its configured push can fail with "src refspec does not match any" — green
        // locally, red in CI, which is exactly the difference a test harness must avoid.
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "init.defaultBranch")
        .env("GIT_CONFIG_VALUE_0", trunk);
    command
}

fn configure_jj_repo_identity(directory: &Path) {
    // Pin identity in each jj fixture repository instead of only on the lab's
    // commands. Knives spawns jj itself, so a clean machine with no ambient
    // Git identity otherwise creates authorless commits that cannot be pushed
    // — green locally, red in CI, exactly the difference this harness must avoid.
    jj(
        directory,
        ["config", "set", "--repo", "user.name", "Knives Lab"],
    );
    jj(
        directory,
        [
            "config",
            "set",
            "--repo",
            "user.email",
            "knives-lab@example.test",
        ],
    );
}

pub fn jj<const N: usize>(directory: &Path, args: [&str; N]) {
    let status = Command::new("jj")
        .args(args)
        .current_dir(directory)
        .env("JJ_USER", "Knives Lab")
        .env("JJ_EMAIL", "knives-lab@example.test")
        .status()
        .expect("run jj");
    assert!(status.success(), "jj command failed");
}

/// Drives a jj-lib future for a local test repository without an executor.
pub fn ready<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
        std::thread::yield_now();
    }
}

/// A git-only repository with the given remotes, the shape an agent's `/tmp`
/// clone has. Identity and `init.defaultBranch` are pinned as every lab git is.
pub fn git_repository(root: &Path, remotes: &[(&str, &str)]) {
    std::fs::create_dir_all(root).expect("create repository");
    git(root, "main", ["init", "--quiet"]);
    for (name, url) in remotes {
        git(root, "main", ["remote", "add", name, url]);
    }
}

/// `git init --bare` at `root`: the shape of a remote several machines share.
pub fn git_bare_repository(root: &Path) {
    let parent = root.parent().expect("repository path has a parent");
    std::fs::create_dir_all(parent).expect("create repository parent");
    git(
        parent,
        "main",
        [
            "init",
            "--quiet",
            "--bare",
            root.to_str().expect("utf-8 path"),
        ],
    );
}

/// A bare remote at `ledger.git` under a fresh directory, which also holds
/// whatever machines share it.
pub fn bare_remote() -> (TempDir, PathBuf) {
    let root = tempfile::tempdir().expect("remote directory");
    let root = historical_capture::retained(root, "bare-remote");
    let remote = root.path().join("ledger.git");
    git_bare_repository(&remote);
    (root, remote)
}

/// Push to `remote`, as `machine`'s ref, one commit carrying `contents` at
/// `path` under the ledger root: what a machine running another knives, or
/// a broken one, could send.
pub fn push_as_peer(remote: &Path, machine: &str, path: &str, contents: &str) {
    let scratch = tempfile::tempdir().expect("peer checkout");
    let scratch = historical_capture::retained(scratch, "peer-checkout");
    let root = scratch.path().join("peer");
    git_repository(&root, &[]);
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().expect("an entry's directory")).expect("mkdir");
    std::fs::write(&file, contents).expect("write the peer's entry");
    git_output(&root, ["add", "--all"]);
    git_output(&root, ["commit", "--quiet", "-m", "peer"]);
    git_output(
        &root,
        [
            "push",
            "--quiet",
            remote.to_str().expect("utf-8"),
            &format!("HEAD:refs/knives/{machine}"),
        ],
    );
}

/// Make a git directory at `git_dir` that joins the ledger as the dotfiles
/// installer does on a machine: a non-bare repository whose work tree is the
/// ledger root `work_tree`, whose `origin` is `url`, reached at `reached`,
/// committing as `machine`. Nothing is created at `work_tree`.
#[allow(
    clippy::too_many_arguments,
    reason = "the git directory, the work tree, the URL, where it is reached and the machine are independent inputs"
)]
pub fn join_ledger(git_dir: &Path, work_tree: &Path, url: &str, reached: &Path, machine: &str) {
    git_bare_repository(git_dir);
    let work_tree = work_tree.to_str().expect("utf-8 path");
    let instead_of = format!("url.{}.insteadOf", reached.display());
    for args in [
        ["config", "core.bare", "false"].as_slice(),
        &["config", "core.worktree", work_tree],
        &["remote", "add", "origin", url],
        &["config", &instead_of, url],
        &["config", "knives.machine", machine],
    ] {
        let status = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(git_dir)
            .args(args)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} in {}", git_dir.display());
    }
}

/// Whether `path` names a ledger entry file.
pub fn is_entry(path: &str) -> bool {
    Path::new(path).extension() == Some(std::ffi::OsStr::new("md"))
}

/// git's trimmed stdout in `directory`, with the lab's identity pinned as
/// every lab git is; the command must succeed.
pub fn git_output<const N: usize>(directory: &Path, args: [&str; N]) -> String {
    let output = historical_capture::tool_output(git_command(directory, "main").args(args))
        .expect("run git");
    assert!(
        output.status.success(),
        "git command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("utf-8 git output")
        .trim()
        .to_owned()
}

/// A colocated jj checkout with the given remotes: what the scan looks for.
pub fn jj_checkout(root: &Path, remotes: &[(&str, &str)]) {
    std::fs::create_dir_all(root).expect("create checkout");
    jj(root, ["git", "init", "--colocate"]);
    for (name, url) in remotes {
        jj(root, ["git", "remote", "add", name, url]);
    }
}

/// Stage and commit everything under `root`, `.jj` stores included: git refuses
/// only `.git` path components.
pub fn git_commit_all(root: &Path, message: &str) {
    git(root, "main", ["add", "-A"]);
    git(root, "main", ["commit", "--quiet", "-m", message]);
}

/// `git clone source destination`, quietly.
pub fn git_clone(source: &Path, destination: &Path) {
    let parent = destination
        .parent()
        .expect("clone destination has a parent");
    std::fs::create_dir_all(parent).expect("clone parent");
    git(
        parent,
        "main",
        [
            "clone",
            "--quiet",
            source.to_str().expect("utf-8"),
            destination.to_str().expect("utf-8"),
        ],
    );
}

/// `git remote set-url name url` in `root`.
pub fn git_set_remote_url(root: &Path, name: &str, url: &str) {
    git(root, "main", ["remote", "set-url", name, url]);
}

/// Adds a fixture workspace on the source working copy's parents.
pub fn jj_workspace_add(checkout: &Path, name: &str, path: &Path) {
    jj(
        checkout,
        [
            "workspace",
            "add",
            "--name",
            name,
            "-r",
            "@-",
            path.to_str().expect("utf-8"),
        ],
    );
}

/// `command` with one rule handed to git as `GIT_CONFIG_COUNT` and its
/// numbered pair, as a session hands git configuration of its own.
pub fn with_git_rule<'c>(command: &'c mut Command, key: &str, value: &str) -> &'c mut Command {
    command
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", key)
        .env("GIT_CONFIG_VALUE_0", value)
}

/// The knives binary, run from `cwd` against the registry in `config_home` and
/// scanning `scan_home` for checkouts. Like everything a test starts, it sees
/// no harness session: the test process has none ([`isolation`]). Returned
/// unrun so a caller can add an environment variable (`KNIVES_OWNER`, say)
/// before `.output()`.
pub fn knives_command(cwd: &Path, config_home: &Path, scan_home: &Path, args: &[&str]) -> Command {
    knives_command_with_binary(cwd, (config_home, scan_home), args, &knives_binary())
}

/// The same isolated command with paired configuration/scan roots and an
/// explicit per-call executable.
pub fn knives_command_with_binary(
    cwd: &Path,
    (config_home, scan_home): (&Path, &Path),
    args: &[&str],
    binary: &Path,
) -> Command {
    let mut command = Command::new(binary);
    command
        .args(args)
        .current_dir(cwd)
        .env("KNIVES_CONFIG_HOME", config_home)
        .env("HOME", scan_home)
        // The ledger's lock wait is the binary's own unless a test sets it.
        .env_remove("KNIVES_LEDGER_LOCK_WAIT");
    command
}

/// A released-binary rehearsal can use the same real CLI fixtures.
pub fn knives_binary() -> PathBuf {
    std::env::var_os("KNIVES_TEST_BINARY").map_or_else(
        || PathBuf::from(env!("CARGO_BIN_EXE_knives")),
        PathBuf::from,
    )
}

/// [`knives_command`] from the lab's work checkout, run to completion.
pub fn knives(lab: &Lab, home: &tempfile::TempDir, args: &[&str]) -> std::process::Output {
    historical_capture::output(&mut knives_command(
        &lab.work,
        home.path(),
        lab.temp_path(),
        args,
    ))
    .expect("run knives")
}

/// Whether the process `pid` has the file at `path` open, as Linux's `/proc`
/// shows it.
pub fn has_open(pid: u32, path: &Path) -> bool {
    let Ok(path) = std::fs::canonicalize(path) else {
        return false;
    };
    std::fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| std::fs::read_link(entry.path()).is_ok_and(|to| to == path))
    })
}

/// Wait until `child` waits for the lock whose file is `lock`, or has
/// exited; whether it waits. It waits while it holds the file open and
/// another holds the lock: a knives command keeps a lock's file open for
/// the whole wait, so a test sees the wait itself, with no clock. A knives
/// command gives up a claim lock it has waited a minute for, and the
/// ledger's locks after fifteen minutes, and exits; the poll's own bound,
/// four minutes, ends a child that hangs elsewhere as a failure, never a
/// verdict.
pub fn waits_for_a_lock(child: &mut std::process::Child, lock: &Path) -> bool {
    for _ in 0..12_000 {
        if has_open(child.id(), lock) && !lock_is_free(lock) {
            return true;
        }
        if child.try_wait().expect("poll the command").is_some() {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = child.kill();
    panic!("the command neither waited for a lock nor exited in four minutes");
}

/// The lines a child writes to stderr, as it writes them, for a test that
/// must see a line while the command still runs, and the whole of its
/// stderr once it closes.
pub struct StderrLines {
    lines: std::sync::mpsc::Receiver<String>,
    all: std::thread::JoinHandle<String>,
}

impl StderrLines {
    /// Read `child`'s piped stderr from now on.
    pub fn of(child: &mut std::process::Child) -> Self {
        use std::io::BufRead as _;
        let stderr = child.stderr.take().expect("the command's stderr is piped");
        let (send, lines) = std::sync::mpsc::channel();
        let all = std::thread::spawn(move || {
            let mut all = String::new();
            for line in std::io::BufReader::new(stderr)
                .lines()
                .map_while(Result::ok)
            {
                all.push_str(&line);
                all.push('\n');
                let _ = send.send(line);
            }
            all
        });
        Self { lines, all }
    }

    /// The next line that starts with `prefix`, waiting up to four minutes;
    /// `None` when stderr closed, or the time ran out, before one came.
    pub fn wait_for(&self, prefix: &str) -> Option<String> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(240);
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) if line.starts_with(prefix) => return Some(line),
                Ok(_) => {}
                Err(_) => return None,
            }
        }
    }

    /// All the child wrote to stderr, once it closed it.
    pub fn all(self) -> String {
        self.all.join().expect("read the command's stderr")
    }
}

/// Whether nobody holds the lock whose file is `path`: nobody ever made it,
/// or a try of it from here takes it, and lets it go at once. A test whose
/// path is wrong reads it as free, so each test that asks this has a control
/// that holds the lock at that path.
pub fn lock_is_free(path: &Path) -> bool {
    if !path.exists() {
        return true;
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .expect("open the lock file")
        .try_lock()
        .is_ok()
}

/// A command held at one call until a gate opens: the call writes the gate's
/// name with `.waiting` after it, and waits for the gate to exist. A program
/// first on a `PATH` of its own holds each call whose arguments match a
/// shell pattern ([`Self::new`]); a bare remote's pre-receive hook holds each
/// push of a `refs/knives/*` ref ([`Self::push`]).
pub struct Holding {
    root: TempDir,
    held: Held,
}

/// What a [`Holding`] holds.
enum Held {
    /// Each call of a program first on this `PATH` whose arguments, spelled
    /// ` $* `, match the pattern, in a process whose `LAB_HOLD_GATE` names
    /// the gate: it waits up to four minutes, past the minute a waiter gives
    /// a lock, then runs the real program. A process without `LAB_HOLD_GATE`
    /// runs the real program at once: a network call that stalls, for one
    /// command.
    Program(std::ffi::OsString),
    /// Each push of a `refs/knives/*` ref, at this pre-receive hook of the
    /// remote: it waits up to four minutes for the gate, then lets the
    /// remote take the push, or refuses it where the gate never opened. The
    /// hook goes with the holding.
    Push(PathBuf),
}

impl Holding {
    /// Hold each call of `real` whose ` $* ` matches `pattern`.
    pub fn new(real: &Path, pattern: &str) -> Self {
        Self::program(
            real,
            &format!(
                "#!/bin/sh\n\
                 case \" $* \" in\n\
                 {pattern})\n\
                 \x20 if [ -n \"$LAB_HOLD_GATE\" ]; then\n\
                 \x20   : > \"$LAB_HOLD_GATE.waiting\"\n\
                 \x20   i=0\n\
                 \x20   while [ ! -e \"$LAB_HOLD_GATE\" ] && [ $i -lt 4800 ]; do sleep 0.05; i=$((i+1)); done\n\
                 \x20 fi;;\n\
                 esac\n\
                 exec '{}' \"$@\"\n",
                real.display()
            ),
        )
    }

    /// Hold each `jj` query of `revset` once jj has answered it: the call
    /// runs the real jj, then waits at the gate before it gives jj's output
    /// and exit back. What the command read with it is fixed before the gate
    /// opens, so a test can change the repository between that read and the
    /// command's next one. A query reaches jj as the alias its
    /// `--config-file` defines ([`knives::jj::commits_matching`]); a call
    /// whose file defines another revset, or none, runs at once.
    pub fn after_query(revset: &str) -> Self {
        let real = on_path("jj");
        let holding = Self::program(
            &real,
            &format!(
                "#!/bin/sh\n\
                 query=\n\
                 previous=\n\
                 for argument in \"$@\"; do\n\
                 \x20 [ \"$previous\" = --config-file ] && query=$argument\n\
                 \x20 previous=$argument\n\
                 done\n\
                 if [ -n \"$LAB_HOLD_GATE\" ] && [ -n \"$query\" ] \
                 && grep -qxF -f \"$LAB_HOLD_GATE.query\" \"$query\"; then\n\
                 \x20 answer=\"$LAB_HOLD_GATE.answer.$$\"\n\
                 \x20 '{real}' \"$@\" > \"$answer.out\" 2> \"$answer.err\"\n\
                 \x20 status=$?\n\
                 \x20 : > \"$LAB_HOLD_GATE.waiting\"\n\
                 \x20 i=0\n\
                 \x20 while [ ! -e \"$LAB_HOLD_GATE\" ] && [ $i -lt 4800 ]; do sleep 0.05; i=$((i+1)); done\n\
                 \x20 cat \"$answer.out\"\n\
                 \x20 cat \"$answer.err\" >&2\n\
                 \x20 rm -f \"$answer.out\" \"$answer.err\"\n\
                 \x20 exit $status\n\
                 fi\n\
                 exec '{real}' \"$@\"\n",
                real = real.display()
            ),
        );
        // The line of the query file that defines the alias as `revset`, as
        // knives spells both: each a TOML string.
        let spelled = |text: &str| toml::Value::String(text.to_owned()).to_string();
        std::fs::write(
            holding.root.path().join("gate.query"),
            format!(
                "{} = {}\n",
                spelled("knives_internal_query()"),
                spelled(revset)
            ),
        )
        .expect("write the held query");
        holding
    }

    /// A holding whose program, first on a `PATH` of its own under `real`'s
    /// name, is `script`.
    fn program(real: &Path, script: &str) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().expect("holding directory");
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).expect("holding bin directory");
        let name = real.file_name().expect("a program has a file name");
        let script_path = bin.join(name);
        std::fs::write(&script_path, script).expect("write the holding program");
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))
            .expect("make the holding program executable");
        let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
            &std::env::var_os("PATH").expect("PATH"),
        )))
        .expect("join PATH");
        Self {
            root,
            held: Held::Program(path),
        }
    }

    /// Hold each `git` call whose ` $* ` matches `pattern`.
    pub fn git(pattern: &str) -> Self {
        Self::new(&on_path("git"), pattern)
    }

    /// Hold each push of a `refs/knives/*` ref to the bare remote at
    /// `remote`, in its pre-receive hook, then let the remote take it once
    /// the gate opens.
    pub fn push(remote: &Path) -> Self {
        let root = tempfile::tempdir().expect("holding directory");
        let gate = root.path().join("gate");
        let hook = take_knives_refs_after(
            remote,
            &format!(
                "  : > '{gate}.waiting'\n  n=0\n  while [ ! -e '{gate}' ]; do\n    \
                 sleep 0.02\n    n=$((n + 1))\n    [ \"$n\" -lt 12000 ] || exit 1\n  done",
                gate = gate.display(),
            ),
        );
        Self {
            root,
            held: Held::Push(hook),
        }
    }

    /// The `PATH` with the holding program first, which a command that must
    /// reach the real program without being held runs with too.
    ///
    /// # Panics
    ///
    /// For a held push, which puts nothing on `PATH`.
    pub fn path(&self) -> &std::ffi::OsStr {
        let Held::Program(path) = &self.held else {
            panic!("a held push puts nothing on PATH");
        };
        path
    }

    fn gate(&self) -> PathBuf {
        self.root.path().join("gate")
    }

    fn waiting(&self) -> PathBuf {
        self.root.path().join("gate.waiting")
    }

    /// Spawn `command`, with the holding program first on its `PATH` where a
    /// program holds the call: the child, once one call waits at the gate,
    /// or the child's output where it exited first.
    pub fn hold(&self, command: &mut Command) -> Result<std::process::Child, std::process::Output> {
        if let Held::Program(path) = &self.held {
            command.env("PATH", path).env("LAB_HOLD_GATE", self.gate());
        }
        let capture = historical_capture::begin(command).expect("capture held command inputs");
        let mut child = command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn the held command");
        historical_capture::holding(child.id(), capture);
        for _ in 0..12_000 {
            if self.waiting().exists() {
                return Ok(child);
            }
            if child.try_wait().expect("poll the held command").is_some() {
                let pid = child.id();
                let output = child.wait_with_output().expect("collect the held command");
                historical_capture::held_output(pid, &output);
                return Err(output);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = child.kill();
        panic!("the held command neither reached its gate nor exited in four minutes");
    }

    /// Open the gate: the held call, and every later one, goes on.
    pub fn open(&self) {
        std::fs::write(self.gate(), "").expect("open the gate");
    }

    /// Open the gate, and collect `child`.
    pub fn release(&self, child: std::process::Child) -> Output {
        let pid = child.id();
        self.open();
        let output = child.wait_with_output().expect("collect the held command");
        historical_capture::held_output(pid, &output);
        output
    }
}

impl Drop for Holding {
    /// Let a held push go on, and take its hook off the remote.
    fn drop(&mut self) {
        if let Held::Push(hook) = &self.held {
            self.open();
            std::fs::remove_file(hook).expect("remove the holding hook");
        }
    }
}

/// Where `program` is on this process's `PATH`.
pub fn on_path(program: &str) -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").expect("PATH"))
        .map(|directory| directory.join(program))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| panic!("{program} on PATH"))
}

/// A `gh`, in a directory of its own, that answers what a release plan asks
/// the forge of a registered consumer, `acme/consumer`: its default branch's
/// head, and no pin file there ([`register_consumer`]).
pub struct ConsumerForge {
    root: TempDir,
}

impl ConsumerForge {
    pub fn answering() -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().expect("forge directory");
        let gh = root.path().join("gh");
        std::fs::write(
            &gh,
            "#!/bin/sh\n\
             case \" $* \" in\n\
             *\" graphql \"*)\n\
             \x20 echo '{\"data\":{\"repository\":{\"defaultBranchRef\":{\"name\":\"main\",\
             \"target\":{\"oid\":\"1111111111111111111111111111111111111111\"}}}}}';;\n\
             *\" repos/acme/consumer/contents/\"*)\n\
             \x20 echo 'gh: Not Found (HTTP 404)' >&2\n\
             \x20 exit 1;;\n\
             *)\n\
             \x20 echo \"unexpected gh $*\" >&2\n\
             \x20 exit 1;;\n\
             esac\n",
        )
        .expect("write the forge's gh");
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755))
            .expect("make the forge's gh executable");
        Self { root }
    }

    /// The forge's `gh`.
    pub fn gh(&self) -> PathBuf {
        self.root.path().join("gh")
    }

    /// A cache directory of the forge's own, for `XDG_CACHE_HOME`.
    pub fn cache(&self) -> PathBuf {
        self.root.path().join("cache")
    }
}

/// Register `acme/consumer` as a consumer of the lab fork in `home`'s
/// registry, whose one table is the fork's ([`ConsumerForge`]).
pub fn register_consumer(home: &Path) {
    let registry = home.join("repos.toml");
    let mut text = std::fs::read_to_string(&registry).expect("read the registry");
    text.push_str("consumers = [\"acme/consumer\"]\n");
    std::fs::write(&registry, text).expect("write the registry");
}

/// What Claude Code's `SessionStart` hook prints for session `session_id`
/// started in `cwd`, against the registry in `home`.
///
/// Not built on [`knives_command`], which also sets the working directory and
/// removes `KNIVES_OWNER`, a variable the hook reads.
pub fn session_start(home: &Path, cwd: &Path, session_id: &str) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_knives"))
        .args(["hook", "claude-code"])
        .env("KNIVES_CONFIG_HOME", home)
        .env("HOME", home)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn hook");
    let event = serde_json::json!({
        "session_id": session_id,
        "hook_event_name": "SessionStart",
        "source": "startup",
        "cwd": cwd,
    });
    std::io::Write::write_all(
        &mut child.stdin.take().expect("hook stdin"),
        event.to_string().as_bytes(),
    )
    .expect("write hook input");
    child.wait_with_output().expect("wait for hook")
}

/// One note an older knives filed in `home`'s ledger directory `fork`,
/// written at `ts`; the path of its file. The entry is built from its
/// serialized form, so this compiles against every knives whatever fields
/// a later one adds.
pub fn note(home: &Path, fork: &str, ts: &str, text: &str) -> PathBuf {
    let entry: knives::ledger::Entry = serde_json::from_value(serde_json::json!({
        "ts": ts,
        "owner": "ses_older",
        "kind": knives::ledger::Kind::Note,
        "text": text,
    }))
    .expect("build a note");
    knives::ledger::Ledger::at(home.join("ledger").join(fork))
        .append(&entry)
        .expect("append a note")
}

/// State `kind` about `branch` on `repo`'s ledger in the config home `home`,
/// through the same scribe `track`, `depends` and `finish --superseded-by`
/// write with. A store opened afterwards at `home/state.json` answers for it.
#[allow(
    clippy::too_many_arguments,
    reason = "a fixture: where the ledger is, whose it is, and the one statement it writes are independent"
)]
pub fn state_on_ledger(
    home: &Path,
    repo: &str,
    branch: &str,
    kind: knives::statement::StatementKind,
    value: Option<&str>,
) {
    knives::ledger::Scribe::new(
        knives::ledger::Ledger::at(home.join("ledger").join(repo)),
        knives::ids::UpstreamName::new(repo),
        home.to_owned(),
        "a-test".to_owned(),
    )
    .record(&knives::ledger::Draft {
        statement: Some(knives::ledger::Stated {
            statement: knives::statement::Statement {
                kind,
                value: value.map(str::to_owned),
            },
            replaces: None,
        }),
        ..knives::ledger::Draft::event(Some(branch), "stated".to_owned(), None)
    })
    .expect("state on the ledger");
}

fn jj_output<const N: usize>(directory: &Path, args: [&str; N]) -> String {
    let output = historical_capture::tool_output(
        Command::new("jj")
            .args(args)
            .current_dir(directory)
            .env("JJ_USER", "Knives Lab")
            .env("JJ_EMAIL", "knives-lab@example.test"),
    )
    .expect("run jj");
    assert!(
        output.status.success(),
        "jj command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("utf-8 jj output")
        .trim()
        .to_owned()
}

impl Lab {
    /// Run a jj command in the first clone, for tests that need to set up a
    /// specific working-copy state.
    pub(crate) fn jj_work<const N: usize>(&self, args: [&str; N]) {
        jj(&self.work, args);
    }

    /// [`Self::jj_work`], returning trimmed stdout.
    pub(crate) fn jj_work_output<const N: usize>(&self, args: [&str; N]) -> String {
        jj_output(&self.work, args)
    }

    /// Run a jj command in an explicitly selected workspace.
    pub(crate) fn jj_at<const N: usize>(&self, directory: &Path, args: [&str; N]) {
        jj(directory, args);
    }

    pub(crate) fn fetch_work(&self) {
        jj(&self.work, ["git", "fetch", "--all-remotes"]);
    }
}

/// Repeated status runs carry their measured forge duration in the headline.
/// Compare the reported facts while retaining the distinct `forge` state token.
pub fn without_forge_elapsed(text: &str) -> String {
    text.lines()
        .map(|line| {
            if line.contains("  forge ") {
                let (headline, _) = line
                    .rsplit_once(" (")
                    .expect("a status headline ends with elapsed milliseconds");
                format!("{headline} (elapsed)")
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The newest operation's description.
pub fn newest_operation_description(repo: &Path) -> String {
    let output = Command::new("jj")
        .args([
            "--ignore-working-copy",
            "op",
            "log",
            "--no-graph",
            "--limit",
            "1",
            "-T",
            "description",
        ])
        .current_dir(repo)
        .env("JJ_USER", "Knives Lab")
        .env("JJ_EMAIL", "knives-lab@example.test")
        .output()
        .expect("read newest operation");
    assert!(output.status.success(), "read newest operation");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Add a commit to `branch`, leave its bookmark on the new tip, and step off it.
pub fn extend_branch(lab: &Lab, branch: &str, file: &str, content: &str) {
    lab.jj_work(["new", branch, "-m", "follow-up"]);
    std::fs::write(lab.work.join(file), content).expect("extend a branch");
    lab.jj_work(["bookmark", "set", branch, "-r", "@"]);
    lab.jj_work(["new"]);
}

pub fn file_at_revision(lab: &Lab, revision: &str, file: &str) -> String {
    file_at_revision_in(&lab.work, revision, file)
}

/// The same byte reading in an independent checkout of the fixture.
pub fn file_at_revision_in(repository: &Path, revision: &str, file: &str) -> String {
    let output = Command::new("jj")
        .args([
            "--repository",
            repository.to_str().expect("utf-8 repository path"),
            "--ignore-working-copy",
            "file",
            "show",
            "-r",
            revision,
            &format!("root:{file}"),
        ])
        .output()
        .expect("show revision file");
    assert!(
        output.status.success(),
        "file show failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf-8 file content")
}

/// [`release_test_home`], with `release/2026-08-04` already cut from whatever
/// branches `lab` carries: the starting point of every release-edit test.
pub fn home_after_first_cut(lab: &Lab) -> (tempfile::TempDir, PathBuf) {
    let (home, consumer) = release_test_home(lab);
    let cut = knives_release(lab, &home, &["cut", "release/2026-08-04"]);
    assert!(cut.status.success(), "{cut:?}");
    (home, consumer)
}

/// Both streams of `output`, for an assertion's message.
pub fn text(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Whether a cut's `output` names the recorded member at `tip` as inconclusive.
pub fn reports_inconclusive(output: &Output, tip: &knives::ids::CommitId) -> bool {
    text(output)
        .lines()
        .any(|line| line.contains(tip.short()) && line.contains("carry check inconclusive"))
}

/// The standard output of `output` alone.
pub fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// `knives release members <release> --verify`, whatever its exit.
pub fn verify(lab: &Lab, home: &TempDir, release: &str) -> Output {
    knives_release(lab, home, &["members", release, "--verify"])
}

/// The label `members --verify` gives the member that `branch` holds.
pub fn label(lab: &Lab, branch: &str) -> String {
    format!("{branch}@{}", commit_at(lab, branch).short())
}

/// The `members --verify` row of a member it reads as carried.
pub fn carried_row(label: &str) -> String {
    format!("  {label}: carried (replay empty)")
}

/// The `members --verify` and cut-audit row of a member read as missing.
pub fn missing_row(label: &str) -> String {
    format!("  !! {label}: the cut tree is missing or diverges from the member's content")
}

/// `knives release members --carries <revision>`, whatever its exit.
pub fn carries(lab: &Lab, home: &TempDir, revision: &str) -> Output {
    knives_release(lab, home, &["members", "--carries", revision])
}

/// `knives release members --census --no-github`'s standard output.
pub fn census(lab: &Lab, home: &TempDir) -> String {
    stdout(&knives_release(
        lab,
        home,
        &["members", "--census", "--no-github"],
    ))
}

/// The census block of `branch`: its row and its checks.
pub fn census_block<'a>(stdout: &'a str, branch: &str) -> &'a str {
    let wanted = format!("  {branch} @");
    stdout
        .split("\n\n")
        .find(|block| block.starts_with(&wanted))
        .unwrap_or_else(|| panic!("no census block for {branch}: {stdout}"))
}

/// [`jj`] for an argument list of any length. The command must succeed.
pub fn jj_in(directory: &Path, args: &[&str]) {
    let status = Command::new("jj")
        .args(args)
        .current_dir(directory)
        .env("JJ_USER", "Knives Lab")
        .env("JJ_EMAIL", "knives-lab@example.test")
        .status()
        .expect("run jj");
    assert!(status.success(), "jj {args:?} failed");
}

/// A lab whose trunk, upstream and on the fork, holds `files`: the base every
/// member forks from.
pub fn trunk_with(files: &[(&str, &str)]) -> Lab {
    let lab = Lab::new();
    for (file, content) in files {
        lab.upstream_trunk_file(file, content);
    }
    lab.mirror_upstream_trunk_to_origin();
    lab
}

/// A release verb run in the work checkout that must exit 0; its stdout.
pub fn release_ok(lab: &Lab, home: &TempDir, args: &[&str]) -> String {
    let output = knives_release(lab, home, args);
    assert_eq!(output.status.code(), Some(0), "{args:?}: {}", text(&output));
    stdout(&output)
}

/// A release verb run in the work checkout that must go through, though the
/// plan around it may exit with findings of its own; its stdout.
pub fn release_ran(lab: &Lab, home: &TempDir, args: &[&str]) -> String {
    release_ran_in(lab, home, &lab.work, args)
}

/// [`release_ran`] from `cwd`, a workspace of the work checkout, say.
pub fn release_ran_in(lab: &Lab, home: &TempDir, cwd: &Path, args: &[&str]) -> String {
    let output = historical_capture::output(
        release_command(lab, home, ReleaseOutput::Text, args).current_dir(cwd),
    )
    .expect("run knives release");
    assert!(
        matches!(output.status.code(), Some(0 | 1)),
        "{args:?}: {}",
        text(&output)
    );
    stdout(&output)
}

/// Whether `commit` is still a visible commit of the work checkout.
pub fn is_visible(lab: &Lab, commit: &knives::ids::CommitId) -> bool {
    knives::jj::commits_matching(&lab.work, "all()")
        .expect("list visible commits")
        .contains(commit)
}

/// The forge repository the lab fork's upstream is reached by where two
/// machines share a ledger, so the ledger keeps the fork under its
/// `<owner>/<name>`: a filesystem upstream names no repository that another
/// machine could share a ledger for.
pub const UPSTREAM: &str = "https://forge.invalid/acme/demo";
/// The repository each machine's registry entry says its ledger belongs to.
pub const LEDGER: &str = "acme/ledger";
/// [`LEDGER`] as each ledger root's `origin` spells it; git reaches it at a
/// bare remote through `insteadOf`.
pub const LEDGER_URL: &str = "https://forge.invalid/acme/ledger";

/// A config home whose registry calls the lab fork `demo`, with [`UPSTREAM`]
/// as its upstream and its ledger shared with [`LEDGER`], and the lab's work
/// checkout pointing there too.
pub fn shared_home(lab: &Lab) -> TempDir {
    let (home, _consumer) = release_test_home(lab);
    lab.upstream_at_forge_url(UPSTREAM);
    let registry = home.path().join("repos.toml");
    let registered = std::fs::read_to_string(&registry).expect("read the registry");
    std::fs::write(
        &registry,
        format!(
            "{}ledger = \"{LEDGER}\"\n",
            registered.replace(&lab.upstream.display().to_string(), UPSTREAM)
        ),
    )
    .expect("write the registry");
    home
}

/// Make `home`'s ledger root a repository whose `origin` is [`LEDGER_URL`],
/// reached at `remote`, committing as `machine`.
pub fn share(home: &Path, machine: &str, remote: &Path) {
    let root = home.join("ledger");
    git_repository(&root, &[("origin", LEDGER_URL)]);
    let reached = format!("url.{}.insteadOf", remote.display());
    git_output(&root, ["config", reached.as_str(), LEDGER_URL]);
    git_output(&root, ["config", "knives.machine", machine]);
}

/// A second machine's config home: the same registry, nothing else yet.
pub fn second_machine(first: &Path) -> TempDir {
    let home = tempfile::tempdir().expect("second config home");
    let home = historical_capture::retained(home, "second-config-home");
    std::fs::copy(first.join("repos.toml"), home.path().join("repos.toml"))
        .expect("copy the registry");
    home
}

/// A config home whose registry releases the lab fork `demo` on the fixed
/// branch `branch`, with an empty local consumer.
pub fn fixed_home(lab: &Lab, branch: &str) -> TempDir {
    let home = tempfile::tempdir().expect("create config home");
    let home = historical_capture::retained(home, "config-home");
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.demo]\nupstream = \"{}\"\norigin = \"https://forge.invalid/acme/work.git\"\n\
             release_branch = \"{branch}\"\n",
            lab.upstream.display(),
        ),
    )
    .expect("write fixed-scheme registry");
    let consumer = home.path().join("consumer");
    std::fs::create_dir_all(&consumer).expect("create local consumer");
    std::fs::write(
        home.path().join("local-consumer"),
        consumer.display().to_string(),
    )
    .expect("write local consumer fixture path");
    home
}

/// The fork recipe's fast-forward, as `tests/release_unrecorded.rs` makes
/// it: the release `name` rebased onto its parents and the publish remote's
/// commit of it, its tree put back.
pub fn fast_forward(lab: &Lab, name: &str) {
    let before = commit_at(lab, name);
    let destination = format!("parents({name}) | {name}@origin");
    lab.jj_work(["rebase", "-r", name, "-d", destination.as_str()]);
    lab.jj_work(["restore", "--from", before.as_str(), "--into", name]);
}

/// Upstream squash-merges `branch`'s pull request `number`. Returns the
/// squash commit.
pub fn squash_land(lab: &Lab, branch: &str, number: u64) -> knives::ids::CommitId {
    lab.publish_pull(branch, number);
    lab.squash_merge_pull(number, None);
    commit_at(lab, "main@upstream")
}

/// The files `revision` leaves conflicted in the work checkout.
pub fn conflicts_of(lab: &Lab, revision: &str) -> Vec<String> {
    knives::jj::conflicted_files(&lab.work, revision).expect("list the conflicted files")
}

/// Edit `release` by hand, as a person does: `jj edit`, the files written,
/// the working copy moved off it.
pub fn edit_by_hand(lab: &Lab, release: &str, files: &[(&str, &str)]) {
    lab.jj_work(["edit", release]);
    for (file, content) in files {
        std::fs::write(lab.work.join(file), content).expect("write by hand");
    }
    lab.jj_work(["new", "main@origin"]);
}

/// `knives release adopt <release> --why <why>`, which must record the
/// release as its newest write.
pub fn adopt(lab: &Lab, home: &TempDir, release: &str, why: &str) {
    let adopted = release_ran(lab, home, &["adopt", release, "--why", why]);
    assert!(
        adopted.contains(&format!("as the newest write of {release}")),
        "{adopted}"
    );
}

/// The release of the drop-after-adopt probe ([`included_release`]).
const PROBE_RELEASE: &str = "release/2026-08-04";
/// The probe's member that sets lines 5 and 6 of `f`, as `d809` did.
const PROBE_D: &str = "feat/d";
/// The probe's member, made after the first cut, that sets line 5 of `f` as
/// [`PROBE_D`] does.
const PROBE_A: &str = "feat/a";

/// The probe's `f`: thirty lines `let lN = N`, with each line of `changed`
/// set to its value.
pub fn f_with(changed: &[(usize, &str)]) -> String {
    use std::fmt::Write as _;
    let mut f = String::new();
    for line in 1..=30 {
        match changed.iter().find(|(at, _)| *at == line) {
            Some((_, value)) => writeln!(f, "let l{line} = {value}"),
            None => writeln!(f, "let l{line} = {line}"),
        }
        .expect("write to a String");
    }
    f
}

/// The probe's D's `f`: A's change to line 5, and its own line 6 next to it.
pub fn d_f() -> String {
    f_with(&[(5, "compare_fix ()"), (6, "d809_only ()")])
}

/// The probe's A's `f`: line 5 only.
pub fn a_f() -> String {
    f_with(&[(5, "compare_fix ()")])
}

/// The probe's shape up to its include: a trunk holding `f` ([`f_with`]);
/// `feat/m` adds `m.txt`; [`PROBE_D`] writes `d` as its `f`; a first cut
/// [`PROBE_RELEASE`] of the two; [`PROBE_A`], made after the cut, writes
/// [`a_f`]; `include feat/a`, which must exit 0. Returns the lab, its home
/// and the include's stdout.
pub fn included_release(d: &str) -> (Lab, TempDir, String) {
    let lab = trunk_with(&[("f", &f_with(&[]))]);
    lab.branch("feat/m", "m.txt", "m\n");
    lab.branch(PROBE_D, "f", d);
    let (home, _consumer) = release_test_home(&lab);
    let cut = release_ran(&lab, &home, &["cut", PROBE_RELEASE]);
    assert_eq!(release_parents(&lab, PROBE_RELEASE).len(), 2, "{cut}");
    lab.branch(PROBE_A, "f", &a_f());
    let include = release_ok(&lab, &home, &["include", PROBE_A]);
    (lab, home, include)
}

/// How `f` is resolved by hand after the probe's `include feat/a`
/// conflicts there ([`adopted_release`]).
#[derive(Clone, Copy)]
pub enum Resolution {
    /// `f` as [`PROBE_D`] has it, which holds A's line too.
    DVersion,
    /// A text that keeps neither side.
    Neither,
}

/// [`included_release`] with [`d_f`]: the include conflicts in `f`, which is
/// resolved by hand as `resolution` says and adopted. Returns the lab and
/// its home.
pub fn adopted_release(resolution: Resolution) -> (Lab, TempDir) {
    let (lab, home, include) = included_release(&d_f());
    assert_eq!(conflicts_of(&lab, PROBE_RELEASE), ["f"], "{include}");
    match resolution {
        Resolution::DVersion => {
            lab.jj_work(["restore", "--from", PROBE_D, "--into", PROBE_RELEASE, "f"]);
        }
        Resolution::Neither => edit_by_hand(&lab, PROBE_RELEASE, &[("f", "merged\n")]),
    }
    adopt(&lab, &home, PROBE_RELEASE, "resolve f");
    assert!(
        conflicts_of(&lab, PROBE_RELEASE).is_empty(),
        "the adopt left a conflict"
    );
    (lab, home)
}

/// Rewrite `feat/alpha` in place, as a person does (`jj edit`, a file,
/// `jj new`): jj writes `release/2026-08-04` again on alpha's new commit
/// and keeps its message, whose parent block then names alpha's old commit.
/// Returns alpha's commit before the rewrite.
pub fn rewrite_alpha_in_place(lab: &Lab) -> knives::ids::CommitId {
    let release = "release/2026-08-04";
    let (alpha, before) = (commit_at(lab, "feat/alpha"), commit_at(lab, release));
    lab.jj_work(["edit", "feat/alpha"]);
    std::fs::write(lab.work.join("alpha.txt"), "alpha, rewritten\n").expect("rewrite alpha");
    lab.jj_work(["new"]);
    assert_ne!(commit_at(lab, "feat/alpha"), alpha, "jj rewrote alpha");
    assert_ne!(commit_at(lab, release), before, "jj rewrote the release");
    alpha
}

/// What every line that names a false parent line says of it, after the
/// line itself.
pub const NAMES_NO_PARENT: &str =
    "which names none of its parents as `parent <full commit id> from <source>`";

/// Each stderr line of `output` that names a false parent line of a
/// release message's parent block.
pub fn false_lines_named(output: &Output) -> Vec<String> {
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter(|line| line.contains(NAMES_NO_PARENT))
        .map(ToOwned::to_owned)
        .collect()
}

/// What knives says of `line`, a false line of `commit`'s parent block, as
/// `members --verify`, `adopt` and a cut that records a commit all say it.
pub fn false_line_text(commit: &knives::ids::CommitId, line: &str) -> String {
    format!(
        "the message of {} holds `{line}`, {NAMES_NO_PARENT}",
        commit.short()
    )
}

/// The stderr line that names `line`, a false line of `commit`'s parent
/// block, then `tail`: why its parent lines are not written again, or what
/// the cut does instead.
fn false_line_named(commit: &knives::ids::CommitId, line: &str, tail: &str) -> String {
    format!("demo: {}; {tail}", false_line_text(commit, line))
}

/// The stderr line adopt writes for `line`, a false line of `commit`'s
/// parent block, where `why` keeps the commit as it is.
pub fn kept_false_line(commit: &knives::ids::CommitId, line: &str, why: &str) -> String {
    false_line_named(
        commit,
        line,
        &format!("{why}, so its parent lines are not written again"),
    )
}

/// The stderr line a cut that records `commit` without a commit of its own
/// writes for `line`, a false line of its parent block.
pub fn cut_false_line(commit: &knives::ids::CommitId, line: &str) -> String {
    false_line_named(
        commit,
        line,
        "the cut records the commit as it is and writes none",
    )
}

/// The line adopt's report opens with where it wrote `held`'s parent lines
/// again as `written`.
pub fn written_again_header(
    held: &knives::ids::CommitId,
    written: &knives::ids::CommitId,
) -> String {
    format!(
        "  parent lines of {} written again from its parents as {} (same change, parents and \
         tree):\n",
        held.short(),
        written.short()
    )
}

/// What adopt reports where it wrote `held`'s parent lines again as
/// `written` ([`written_again_header`]), with each line `dropped`, `added`
/// and `kept`.
pub fn written_again_rows(
    (held, written): (&knives::ids::CommitId, &knives::ids::CommitId),
    (dropped, added, kept): (&[&str], &[&str], &[&str]),
) -> String {
    use std::fmt::Write as _;
    let mut rows = written_again_header(held, written);
    for (verb, lines) in [("dropped", dropped), ("added", added), ("kept", kept)] {
        for line in lines {
            writeln!(rows, "    {verb} `{line}`").expect("write to a String");
        }
    }
    rows
}

/// Print `revision`'s commit, its parents and each line of its message that
/// starts `parent`, for a failing assertion to show. Returns its message and
/// its parents.
pub fn print_parent_lines(lab: &Lab, revision: &str) -> (String, Vec<knives::ids::CommitId>) {
    let repo = knives::jj::Repo::open(&lab.work).expect("open the work checkout");
    let message = repo.description_of(revision).expect("read the message");
    let parents = repo.parent_commits(revision).expect("read the parents");
    println!(
        "{revision} at {}: parents {}",
        repo.resolve_commit(revision).expect("resolve the revision"),
        parents
            .iter()
            .map(knives::ids::CommitId::as_str)
            .collect::<Vec<_>>()
            .join(" ")
    );
    for line in message.lines().filter(|line| line.starts_with("parent")) {
        println!("  {line}");
    }
    (message, parents)
}

/// Record an edit event of `integration` in `home`'s ledger of the `demo`
/// fork with knives' own `Scribe` and `Draft`, in the shape `adopt` writes
/// one, from `clone`, the checkout that holds `commit`, the write. Its text
/// says `delta` (`adopted: replaces the recorded …`); its evidence is the
/// commit, then each of `members` (its branch and commit), each a recorded
/// parent under its branch.
pub fn record_integration_edit_event(
    (clone, home): (&Path, &TempDir),
    (commit, delta): (&knives::ids::CommitId, &str),
    members: &[(&str, knives::ids::CommitId)],
) {
    let change = knives::jj::Repo::open(clone)
        .expect("open the clone")
        .change_id_of(commit.as_str())
        .expect("change id of the write");
    let provenance: Vec<(String, knives::ids::CommitId)> = members
        .iter()
        .map(|(branch, member)| ((*branch).to_owned(), member.clone()))
        .collect();
    let parents = members
        .iter()
        .map(|(branch, member)| knives::ledger::RecordedParent {
            commit: member.as_str().to_owned(),
            branches: vec![(*branch).to_owned()],
        })
        .collect();
    let text = format!(
        "edited integration as {} (change {}) with {} parent(s): {delta}; parents: {}",
        commit.short(),
        change.short(),
        provenance.len(),
        knives::release_model::members_event_text(&provenance)
    );
    knives::ledger::Scribe::new(
        knives::ledger::Ledger::at(home.path().join("ledger").join("demo")),
        knives::ids::UpstreamName::new("demo"),
        clone.to_owned(),
        "fixture".to_owned(),
    )
    .record(&knives::ledger::Draft {
        evidence: std::iter::once(commit)
            .chain(members.iter().map(|(_, member)| member))
            .map(|recorded| recorded.as_str().to_owned())
            .collect(),
        parents,
        ..knives::ledger::Draft::event(Some("integration"), text, None)
    })
    .expect("append the edit event");
}

/// What the pre-receive hook of [`refuse_knives_refs`] says when it refuses.
pub const REFUSED_BY_HOOK: &str = "refs/knives/* is not taken here";

/// Make the bare remote at `remote` refuse every push that holds a
/// `refs/knives/*` ref, with a pre-receive hook that says
/// [`REFUSED_BY_HOOK`] on stderr and exits 1; it runs `before_refusing`,
/// shell commands, first on each push it refuses. Every other push is taken.
/// Returns the hook's path: removing it lets the pushes through.
pub fn refuse_knives_refs(remote: &Path, before_refusing: &str) -> PathBuf {
    knives_refs_hook(remote, before_refusing, true)
}

/// Take a push of a `refs/knives/*` ref after running `first` in the hook.
pub fn take_knives_refs_after(remote: &Path, first: &str) -> PathBuf {
    knives_refs_hook(remote, first, false)
}

/// Install the shared publication hook, optionally refusing after `first`.
fn knives_refs_hook(remote: &Path, first: &str, refuse: bool) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let hook = remote.join("hooks").join("pre-receive");
    std::fs::create_dir_all(hook.parent().expect("a hook has a directory"))
        .expect("create the remote's hooks directory");
    let answer = if refuse {
        format!("echo '{REFUSED_BY_HOOK}' >&2\n  exit 1")
    } else {
        String::new()
    };
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\nmatched=0\nwhile read old new ref; do\n  case \"$ref\" in\n    \
             refs/knives/*) matched=1 ;;\n  esac\ndone\nif [ \"$matched\" = 1 ]; then\n\
             {first}\n  {answer}\nfi\nexit 0\n"
        ),
    )
    .expect("write the pre-receive hook");
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))
        .expect("make the hook executable");
    hook
}

/// Shell commands that run jj once from a receive hook, outside its git
/// quarantine and repository environment. A failed jj command fails the push.
pub fn jj_once_from_hook(work: &Path, marker: &Path, args: &str) -> String {
    format!(
        "  if [ ! -e '{marker}' ]; then\n    touch '{marker}'\n    ( unset GIT_DIR \
         GIT_QUARANTINE_PATH GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES; jj \
         --repository '{work}' --ignore-working-copy {args} ) || exit 1\n  fi",
        marker = marker.display(),
        work = work.display(),
    )
}

/// Delete from the lab's bare publish remote, `origin`, each ref under
/// `refs/knives/` that keeps `commit`, as each recording command publishes
/// a write: what that remote holds of a write recorded before knives
/// published its writes. Its objects stay, but no ref reaches them, so no
/// clone or fetch brings them. Where there is none, there is nothing to
/// delete: the caller's own check that its second clone lacks the commit is
/// what holds the fixture, and the publication itself is held by the tests
/// of it.
pub fn unpublish(lab: &Lab, commit: &knives::ids::CommitId) {
    let origin = lab.temp_origin();
    let suffix = format!("/{}", commit.as_str());
    let listed = git_output(
        &origin,
        ["for-each-ref", "--format=%(refname)", "refs/knives/"],
    );
    for reference in listed
        .lines()
        .filter(|reference| reference.ends_with(&suffix))
    {
        git_output(&origin, ["update-ref", "-d", reference]);
    }
}

/// The demo fork's namespace, derived from its actual registry identity.
pub fn ledger_path(home: &Path) -> PathBuf {
    let source = std::fs::read_to_string(home.join("repos.toml")).expect("read fixture registry");
    let registry: knives::config::Registry = toml::from_str(&source).expect("fixture registry");
    let entry = registry.repos.get("demo").expect("demo fixture entry");
    home.join("ledger")
        .join(entry.upstream_name("demo").as_str())
}

/// The fork's ledger entries, read anew.
pub fn ledger_entries(home: &TempDir) -> Vec<knives::ledger::Entry> {
    knives::ledger::Ledger::at(ledger_path(home.path()))
        .read()
        .expect("read ledger")
        .entries
}

/// Clone the lab's bare publish remote, `origin`, with `jj git clone`, into
/// its own object store: no `--shared` and no alternates, which it asserts.
/// It adds no remote and sets no identity: each caller keeps its own
/// configuration, fetch order and checks of the clone.
pub fn clone_publish_remote(lab: &Lab, name: &str) -> PathBuf {
    let clone = lab.temp_path().join(name);
    jj(
        lab.temp_path(),
        [
            "git",
            "clone",
            lab.temp_origin().to_str().expect("utf-8 path"),
            clone.to_str().expect("utf-8 path"),
        ],
    );
    let alternates = git_output(
        &clone,
        ["rev-parse", "--git-path", "objects/info/alternates"],
    );
    assert!(
        !clone.join(&alternates).exists(),
        "the clone shares objects through {alternates}"
    );
    clone
}

/// A clone of the lab's fork made now with `jj git clone` of its bare
/// publish remote, `origin`, which shares no object store with any other
/// clone ([`clone_publish_remote`]). It is given the `upstream` remote,
/// which binds it as the `demo` fork, and fetches that remote alone, which
/// keeps no write: from then on only knives' own fetch brings it anything
/// ([`knives_sync`]).
pub fn own_store_clone(lab: &Lab, name: &str) -> PathBuf {
    let clone = clone_publish_remote(lab, name);
    configure_jj_repo_identity(&clone);
    let upstream = git_output(lab.work_path(), ["config", "--get", "remote.upstream.url"]);
    if upstream != lab.upstream.to_string_lossy() {
        let rewrite = format!("url.{}.insteadOf", lab.upstream.display());
        git_output(&clone, ["config", &rewrite, &upstream]);
    }
    jj(
        &clone,
        ["git", "remote", "add", "upstream", upstream.as_str()],
    );
    jj(&clone, ["git", "fetch", "--remote", "upstream"]);
    clone
}

/// `knives --text sync demo --no-github` from `directory`: knives' own fetch
/// of the fork, every remote and the release writes its publish remote
/// keeps, with no forge asked.
pub fn knives_sync(lab: &Lab, home: &TempDir, directory: &Path) -> Output {
    historical_capture::output(&mut knives_command(
        directory,
        home.path(),
        lab.temp_path(),
        &["--text", "sync", "demo", "--no-github"],
    ))
    .expect("run knives sync")
}

/// Every visible commit of the jj repository at `directory`, `jj log -r
/// 'all()'`, and every bookmark, local and remote, `jj bookmark list
/// --all`, as jj prints them.
pub fn visible_commits_and_bookmarks(directory: &Path) -> (String, String) {
    (
        jj_output(
            directory,
            [
                "--ignore-working-copy",
                "log",
                "--no-graph",
                "-r",
                "all()",
                "-T",
                "commit_id ++ \"\\n\"",
            ],
        ),
        jj_output(
            directory,
            ["--ignore-working-copy", "bookmark", "list", "--all"],
        ),
    )
}

/// This kernel's boot, as Linux names it. Read here, not from knives, so a
/// test does not take the code under test at its word.
pub fn this_boot() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .expect("read this kernel's boot id")
        .trim()
        .to_owned()
}

/// A boot this kernel does not run: an earlier boot of this host.
pub fn ended_boot() -> String {
    let ended = "00000000-0000-4000-8000-000000000000";
    assert_ne!(
        this_boot(),
        ended,
        "fixture: this kernel runs the ended boot"
    );
    ended.to_owned()
}

/// A place on this host that is not this process's own: this host's name
/// and a PID namespace no process of this test runs in.
pub fn another_place_on_this_host() -> String {
    let here = knives::liveness::this_place();
    let (host, namespace) = here
        .rsplit_once(' ')
        .expect("a place names a host and a PID namespace");
    let other = "pid:[4026532999]";
    assert_ne!(
        namespace, other,
        "fixture: this test runs in the other namespace"
    );
    format!("{host} {other}")
}

/// What a read must leave as it found it in a colocated checkout: every ref,
/// every Git object, every file of jj's commit metadata
/// (`.jj/repo/store/extra`), and every lock file under `.git` and `.jj`
/// ([`repository`]).
#[derive(Debug, PartialEq, Eq)]
pub struct Repository {
    refs: Vec<String>,
    objects: Vec<String>,
    commit_metadata: Vec<String>,
    locks: Vec<String>,
}

/// [`Repository`] of the colocated checkout at `checkout`.
pub fn repository(checkout: &Path) -> Repository {
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(checkout)
            .output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?}: {output:?}");
        let mut lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_owned)
            .collect();
        lines.sort();
        lines
    };
    let mut locks = files_under(&checkout.join(".git"));
    locks.extend(files_under(&checkout.join(".jj")));
    locks.retain(|path| {
        let path = Path::new(path);
        path.file_name().is_some_and(|name| name == "lock")
            || path
                .extension()
                .is_some_and(|extension| extension == "lock")
    });
    Repository {
        refs: git(&["for-each-ref", "--format=%(refname) %(objectname)"]),
        objects: git(&[
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectname) %(objecttype)",
        ]),
        commit_metadata: files_under(&checkout.join(".jj/repo/store/extra")),
        locks,
    }
}

/// Every file under `directory`, recursively, by its full path, sorted.
fn files_under(directory: &Path) -> Vec<String> {
    let mut files = Vec::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).expect("list a repository directory") {
            let path = entry.expect("read a directory entry").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path.display().to_string());
            }
        }
    }
    files.sort();
    files
}

/// The message of the one commit a recording verb writes to probe the
/// commit store before it reads anything, which no operation holds.
pub const STORE_PROBE_MESSAGE: &str = "knives: check that the commit store takes a write";

/// Each `refs/jj/keep/*` ref of the colocated checkout at `checkout` whose
/// commit nothing else holds, by its commit id and subject: jj does not
/// hold it, no other Git ref reaches it (a published write's root under
/// `refs/knives/` reaches that write and its parents), and it is not the
/// commit-store probe ([`STORE_PROBE_MESSAGE`]). These are commits written
/// in a transaction that was dropped, or in a stage that never landed,
/// which no operation, no index and no ref holds.
pub fn keep_refs_of_dropped_commits(checkout: &Path) -> Vec<(String, String)> {
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(checkout)
            .output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    let named: std::collections::BTreeSet<String> =
        git(&["rev-list", "--exclude=refs/jj/keep/*", "--all"])
            .lines()
            .map(ToOwned::to_owned)
            .collect();
    git(&["for-each-ref", "--format=%(objectname)", "refs/jj/keep"])
        .lines()
        .filter(|id| !named.contains(*id))
        .filter_map(|id| {
            let subject = git(&["log", "-1", "--format=%s", id]);
            let held = Command::new("jj")
                .args([
                    "--ignore-working-copy",
                    "log",
                    "--no-graph",
                    "-T",
                    "commit_id",
                    "-r",
                    id,
                ])
                .current_dir(checkout)
                .output()
                .expect("run jj")
                .status
                .success();
            (!held && subject != STORE_PROBE_MESSAGE).then(|| (id.to_owned(), subject))
        })
        .collect()
}

/// A directory holding a `jj` that runs the real one and, right after the
/// `after`th `jj git import` that succeeds, runs `script` in the work
/// checkout, as another writer of the clone would; and the `PATH` that puts
/// it first. The marker this returns exists once the script ran.
pub fn jj_that_acts_after_imports(
    lab: &Lab,
    after: u32,
    script: &str,
) -> (tempfile::TempDir, std::ffi::OsString, PathBuf) {
    jj_that_acts_at_import(lab, (after, true), script)
}

/// [`jj_that_acts_after_imports`], but `script` runs just before the
/// `before`th `jj git import` starts, so that it acts after everything the
/// command read before that import, jj's own operations included.
pub fn jj_that_acts_before_import(
    lab: &Lab,
    before: u32,
    script: &str,
) -> (tempfile::TempDir, std::ffi::OsString, PathBuf) {
    jj_that_acts_at_import(lab, (before, false), script)
}

/// The shim of [`jj_that_acts_after_imports`] and
/// [`jj_that_acts_before_import`]: `script` runs at the `nth` `jj git
/// import`, after it where `after`, else before it.
fn jj_that_acts_at_import(
    lab: &Lab,
    (nth, after): (u32, bool),
    script: &str,
) -> (tempfile::TempDir, std::ffi::OsString, PathBuf) {
    let path = std::env::var_os("PATH").expect("PATH is set");
    let real = std::env::split_paths(&path)
        .map(|directory| directory.join("jj"))
        .find(|candidate| candidate.is_file())
        .expect("jj on PATH");
    let shim = tempfile::tempdir().expect("create the jj shim directory");
    let count = shim.path().join("imports");
    let marker = shim.path().join("acted");
    let act = format!(
        "( cd '{work}' && {script} ) || exit 1\n  touch '{marker}'\n",
        work = lab.work_path().display(),
        marker = marker.display(),
    );
    let body = if after {
        format!(
            "#!/bin/sh\n\"{real}\" \"$@\"\nstatus=$?\nif [ $status -eq 0 ]; then\n  case \" $* \" \\
             in\n    *\" git import \"*)\n      n=$(cat '{count}' 2>/dev/null || echo 0)\n      \\
             n=$((n + 1))\n      echo \"$n\" > '{count}'\n      if [ \"$n\" -eq {nth} ]; then\n  \\
             {act}      fi\n      ;;\n  esac\nfi\nexit $status\n",
            real = real.display(),
            count = count.display(),
        )
    } else {
        format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" git import \"*)\n    n=$(cat '{count}' \\
             2>/dev/null || echo 0)\n    n=$((n + 1))\n    echo \"$n\" > '{count}'\n    if [ \\
             \"$n\" -eq {nth} ]; then\n  {act}    fi\n    ;;\nesac\nexec \"{real}\" \"$@\"\n",
            real = real.display(),
            count = count.display(),
        )
    };
    let jj = shim.path().join("jj");
    std::fs::write(&jj, body).expect("write the jj shim");
    let mut permissions = std::fs::metadata(&jj).expect("read the shim").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    std::fs::set_permissions(&jj, permissions).expect("make the shim executable");
    let path = std::env::join_paths(
        std::iter::once(shim.path().to_path_buf()).chain(std::env::split_paths(&path)),
    )
    .expect("join PATH");
    (shim, path, marker)
}
