//! `knives release rebase`: the release moves onto a newer trunk, with each
//! member whose commits the trunk does not hold.
//!
//! Refused when every pin is frozen, when a stale parent cannot be mapped, when
//! every member landed, or when the release is held only as a remote ref; a
//! followed dated release that moved sideways is repaired with a merge. A bare
//! rebase finds its target through the merged pull requests read from the
//! snapshot and drops members whose work landed — by merge or by squash — unless
//! `--no-drop` or work past the pull keeps them, and the drop's event carries
//! the rebase's mark when knives could not check the release in hand; a second
//! rebase does not grow the release, and one already at its target still
//! drops landed members.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/forge_shim.rs"]
mod forge_shim;
#[path = "common/lab.rs"]
mod lab;
#[path = "common/release_forge.rs"]
mod release_forge;

use forge_shim::{install_snapshot_gh, path_with_gh_shim, pull_record};
use knives::jj::Repo;
use lab::{
    Lab, ReleaseOutput, commit_at, extend_branch, file_at_revision, knives_release, knives_start,
    print_parent_lines, release_command, release_parents, release_test_home,
    release_test_home_pinned,
};
use release_forge::{
    ReleaseWithSnapshotForgeInput, knives_release_with_forge, release_with_snapshot_forge,
};

#[test]
fn release_rebase_refuses_when_every_pin_is_frozen() {
    // Given: a dated release whose only consumer pins it by revision. Moving the
    // bookmark in place would reach nobody, so this requires a new dated cut.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home_pinned(
        &lab,
        "rev = \"release/2026-08-03\"",
        "rev = \"release/2026-08-04\"",
    );
    lab.advance_upstream("upstream advance\n");
    let before = Repo::open(&lab.work)
        .expect("open")
        .resolve_commit(release)
        .expect("resolve release before refusal");

    // When: the real binary is asked to rebase the release onto upstream.
    let output = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: it directs the caller to a dated cut, exits incomplete, and does not move it.
    assert_eq!(
        output.status.code(),
        Some(3),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("frozen") && stdout.contains("cut a new dated release"),
        "frozen-pin guidance missing: {stdout}"
    );
    let after = Repo::open(&lab.work)
        .expect("reopen")
        .resolve_commit(release)
        .expect("resolve release after refusal");
    assert_eq!(before, after, "a frozen release was moved in place");
}

#[test]
fn release_rebase_refusal_for_fixed_release_explains_that_revision_pins_cannot_follow_it() {
    // Given: a fixed release branch whose only consumer pin is a frozen revision.
    let lab = Lab::new();
    let release = "integration";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let consumer = lab.consumer_with_pin_history(
        "pyproject.toml",
        "# checkout pin\nwork = { git = \"https://forge.invalid/acme/work.git\", rev = \"integration\" }\n",
        "# origin pin\nwork = { git = \"https://forge.invalid/acme/work.git\", rev = \"integration\" }\n",
    );
    let home = tempfile::tempdir().expect("create config home");
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.demo]\nupstream = \"{}\"\norigin = \"https://forge.invalid/acme/work.git\"\nrelease_branch = \"integration\"\n",
            lab.upstream.display(),
        ),
    )
    .expect("write fixed-release registry");
    lab.advance_upstream("upstream advance\n");

    // When: the fixed release is asked to move in place.
    let output = knives_release(
        &lab,
        &home,
        &[
            "--consumer",
            consumer.to_str().expect("utf-8 consumer path"),
            "rebase",
            "main@upstream",
        ],
    );

    // Then: it is incomplete and names the only viable remediation.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(3),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("update the frozen consumer pins")
            && stdout.contains("fixed branches cannot reach revision pins"),
        "fixed-scheme guidance missing: {stdout}"
    );
}

#[test]
fn release_rebase_repairs_a_followed_dated_release_with_a_sideways_merge() {
    // Given: an existing dated release, a consumer that follows it, and a new upstream commit.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let previous_parents = Repo::open(&lab.work)
        .expect("open release repository")
        .parents_of(release)
        .expect("read existing release parents");
    let (home, _consumer) = release_test_home(&lab);
    lab.advance_upstream("upstream advance\n");
    let upstream = Repo::open(&lab.work)
        .expect("reopen release repository")
        .resolve_commit("main@upstream")
        .expect("resolve advanced upstream");
    // When: the repair command moves the existing release onto a new flat merge.
    let output = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: the command succeeds; the legacy trunk parent is shed — the base is
    // never a parent — and the members were rebased onto the new upstream,
    // their bookmarks following.
    assert!(
        output.status.success(),
        "release rebase failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let repo = Repo::open(&lab.work).expect("reopen repaired release repository");
    let parents = release_parents(&lab, release);
    let old_base = &previous_parents[0]; // lab.octopus puts main@origin first
    assert!(
        !parents.contains(&old_base.commit),
        "superseded base still a parent: {parents:?}"
    );
    assert!(
        !parents.contains(&upstream),
        "the new upstream must not become a parent either: {parents:?}"
    );
    assert_eq!(
        parents,
        vec![commit_at(&lab, "feat/alpha"), commit_at(&lab, "feat/beta")],
        "the rewritten members are the whole parent set"
    );
    assert!(
        repo.is_ancestor(&upstream, &commit_at(&lab, release))
            .expect("ancestry"),
        "the release must contain the upstream through its members"
    );
}

#[test]
fn a_second_rebase_does_not_grow_the_release() {
    // Given: a release rebased once already, and upstream advancing again.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);

    // When: the release is rebased after each upstream advance.
    for advance in ["first advance\n", "second advance\n"] {
        lab.advance_upstream(advance);
        let output = knives_release(&lab, &home, &["rebase", "main@upstream"]);
        assert!(
            output.status.success(),
            "rebase failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // Then: two parents — the members — whatever the rebase count. The first
    // rebase sheds the legacy trunk parent and no rebase adds one back.
    let parents = Repo::open(&lab.work)
        .expect("open")
        .parents_of(release)
        .expect("parents");
    assert_eq!(parents.len(), 2, "parents accumulated: {parents:?}");
}

#[test]
fn a_rebase_refuses_a_stale_parent_it_cannot_map() {
    // Given: a standard release whose captured alpha tip is no longer held by alpha.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let stale_parent = Repo::open(&lab.work)
        .expect("open")
        .resolve_commit("feat/alpha")
        .expect("resolve captured alpha");
    lab.advance_upstream("upstream advance\n");
    lab.jj_work(["new", "-r", "feat/alpha"]);
    lab.jj_work(["bookmark", "set", "feat/alpha", "-r", "@"]);
    lab.jj_work(["new"]);
    let (home, _consumer) = release_test_home(&lab);
    let before = Repo::open(&lab.work)
        .expect("reopen")
        .resolve_commit(release)
        .expect("resolve release before refusal");

    // When: the real binary attempts to replace the release base.
    let output = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: it refuses rather than carrying the stale parent or moving the release.
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(3), "{text}");
    assert!(
        text.contains(&stale_parent.as_str()[..12]),
        "refusal must name the stale parent: {text}"
    );
    assert!(
        text.contains("feat/alpha (now "),
        "refusal must say where alpha moved: {text}"
    );
    let after = Repo::open(&lab.work)
        .expect("reopen")
        .resolve_commit(release)
        .expect("resolve release after refusal");
    assert_eq!(before, after, "refusal moved the release");
}

#[test]
fn a_rebase_keeps_a_landed_bookmark_held_member() {
    // Given: alpha is both held by its bookmark and reachable from the explicit replacement.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let alpha = Repo::open(&lab.work)
        .expect("open")
        .resolve_commit("feat/alpha")
        .expect("resolve alpha");
    lab.advance_upstream("upstream advance\n");
    lab.jj_work([
        "new",
        "-r",
        "main@upstream",
        "-r",
        "feat/alpha",
        "-m",
        "upstream merge carrying alpha",
    ]);
    let replacement = lab.revision(&lab.work, "@", "commit_id");
    lab.jj_work(["new"]);
    let (home, _consumer) = release_test_home(&lab);

    // When: rebase uses that merge as its explicit replacement base.
    let output = knives_release(&lab, &home, &["rebase", replacement.trim()]);

    // Then: alpha remains a direct member parent despite being reachable from replacement.
    assert!(
        output.status.success(),
        "rebase failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parents = Repo::open(&lab.work)
        .expect("reopen")
        .parents_of(release)
        .expect("read repaired parents");
    assert_eq!(parents.len(), 2, "parents: {parents:?}");
    assert!(
        parents.iter().any(|parent| parent.commit == alpha),
        "landed alpha was dropped: {parents:?}"
    );
}

#[test]
fn a_rebase_moves_the_whole_composition_onto_the_target() {
    // Given: two members forked from the old trunk, their merge conflict
    // resolved on the release, and an upstream that has advanced. `rebase` is
    // `jj rebase -b <release> -d <target>`: the members whose commits the
    // target's history does not hold move onto the target, and the release
    // moves with them — the trunk never becomes a parent.
    let lab = Lab::new();
    lab.branch("feat/alpha", "shared.txt", "alpha\n");
    lab.branch("feat/beta", "shared.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(
        Repo::open(&lab.work)
            .expect("open first cut")
            .resolve_commit("release/2026-08-04")
            .is_ok(),
        "first cut was not named: {first:?}"
    );
    lab.jj_work(["new", "release/2026-08-04"]);
    std::fs::write(lab.work.join("shared.txt"), "resolved\n").expect("resolve conflict");
    lab.jj_work(["squash"]);
    // The hand resolution is recorded before the rebase: every write refuses
    // a release carrying a change knives did not write or adopt.
    let adopted = knives_release(&lab, &home, &["adopt", "release/2026-08-04"]);
    assert!(
        String::from_utf8_lossy(&adopted.stdout)
            .contains("as the newest write of release/2026-08-04"),
        "adopt did not record the resolution: {}\n{}",
        String::from_utf8_lossy(&adopted.stdout),
        String::from_utf8_lossy(&adopted.stderr)
    );
    let old_alpha = commit_at(&lab, "feat/alpha");
    lab.advance_upstream("advance\n");

    // When: the composition is rebased onto the advanced trunk.
    let output = knives_release(&lab, &home, &["rebase", "main@upstream"]);
    assert!(
        output.status.success(),
        "rebase failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // Then: the members were rewritten onto the new trunk and their bookmarks
    // followed; the release's parents are exactly the moved members.
    let repo = Repo::open(&lab.work).expect("reopen after rebase");
    let trunk = commit_at(&lab, "main@upstream");
    let new_alpha = commit_at(&lab, "feat/alpha");
    assert_ne!(new_alpha, old_alpha, "alpha was not rewritten");
    assert!(
        repo.is_ancestor(&trunk, &new_alpha).expect("ancestry"),
        "alpha does not sit on the new trunk"
    );
    let parents = release_parents(&lab, "release/2026-08-04");
    assert!(parents.contains(&new_alpha), "{parents:?}");
    assert!(
        !parents.contains(&trunk),
        "the trunk must not become a parent: {parents:?}"
    );
    assert_eq!(parents.len(), 2, "{parents:?}");
    assert!(
        repo.is_ancestor(&trunk, &commit_at(&lab, "release/2026-08-04"))
            .expect("ancestry"),
        "the release does not contain the new trunk through its members"
    );
    // And: the recorded resolution replayed through the rebase.
    assert_eq!(
        file_at_revision(&lab, "release/2026-08-04", "shared.txt"),
        "resolved\n"
    );
}

#[test]
fn a_bare_rebase_with_no_merged_pull_request_requires_a_commit() {
    // Given: a release in hand, and a forge whose only pull request is still open.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);
    lab.advance_upstream("upstream advance\n");
    let before = commit_at(&lab, release);
    let pulls = format!("[{}]", pull_record(7, "OPEN", "feat/alpha", None));

    // When: the bare rebase asks the forge for a default target.
    let output = knives_release_with_forge(&lab, &home, &pulls, &["rebase"]);

    // Then: with nothing merged there is no default, and the release stays put.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(3),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains(
            "demo: no pull request has merged, so there is no default target; \
             provide a commit to rebase onto"
        ),
        "missing refusal guidance: {stdout}"
    );
    assert_eq!(before, commit_at(&lab, release), "the release moved anyway");
}

#[test]
fn a_bare_rebase_reads_merged_pulls_through_the_snapshot() {
    // Given: alpha merged upstream by a merge commit, beta still open, and the
    // trunk advanced past that merge afterwards.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);
    lab.publish_pull("feat/alpha", 7);
    lab.merge_pull_with_merge_commit(7);
    let merged_at = commit_at(&lab, "main@upstream");
    lab.advance_upstream("beyond the merge\n");
    let tip = commit_at(&lab, "main@upstream");
    let pulls = format!(
        "[{},{}]",
        pull_record(7, "MERGED", "feat/alpha", Some(merged_at.as_str())),
        pull_record(8, "OPEN", "feat/beta", None)
    );

    // When: the bare rebase asks the forge instead of taking a target.
    let output = knives_release_with_forge(&lab, &home, &pulls, &["rebase"]);

    // Then: the release lands on the merge commit, not the later tip.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "rebase failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains(&format!(
            "demo: every merged pull request (#7) is in main@upstream by {}; rebasing onto it",
            &merged_at.as_str()[..12]
        )),
        "missing target explanation: {stdout}"
    );
    let repo = Repo::open(&lab.work).expect("reopen after the default rebase");
    let at_release = commit_at(&lab, release);
    assert!(
        repo.is_ancestor(&merged_at, &at_release).expect("ancestry"),
        "the release does not contain the merge commit"
    );
    assert!(
        !repo.is_ancestor(&tip, &at_release).expect("ancestry"),
        "the release overshot the merged point onto the trunk tip"
    );
}

#[test]
fn a_bare_rebase_covers_the_latest_of_several_merged_pull_requests() {
    // Given: alpha and gamma merged upstream in that order, so gamma's merge
    // commit is the first trunk commit containing both.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);
    lab.publish_pull("feat/alpha", 7);
    lab.merge_pull_with_merge_commit(7);
    let first_merge = commit_at(&lab, "main@upstream");
    lab.publish_pull("feat/gamma", 8);
    lab.merge_pull_with_merge_commit(8);
    let second_merge = commit_at(&lab, "main@upstream");
    lab.advance_upstream("beyond both merges\n");
    let tip = commit_at(&lab, "main@upstream");
    let pulls = format!(
        "[{},{}]",
        pull_record(7, "MERGED", "feat/alpha", Some(first_merge.as_str())),
        pull_record(8, "MERGED", "feat/gamma", Some(second_merge.as_str()))
    );

    // When: the bare rebase chooses among several merged pull requests.
    let output = knives_release_with_forge(&lab, &home, &pulls, &["rebase"]);

    // Then: the later merge commit wins because it contains the earlier one.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "rebase failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains(&format!(
            "demo: every merged pull request (#7, #8) is in main@upstream by {}; \
             rebasing onto it",
            &second_merge.as_str()[..12]
        )),
        "missing target explanation: {stdout}"
    );
    let repo = Repo::open(&lab.work).expect("reopen after the default rebase");
    let at_release = commit_at(&lab, release);
    assert!(
        repo.is_ancestor(&second_merge, &at_release)
            .expect("ancestry"),
        "the release does not contain the covering merge commit"
    );
    assert!(
        !repo.is_ancestor(&tip, &at_release).expect("ancestry"),
        "the release overshot the merged point onto the trunk tip"
    );
}

#[test]
fn a_bare_rebase_refuses_when_a_merged_candidate_fact_is_omitted() {
    // Given: discovery names two merged pull requests that are on local trunk,
    // but the facts batch answers only the latter one.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);
    lab.publish_pull("feat/alpha", 7);
    lab.merge_pull_with_merge_commit(7);
    let first_merge = commit_at(&lab, "main@upstream");
    lab.publish_pull("feat/gamma", 8);
    lab.merge_pull_with_merge_commit(8);
    let second_merge = commit_at(&lab, "main@upstream");
    let before = commit_at(&lab, release);
    let pulls = format!(
        "[{},{}]",
        pull_record(7, "MERGED", "feat/alpha", Some(first_merge.as_str())),
        pull_record(8, "MERGED", "feat/gamma", Some(second_merge.as_str()))
    );

    let output = release_with_snapshot_forge(ReleaseWithSnapshotForgeInput {
        lab: &lab,
        home: &home,
        pulls: &pulls,
        withheld_facts: &[7],
        args: &["rebase"],
        output: ReleaseOutput::Text,
    });

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(3),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    let text = format!("{stdout}\n{stderr}");
    assert!(
        text.contains("#7") && !text.contains("rebasing onto it"),
        "the refusal did not name the unanswered merged pull request: {text}"
    );
    assert_eq!(before, commit_at(&lab, release), "the release moved anyway");
}

#[test]
fn a_bare_rebase_refuses_merged_work_missing_from_the_local_trunk() {
    // Given: the forge says a pull request merged, but its merge commit is not
    // in the local repository at all.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);
    lab.advance_upstream("upstream advance\n");
    let before = commit_at(&lab, release);
    let pulls = format!(
        "[{}]",
        pull_record(
            7,
            "MERGED",
            "feat/alpha",
            Some("feedfacefeedfacefeedfacefeedfacefeedface")
        )
    );

    // When: the bare rebase tries to place that merge on the local trunk.
    let output = knives_release_with_forge(&lab, &home, &pulls, &["rebase"]);

    // Then: it refuses with fetch guidance rather than guessing, and moves nothing.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(3),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains(
            "demo: the merge commit(s) of #7 are not in the local main@upstream; \
             run knives sync, or provide a commit to rebase onto"
        ),
        "missing fetch guidance: {stdout}"
    );
    assert_eq!(before, commit_at(&lab, release), "the release moved anyway");
}

#[test]
fn a_bare_rebase_fails_with_the_read_error_when_a_held_merge_commit_cannot_be_read() {
    // Given: the forge says alpha merged by a merge commit that the local
    // repository holds in its index, below the trunk's tip, but whose object
    // is gone from the git store, so reading it fails though the trunk holds
    // that landing.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);
    lab.publish_pull("feat/alpha", 7);
    lab.merge_pull_with_merge_commit(7);
    let merged_at = commit_at(&lab, "main@upstream");
    lab.advance_upstream("beyond the merge\n");
    let before = commit_at(&lab, release);
    let pulls = format!(
        "[{}]",
        pull_record(7, "MERGED", "feat/alpha", Some(merged_at.as_str()))
    );
    let git_dir = lab.jj_work_output(["git", "root"]);
    let (fan_out, rest) = merged_at.as_str().split_at(2);
    let object = std::path::Path::new(git_dir.trim())
        .join("objects")
        .join(fan_out)
        .join(rest);
    assert!(
        object.is_file(),
        "the merge commit {merged_at} is packed, so deleting {} cannot make its read fail",
        object.display()
    );
    std::fs::remove_file(&object).expect("delete the merge commit's object");

    // When: the bare rebase tries to place that merge on the local trunk.
    let output = knives_release_with_forge(&lab, &home, &pulls, &["rebase"]);

    // Then: it fails with the read's error, naming the pull request and the
    // merge commit, rather than saying the trunk lacks that landing, and
    // moves nothing.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let text = format!("stdout: {stdout}\nstderr: {stderr}");
    assert!(
        !text.contains("not in the local"),
        "a merge commit the repository holds but cannot read was called missing: {text}"
    );
    let failed_read = stderr.lines().any(|line| {
        line.starts_with("knives: ")
            && line.contains("#7")
            && line.contains(merged_at.as_str())
            && line.contains("not found")
    });
    assert!(
        failed_read,
        "no error line names #7, its merge commit and the failed read: {text}"
    );
    assert_eq!(before, commit_at(&lab, release), "the release moved anyway");
}

#[test]
fn a_bare_rebase_drops_a_member_whose_pull_request_landed() {
    // Given: alpha merged upstream by a merge commit and beta still open.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);
    lab.publish_pull("feat/alpha", 7);
    lab.merge_pull_with_merge_commit(7);
    let merged_at = commit_at(&lab, "main@upstream");
    lab.advance_upstream("beyond the merge\n");
    let pulls = format!(
        "[{},{}]",
        pull_record(7, "MERGED", "feat/alpha", Some(merged_at.as_str())),
        pull_record(8, "OPEN", "feat/beta", None)
    );

    // When: the bare rebase lands on the merge commit.
    let output = knives_release_with_forge(&lab, &home, &pulls, &["rebase"]);

    // Then: alpha's parent is dropped, its bookmark untouched, and the drop is
    // recorded on the release itself.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "rebase failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("dropped feat/alpha: landed upstream as #7"),
        "missing drop report: {stdout}"
    );
    assert_eq!(
        release_parents(&lab, release),
        vec![commit_at(&lab, "feat/beta")],
        "the landed member must be the only parent removed"
    );
    assert!(
        Repo::open(&lab.work)
            .expect("reopen")
            .resolve_commit("feat/alpha")
            .is_ok(),
        "dropping the parent must not touch the branch"
    );
    assert!(
        lab.revision(&lab.work, release, "description")
            .contains("dropped feat/alpha: landed upstream as #7"),
        "the release description must record the drop"
    );
}

#[test]
fn a_bare_rebase_that_drops_a_landed_member_names_a_heading_held_twice_once() {
    // Given: alpha merged upstream by a merge commit, and beta still open,
    // whose changelog's one `[Unreleased]` section holds `### Added` twice.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch(
        "feat/beta",
        "CHANGELOG.md",
        "# Changelog\n\n## [Unreleased]\n\n### Added\n\n- Beta's addition.\n\n### Added\n\n\
         - An earlier addition.\n",
    );
    lab.octopus(release, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);
    lab.publish_pull("feat/alpha", 7);
    lab.merge_pull_with_merge_commit(7);
    let merged_at = commit_at(&lab, "main@upstream");
    let pulls = format!(
        "[{},{}]",
        pull_record(7, "MERGED", "feat/alpha", Some(merged_at.as_str())),
        pull_record(8, "OPEN", "feat/beta", None)
    );

    // When: the bare rebase moves the release onto the merge commit, then
    // drops alpha, so the command writes the release twice.
    let output = knives_release_with_forge(&lab, &home, &pulls, &["rebase"]);

    // Then: one line names the file and the heading, for the release the
    // drop left.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "rebase failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("dropped feat/alpha: landed upstream as #7"),
        "missing drop report: {stdout}"
    );
    assert_eq!(
        release_parents(&lab, release),
        vec![commit_at(&lab, "feat/beta")],
        "{stdout}"
    );
    assert_eq!(stdout.matches("[Unreleased] holds").count(), 1, "{stdout}");
    assert!(
        stdout.contains(
            "  CHANGELOG.md: [Unreleased] holds `### Added` twice; knives changed no line for \
             it; join them by hand before you push\n"
        ),
        "{stdout}"
    );
}

/// Put a `jj` in `shim`, ahead of the real one on `PATH`, that refuses the
/// read by which the drop of a landed member asks whether it carries work
/// past the target: `jj log` with the template that asks whether each
/// commit of a range is empty. That read comes after the rebase stages its
/// move and its re-describe, and before it stages the drop's write. Every
/// other call reaches the real `jj`.
fn install_jj_refusing_the_landed_read(shim: &std::path::Path) {
    let real = std::env::split_paths(&std::env::var_os("PATH").expect("PATH is set"))
        .map(|directory| directory.join("jj"))
        .find(|candidate| candidate.is_file())
        .expect("find jj on PATH");
    let jj = shim.join("jj");
    std::fs::write(
        &jj,
        format!(
            "#!/bin/sh\nfor argument in \"$@\"; do\n  case \"$argument\" in\n    'empty ++ '*) \
             echo 'planted: the landed read is refused' >&2; exit 1 ;;\n  esac\ndone\nexec '{}' \
             \"$@\"\n",
            real.display()
        ),
    )
    .expect("write the jj shim");
    let mut permissions = std::fs::metadata(&jj)
        .expect("read the jj shim's permissions")
        .permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    std::fs::set_permissions(&jj, permissions).expect("make the jj shim executable");
}

/// Everything a rebase that writes nothing leaves as it found it: every
/// visible commit of the work checkout, its local bookmarks, the fork's
/// ledger, and the edit refs the publish remote, origin, holds.
#[derive(Debug, PartialEq)]
struct Untouched {
    visible: Vec<knives::ids::CommitId>,
    bookmarks: Vec<(knives::ids::BookmarkRef, knives::ids::CommitId)>,
    events: Vec<knives::ledger::Entry>,
    published_edits: String,
}

impl Untouched {
    /// The work checkout, the ledger in `home` and the lab's origin, now.
    fn read(lab: &Lab, home: &tempfile::TempDir) -> Self {
        Self {
            visible: knives::jj::commits_matching(&lab.work, "all()")
                .expect("list the visible commits"),
            bookmarks: Repo::open(&lab.work)
                .expect("open the work checkout")
                .bookmark_tips()
                .expect("read the bookmarks")
                .into_iter()
                .filter(|(reference, _)| matches!(reference, knives::ids::BookmarkRef::Local(_)))
                .collect(),
            events: lab::ledger_entries(home),
            published_edits: lab::git_output(
                &lab.temp_origin(),
                [
                    "for-each-ref",
                    "--format=%(refname) %(objectname)",
                    "refs/knives/edits/",
                ],
            ),
        }
    }
}

#[test]
fn a_bare_rebase_whose_drop_fails_writes_nothing_and_its_rerun_names_a_heading_held_twice_once() {
    // Given: alpha merged upstream by a merge commit, and beta still open,
    // whose changelog's one `[Unreleased]` section holds `### Added` twice;
    // and a `jj` that refuses the read of whether alpha carries work past
    // the target, which comes after the rebase stages its move and its
    // re-describe.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch(
        "feat/beta",
        "CHANGELOG.md",
        "# Changelog\n\n## [Unreleased]\n\n### Added\n\n- Beta's addition.\n\n### Added\n\n\
         - An earlier addition.\n",
    );
    lab.octopus(release, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);
    lab.publish_pull("feat/alpha", 7);
    lab.merge_pull_with_merge_commit(7);
    let merged_at = commit_at(&lab, "main@upstream");
    let pulls = format!(
        "[{},{}]",
        pull_record(7, "MERGED", "feat/alpha", Some(merged_at.as_str())),
        pull_record(8, "OPEN", "feat/beta", None)
    );
    let before = Untouched::read(&lab, &home);
    let shim = tempfile::tempdir().expect("create the shim directory");
    install_snapshot_gh(shim.path(), &pulls, &[]);
    install_jj_refusing_the_landed_read(shim.path());
    let rebase = || {
        release_command(&lab, &home, ReleaseOutput::Text, &["rebase"])
            .env("XDG_CACHE_HOME", shim.path().join("cache"))
            .env("PATH", path_with_gh_shim(shim.path()))
            .output()
            .expect("run knives release rebase")
    };

    // When: the bare rebase stages its move onto the merge commit and its
    // re-describe, and the drop of alpha fails before it writes.
    let output = rebase();

    // Then: the command exits with the failure and says it wrote nothing. No
    // commit it staged is visible, every bookmark and the ledger are as they
    // were, and it pushed nothing, so origin holds no edit ref it did not
    // hold. The report of the staged writes, held for a landing that never
    // came, prints nothing, the heading's line among it.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(3),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stderr.contains("planted: the landed read is refused"),
        "{stderr}"
    );
    assert!(
        stderr.contains("wrote nothing: no bookmark moved and no event was appended"),
        "{stderr}"
    );
    assert_eq!(
        Untouched::read(&lab, &home),
        before,
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(!stdout.contains("rebased onto"), "{stdout}");
    assert!(!stdout.contains("[Unreleased] holds"), "{stdout}");

    // When: the same rebase runs again, with jj answering that read.
    std::fs::remove_file(shim.path().join("jj")).expect("remove the jj shim");
    let rerun = rebase();

    // Then: it rebases, drops alpha, and one line names the file and the
    // heading, for the release the drop wrote.
    let stdout = String::from_utf8_lossy(&rerun.stdout);
    assert!(
        rerun.status.success(),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&rerun.stderr)
    );
    assert!(
        stdout.contains("dropped feat/alpha: landed upstream as #7"),
        "{stdout}"
    );
    assert_eq!(
        release_parents(&lab, release),
        vec![commit_at(&lab, "feat/beta")],
        "{stdout}"
    );
    assert_eq!(stdout.matches("[Unreleased] holds").count(), 1, "{stdout}");
    assert!(
        stdout.contains(
            "  CHANGELOG.md: [Unreleased] holds `### Added` twice; knives changed no line for \
             it; join them by hand before you push\n"
        ),
        "{stdout}"
    );
}

/// The lines of a `jj` shim that print `message` to stderr and exit 1 when
/// the file after a `--config-file` argument holds
/// `immutable_heads() | root()`: the read of which roots of a move that
/// rule holds.
fn refusing_the_immutable_roots_read(message: &str) -> String {
    format!(
        "next=0\nfor argument in \"$@\"; do\n  \
         if [ \"$next\" = 1 ]; then\n    \
         if grep -Fq 'immutable_heads() | root()' \"$argument\"; then\n      \
         echo '{message}' >&2; exit 1\n    fi\n    next=0\n  fi\n  \
         if [ \"$argument\" = --config-file ]; then next=1; fi\ndone\n"
    )
}

/// Put a `jj` in `shim`, ahead of the real one on `PATH`, that refuses the
/// read the move of a rebase makes before it moves anything: which of the
/// roots it moves `::(immutable_heads() | root())` holds. That read comes
/// after the write that sheds the release's stale bases and before the move.
/// Every other call reaches the real `jj`.
fn install_jj_refusing_the_move(shim: &std::path::Path) {
    let real = std::env::split_paths(&std::env::var_os("PATH").expect("PATH is set"))
        .map(|directory| directory.join("jj"))
        .find(|candidate| candidate.is_file())
        .expect("find jj on PATH");
    let jj = shim.join("jj");
    std::fs::write(
        &jj,
        format!(
            "#!/bin/sh\n{}exec '{}' \"$@\"\n",
            refusing_the_immutable_roots_read("planted: the move is refused"),
            real.display()
        ),
    )
    .expect("write the jj shim");
    let mut permissions = std::fs::metadata(&jj)
        .expect("read the jj shim's permissions")
        .permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    std::fs::set_permissions(&jj, permissions).expect("make the jj shim executable");
}

#[test]
fn a_rebase_whose_move_fails_after_its_shed_write_writes_nothing_and_its_rerun_names_a_heading_once()
 {
    // Given: a release whose first parent is the trunk, a stale base the
    // rebase sheds in a write of its own before it moves; beta, whose
    // changelog's one `[Unreleased]` section holds `### Added` twice; an
    // advanced upstream; and a `jj` that refuses the read the move makes
    // before it moves, which comes after the shed write.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch(
        "feat/beta",
        "CHANGELOG.md",
        "# Changelog\n\n## [Unreleased]\n\n### Added\n\n- Beta's addition.\n\n### Added\n\n\
         - An earlier addition.\n",
    );
    lab.octopus(release, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);
    lab.advance_upstream("upstream advance\n");
    let parents = release_parents(&lab, release);
    let before = Untouched::read(&lab, &home);
    let shim = tempfile::tempdir().expect("create the shim directory");
    install_jj_refusing_the_move(shim.path());

    // When: the rebase stages the shed of the trunk parent, and its move
    // fails before the re-describe.
    let output = release_command(
        &lab,
        &home,
        ReleaseOutput::Text,
        &["rebase", "main@upstream"],
    )
    .env("PATH", path_with_gh_shim(shim.path()))
    .output()
    .expect("run knives release rebase");

    // Then: the command exits with the failure and says it wrote nothing:
    // the shed write is no visible commit, the release keeps its three
    // parents, every bookmark and the ledger are as they were, origin holds
    // no edit ref it did not hold, and no line of the shed write's held
    // report prints, the heading's line among it.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(3),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stderr.contains("planted: the move is refused"), "{stderr}");
    assert!(
        stderr.contains("wrote nothing: no bookmark moved and no event was appended"),
        "{stderr}"
    );
    assert_eq!(
        Untouched::read(&lab, &home),
        before,
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert_eq!(release_parents(&lab, release), parents, "{stdout}");
    assert!(!stdout.contains("abandoned"), "{stdout}");
    assert!(!stdout.contains("[Unreleased] holds"), "{stdout}");

    // When: the same rebase runs again, with jj answering that read.
    let rerun = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: it sheds the trunk parent and moves the members, and one line
    // names the file and the heading, for the release it wrote.
    let stdout = String::from_utf8_lossy(&rerun.stdout);
    assert!(
        rerun.status.success(),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&rerun.stderr)
    );
    assert_eq!(
        release_parents(&lab, release),
        vec![commit_at(&lab, "feat/alpha"), commit_at(&lab, "feat/beta")],
        "{stdout}"
    );
    assert_eq!(stdout.matches("[Unreleased] holds").count(), 1, "{stdout}");
    assert!(
        stdout.contains(
            "  CHANGELOG.md: [Unreleased] holds `### Added` twice; knives changed no line for \
             it; join them by hand before you push\n"
        ),
        "{stdout}"
    );
}

/// Put a `jj` in `shim`, ahead of the real one on `PATH`, that refuses the
/// read of which roots of a move `::(immutable_heads() | root())` holds once
/// `marker` exists, and reaches the real `jj` for every other call. The
/// publish remote's hook makes `marker` as it takes the rebase's write: the
/// read the move makes before the push is answered, and the one its landing
/// makes after the push, under the fork's lock again, fails.
fn install_jj_refusing_the_read_after(shim: &std::path::Path, marker: &std::path::Path) {
    let jj = shim.join("jj");
    std::fs::write(
        &jj,
        format!(
            "#!/bin/sh\nif [ -e '{}' ]; then\n{}fi\nexec '{}' \"$@\"\n",
            marker.display(),
            refusing_the_immutable_roots_read("planted: the read after the push fails"),
            lab::on_path("jj").display()
        ),
    )
    .expect("write the jj shim");
    let mut permissions = std::fs::metadata(&jj)
        .expect("read the jj shim's permissions")
        .permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    std::fs::set_permissions(&jj, permissions).expect("make the jj shim executable");
}

#[test]
fn a_rebase_whose_check_after_its_push_fails_fails_with_that_error_and_names_the_pushed_write() {
    // Given: a recorded cut of alpha and beta, an advanced upstream, a
    // publish remote whose hook makes a marker as it takes a write, and a
    // `jj` that refuses the read the rebase's landing makes once that marker
    // exists: an error in the check after the push, which no change of the
    // fork explains.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = lab::home_after_first_cut(&lab);
    lab.advance_upstream("upstream advance\n");
    let marker = lab.temp_path().join("the-remote-took-the-write");
    let _hook = lab::take_knives_refs_after(
        &lab.temp_origin(),
        &format!("  touch '{}'", marker.display()),
    );
    let shim = tempfile::tempdir().expect("create the shim directory");
    install_jj_refusing_the_read_after(shim.path(), &marker);
    let before = Untouched::read(&lab, &home);
    assert_eq!(before.published_edits, "", "fixture: origin holds no edit");

    // When: the release is rebased onto the advanced upstream.
    let output = release_command(
        &lab,
        &home,
        ReleaseOutput::Text,
        &["rebase", "main@upstream"],
    )
    .env("PATH", path_with_gh_shim(shim.path()))
    .output()
    .expect("run knives release rebase");

    // Then: it fails with that error, told on stderr with its chain as
    // knives tells every error and exits with it (3), never as a changed
    // fork that the same command can run again. First it names the write
    // it pushed, which no event records, and says it moved no bookmark and
    // appended no event: every visible commit, bookmark and event is as it
    // was.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(3),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        marker.exists(),
        "the remote took no write: {stdout}\n{stderr}"
    );
    let failure = stderr
        .lines()
        .find(|line| line.starts_with("knives: "))
        .unwrap_or_else(|| panic!("no error line: {stdout}\n{stderr}"));
    assert!(
        failure.contains("planted: the read after the push fails"),
        "{stderr}"
    );
    let after = Untouched::read(&lab, &home);
    let written = after.published_edits.split_whitespace().nth(1).map_or_else(
        || panic!("origin holds no pushed edit: {stdout}\n{stderr}"),
        knives::ids::CommitId::new,
    );
    assert!(
        stdout.contains(&format!(
            "demo: rebase wrote nothing: it stopped on an error after {} was pushed to origin as \
             refs/knives/edits/{written}; this command moved no bookmark and appended no event, \
             and origin keeps refs/knives/edits/{written} as a write that no event records",
            written.short()
        )),
        "{stdout}"
    );
    for refusal in [
        "the fork changed",
        "a check gave another answer",
        "the same command can run again",
    ] {
        assert!(
            !stdout.contains(refusal) && !stderr.contains(refusal),
            "{refusal}\n{stdout}\n{stderr}"
        );
    }
    assert_eq!(
        (after.visible, after.bookmarks, after.events),
        (before.visible, before.bookmarks, before.events),
        "{stdout}"
    );
}

#[test]
fn a_rebase_whose_release_another_writer_rebases_onto_its_target_during_its_push_names_that_path() {
    let release = "release/2026-08-04";
    let runs: [&[&str]; 2] = [&[], &["--no-drop"]];
    for extra in runs {
        // Given: a recorded cut of alpha and beta, an advanced upstream, the
        // working copy on the trunk, off the members, and a publish remote
        // whose hook, before it takes the rebase's write, rebases the
        // release onto the advanced upstream, as another writer would: the
        // second pass then finds that the release already contains the
        // target, a path that no check names.
        let lab = Lab::new();
        lab.branch("feat/alpha", "alpha.txt", "alpha\n");
        lab.branch("feat/beta", "beta.txt", "beta\n");
        let (home, _consumer) = lab::home_after_first_cut(&lab);
        lab.advance_upstream("upstream advance\n");
        lab.jj_work(["new", "main@origin"]);
        let marker = lab.temp_path().join("hook-rebased-the-release");
        let _hook = lab::take_knives_refs_after(
            &lab.temp_origin(),
            &lab::jj_once_from_hook(
                lab.work_path(),
                &marker,
                &format!("rebase --ignore-immutable -b {release} -d main@upstream"),
            ),
        );
        let events = lab::ledger_entries(&home);

        // When: the release is rebased onto the advanced upstream.
        let args = [&["rebase", "main@upstream"][..], extra].concat();
        let output = knives_release(&lab, &home, &args);

        // Then: it exits 3 and writes nothing: no event is appended, the
        // write it pushed is no visible commit, and the release is the one
        // the other writer rebased onto the target. It names the path that
        // the change made it take, and points to no check's answer, since no
        // check gave one.
        let out = both(&output);
        assert_eq!(output.status.code(), Some(3), "{extra:?}: {out}");
        assert!(marker.exists(), "{extra:?}: the hook did not run: {out}");
        assert_eq!(lab::ledger_entries(&home), events, "{extra:?}: {out}");
        let pushed = Untouched::read(&lab, &home).published_edits;
        let written = pushed.split_whitespace().nth(1).map_or_else(
            || panic!("{extra:?}: origin holds no pushed edit: {out}"),
            knives::ids::CommitId::new,
        );
        assert!(!lab::is_visible(&lab, &written), "{extra:?}: {out}");
        assert!(
            Repo::open(&lab.work)
                .expect("open the work checkout")
                .is_ancestor(&commit_at(&lab, "main@upstream"), &commit_at(&lab, release))
                .expect("read ancestry"),
            "{extra:?}: {out}"
        );
        assert!(
            out.contains(&format!(
                "demo: rebase wrote nothing: the fork changed while {} was pushed to origin as \
                 refs/knives/edits/{written}: the first pass rebased {release} onto \
                 main@upstream, and now {release} already contains it; this command moved no \
                 bookmark and appended no event",
                written.short()
            )),
            "{extra:?}: {out}"
        );
        assert!(
            !out.contains("a check gave another answer"),
            "{extra:?}: {out}"
        );
    }
}

#[test]
fn a_rebase_that_refuses_a_child_made_during_its_push_leaves_no_keep_ref_of_its_preview() {
    // The landing merges the stage on the head and rebases what rests on
    // the commits it moves, then refuses a new descendant of a commit the
    // rebase hides, and drops that merge. Through the repository's own store
    // the tentative copy of the new child stayed there under a
    // `refs/jj/keep/` ref (INFRA-10245).
    // Given: a recorded cut of alpha and beta, an advanced upstream, and a
    // publish remote whose hook, before it takes the rebase's write, makes
    // an anonymous child of alpha, as another writer would.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = lab::home_after_first_cut(&lab);
    lab.advance_upstream("upstream advance\n");
    lab.jj_work(["new", "main@origin"]);
    let alpha = commit_at(&lab, "feat/alpha");
    let marker = lab.temp_path().join("hook-made-a-child");
    let _hook = lab::take_knives_refs_after(
        &lab.temp_origin(),
        &lab::jj_once_from_hook(
            lab.work_path(),
            &marker,
            &format!("new --no-edit {} -m concurrent-child", alpha.as_str()),
        ),
    );

    // When: the release is rebased onto the advanced upstream.
    let output = knives_release(&lab, &home, &["rebase", "main@upstream", "--no-drop"]);

    // Then: the hook ran, the rebase refused, and no keep ref names a copy
    // of the new child that nothing holds. The stage's own writes stay, as
    // a refused write's do: the write it published, and the draft of the
    // release its move rebased before the write rewrote its message.
    let out = both(&output);
    assert!(marker.exists(), "the hook did not run: {out}");
    assert_eq!(output.status.code(), Some(3), "{out}");
    let copies: Vec<(String, String)> = lab::keep_refs_of_dropped_commits(&lab.work)
        .into_iter()
        .filter(|(_, subject)| subject == "concurrent-child")
        .collect();
    assert_eq!(
        copies,
        Vec::<(String, String)>::new(),
        "keep refs of dropped copies of the new child: {out}"
    );
}

/// A release of alpha and beta whose first parent is the trunk, a stale base
/// the rebase sheds in a write of its own before it moves, its message a
/// block naming all three parents; an advanced upstream; and a rule a person
/// stated that pins alpha, so the move refuses, which comes after the shed
/// write. Then `knives release rebase main@upstream`. Returns the lab, the
/// release before the rebase, the trunk parent's line and the rebase's
/// output.
fn shed_then_a_refused_move(
    release: &str,
) -> (Lab, knives::ids::CommitId, String, std::process::Output) {
    let (lab, before, trunk_line, output, _) = shed_then_a_refused_move_untouched(release);
    (lab, before, trunk_line, output)
}

/// [`shed_then_a_refused_move`], with what the rebase left as it found it
/// ([`Untouched`]), read before it and after it.
fn shed_then_a_refused_move_untouched(
    release: &str,
) -> (
    Lab,
    knives::ids::CommitId,
    String,
    std::process::Output,
    (Untouched, Untouched),
) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let (trunk, alpha, beta) = (
        commit_at(&lab, "main@origin"),
        commit_at(&lab, "feat/alpha"),
        commit_at(&lab, "feat/beta"),
    );
    assert_eq!(
        release_parents(&lab, release),
        [trunk.clone(), alpha.clone(), beta.clone()]
    );
    let trunk_line = format!("parent {trunk} from main@origin");
    lab.jj_work([
        "describe",
        "-r",
        release,
        "-m",
        &format!(
            "release: {release}\n\n{trunk_line}\nparent {alpha} from feat/alpha\nparent {beta} \
             from feat/beta"
        ),
    ]);
    let (home, _consumer) = release_test_home(&lab);
    lab.advance_upstream("upstream advance\n");
    lab.jj_work([
        "config",
        "set",
        "--repo",
        "revset-aliases.\"immutable_heads()\"",
        &format!(
            "{{ definition = {}, doc = \"alpha must not move\" }}",
            toml::Value::String(
                "builtin_immutable_heads() | bookmarks(exact:\"feat/alpha\")".to_owned()
            )
        ),
    ]);
    let before = commit_at(&lab, release);
    let untouched = Untouched::read(&lab, &home);
    let output = knives_release(&lab, &home, &["rebase", "main@upstream"]);
    let after = Untouched::read(&lab, &home);
    (lab, before, trunk_line, output, (untouched, after))
}

/// The message and the parents of the commit `release` names, printed with
/// `output`, the command that wrote it, for an assertion's message.
fn message_and_parents(
    lab: &Lab,
    release: &str,
    output: &std::process::Output,
) -> (String, Vec<knives::ids::CommitId>) {
    let (message, parents) = print_parent_lines(lab, release);
    println!(
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (message, parents)
}

#[test]
fn a_rebase_whose_move_is_refused_after_its_shed_write_leaves_the_release_and_its_true_block() {
    // Given/When: the rebase stages the shed of the trunk parent, and the
    // rule refuses its move.
    let release = "release/2026-08-04";
    let (lab, before, trunk_line, output, (untouched, after)) =
        shed_then_a_refused_move_untouched(release);
    let (message, parents) = message_and_parents(&lab, release, &output);
    let (alpha, beta) = (commit_at(&lab, "feat/alpha"), commit_at(&lab, "feat/beta"));

    // Then: the command fails naming the pinned member and says it wrote
    // nothing. The shed write is no visible commit, every bookmark and the
    // ledger are as they were, and origin holds no edit ref it did not hold:
    // the release is still the commit it was, on the trunk, alpha and beta,
    // with its block of all three parents, true of them. No line of the shed
    // write's held report prints.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stderr}");
    assert!(
        stderr.contains(&format!("Commit {} is immutable", alpha.short())),
        "the rule refused the move: {stderr}"
    );
    assert!(
        stderr.contains("wrote nothing: no bookmark moved and no event was appended"),
        "{stderr}"
    );
    assert_eq!(after, untouched, "stdout: {stdout}\nstderr: {stderr}");
    assert_eq!(commit_at(&lab, release), before);
    assert_eq!(parents, [commit_at(&lab, "main@origin"), alpha, beta]);
    assert!(
        knives::commands::release::read_parent_block(&message, &parents).is_true(),
        "{message}"
    );
    assert!(message.contains(&trunk_line), "{message}");
    assert!(
        !message.contains("shed 1 stale base parent(s)"),
        "{message}"
    );
    assert!(!stdout.contains("abandoned"), "{stdout}");
}

#[test]
fn every_writer_leaves_a_true_parent_block() {
    // The release `writer` left, read against its parents
    // ([`knives::commands::release::read_parent_block`]), after `output`
    // exited `exit`.
    fn assert_true_block(
        lab: &Lab,
        (release, writer): (&str, &str),
        output: &std::process::Output,
        exit: i32,
    ) {
        let (message, parents) = message_and_parents(lab, release, output);
        assert_eq!(output.status.code(), Some(exit), "{writer}");
        let read = knives::commands::release::read_parent_block(&message, &parents);
        assert!(
            read.is_true() && !parents.is_empty(),
            "{writer}: {read:?}\n{message}"
        );
    }
    let release = "release/2026-08-04";

    // Given: alpha and beta.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);

    // When/Then: a cut.
    let output = knives_release(&lab, &home, &["cut", release]);
    assert_true_block(&lab, (release, "cut"), &output, 0);

    // When/Then: an include, a drop and an advance.
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let output = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert_true_block(&lab, (release, "include"), &output, 0);
    let output = knives_release(
        &lab,
        &home,
        &["drop", "feat/beta", "--why", "not this time"],
    );
    assert_true_block(&lab, (release, "drop"), &output, 0);
    extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha\nmore\n");
    let output = knives_release(&lab, &home, &["advance", "feat/alpha"]);
    assert_true_block(&lab, (release, "advance"), &output, 0);

    // When/Then: a rebase onto an advanced upstream, whose last step
    // describes the release it moved.
    lab.advance_upstream("upstream advance\n");
    let output = knives_release(&lab, &home, &["rebase", "main@upstream"]);
    assert_true_block(&lab, (release, "rebase's last step"), &output, 0);

    // When/Then: a bare rebase onto gamma's merged pull request, which drops
    // gamma in its write of the kept members.
    lab.publish_pull("feat/gamma", 7);
    lab.merge_pull_with_merge_commit(7);
    let merged_at = commit_at(&lab, "main@upstream");
    let pulls = format!(
        "[{},{}]",
        pull_record(7, "MERGED", "feat/gamma", Some(merged_at.as_str())),
        pull_record(8, "OPEN", "feat/alpha", None)
    );
    let output = knives_release_with_forge(&lab, &home, &pulls, &["rebase"]);
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("dropped feat/gamma: landed upstream as #7"),
        "the landed drop wrote the release"
    );
    assert_true_block(&lab, (release, "rebase's landed drop"), &output, 0);

    // When/Then: the shed write, left as the release by a move jj refused.
    let (lab, _before, _trunk_line, output) = shed_then_a_refused_move(release);
    assert_true_block(&lab, (release, "the shed write"), &output, 3);
}

/// Every event the fork's ledger records about `name`, oldest first.
fn events_about(home: &tempfile::TempDir, name: &str) -> Vec<knives::ledger::Entry> {
    knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read the ledger")
        .entries
        .into_iter()
        .filter(|entry| {
            entry.kind == knives::ledger::Kind::Event && entry.subject.as_deref() == Some(name)
        })
        .collect()
}

#[test]
fn a_landed_drop_after_a_rebase_keeps_the_mark_of_an_unchecked_release() {
    // Given: alpha, beta and gamma cut, beta and gamma both writing
    // shared.txt; then the ledger removed, so the name has no recorded write,
    // and the conflict resolved by hand; then alpha merged upstream by a merge
    // commit.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "shared.txt", "beta\n");
    lab.branch("feat/gamma", "shared.txt", "gamma\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", release]);
    assert!(
        String::from_utf8_lossy(&cut.stdout).contains(&format!("cut {release} as")),
        "{cut:?}"
    );
    std::fs::remove_dir_all(home.path().join("ledger").join("demo")).expect("remove the ledger");
    lab.jj_work(["edit", release]);
    std::fs::write(lab.work.join("shared.txt"), "merged\n").expect("resolve by hand");
    lab.jj_work(["new", "main@origin"]);
    lab.publish_pull("feat/alpha", 7);
    lab.merge_pull_with_merge_commit(7);
    let merged_at = commit_at(&lab, "main@upstream");
    let pulls = format!(
        "[{}]",
        pull_record(7, "MERGED", "feat/alpha", Some(merged_at.as_str()))
    );

    // When: the bare rebase lands on the merge commit, then drops alpha.
    let output = knives_release_with_forge(&lab, &home, &pulls, &["rebase"]);

    // Then: the rebase and the drop each wrote an event of the release, and
    // both carry the mark of the release in hand nothing checked: the drop
    // is from the rebase's write.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "rebase failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("dropped feat/alpha: landed upstream as #7"),
        "missing drop report: {stdout}"
    );
    let events = events_about(&home, release);
    let texts: Vec<&str> = events.iter().map(|event| event.text.as_str()).collect();
    let [rebased, dropped] = texts.as_slice() else {
        panic!("expected the rebase's event and the drop's: {texts:?}");
    };
    assert!(rebased.contains(": rebased onto "), "{rebased}");
    assert!(
        dropped.contains(": dropped feat/alpha: landed upstream as #7;"),
        "{dropped}"
    );
    for text in [rebased, dropped] {
        assert!(text.ends_with("; unchecked: no record"), "{text}");
    }

    // When: the release is cut under a new name.
    let next = "release/2026-08-05";
    let cut = knives_release(&lab, &home, &["cut", next]);

    // Then: the cut reads the release in hand as unchecked, never as a
    // recorded write whose divergence it carries forward.
    let out = String::from_utf8_lossy(&cut.stdout);
    assert!(
        out.contains(&format!("cut {next} as")),
        "{out}\n{}",
        String::from_utf8_lossy(&cut.stderr)
    );
    let unchecked_row = "diverges where the unrecorded in-hand release already does; record it \
                         with `knives release adopt` and cut again";
    for member in ["feat/beta", "feat/gamma"] {
        let row =
            |line: &str| line.starts_with(&format!("  {member}")) && line.ends_with(unchecked_row);
        assert!(out.lines().any(row), "{member}: {out}");
    }
    assert!(!out.contains("(a recorded write)"), "{out}");
    let marked = events_about(&home, next)
        .last()
        .is_some_and(|event| event.text.ends_with("; unchecked: no record"));
    assert!(marked, "{:?}", events_about(&home, next));
}

#[test]
fn no_drop_keeps_a_landed_member_as_a_parent() {
    // Given: the same landed alpha, and the caller asking to keep it.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);
    lab.publish_pull("feat/alpha", 7);
    lab.merge_pull_with_merge_commit(7);
    let merged_at = commit_at(&lab, "main@upstream");
    let alpha = commit_at(&lab, "feat/alpha");
    let pulls = format!(
        "[{}]",
        pull_record(7, "MERGED", "feat/alpha", Some(merged_at.as_str()))
    );

    // When: the bare rebase runs with --no-drop.
    let output = knives_release_with_forge(&lab, &home, &pulls, &["rebase", "--no-drop"]);

    // Then: the landed member stays a parent and nothing reports a drop.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "rebase failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!stdout.contains("dropped feat/alpha"), "{stdout}");
    assert!(
        release_parents(&lab, release).contains(&alpha),
        "--no-drop must keep the landed member"
    );
}

#[test]
fn a_bare_rebase_drops_a_member_landed_by_squash() {
    // Given: alpha squash-merged, so its commits replay empty onto the target
    // without the tip ever entering the trunk's history.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);
    lab.publish_pull("feat/alpha", 7);
    lab.squash_merge_pull(7, None);
    let merged_at = commit_at(&lab, "main@upstream");
    let pulls = format!(
        "[{}]",
        pull_record(7, "MERGED", "feat/alpha", Some(merged_at.as_str()))
    );

    // When: the bare rebase lands on the squash commit.
    let output = knives_release_with_forge(&lab, &home, &pulls, &["rebase"]);

    // Then: alpha is dropped and beta's rewritten tip is the only parent.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "rebase failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("dropped feat/alpha: landed upstream as #7"),
        "missing drop report: {stdout}"
    );
    assert_eq!(
        release_parents(&lab, release),
        vec![commit_at(&lab, "feat/beta")],
        "the squash-landed member must be dropped"
    );
}

#[test]
fn a_bare_rebase_keeps_a_landed_branch_that_carries_work_past_its_pull() {
    // Given: alpha's pull request holds only its first commit, the branch has a
    // second commit past it, and the release carries the extended tip. The pull
    // then squash-merges, so the branch still holds work the trunk lacks.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.publish_pull("feat/alpha", 7);
    extend_branch(&lab, "feat/alpha", "alpha-more.txt", "work past the pull\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);
    lab.squash_merge_pull(7, None);
    let merged_at = commit_at(&lab, "main@upstream");
    let pulls = format!(
        "[{}]",
        pull_record(7, "MERGED", "feat/alpha", Some(merged_at.as_str()))
    );

    // When: the bare rebase lands on the squash commit.
    let output = knives_release_with_forge(&lab, &home, &pulls, &["rebase"]);

    // Then: alpha is kept, with the reason stated, and both members remain.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "rebase failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("kept feat/alpha: it carries work past #7"),
        "missing keep report: {stdout}"
    );
    assert!(!stdout.contains("dropped feat/alpha"), "{stdout}");
    assert_eq!(
        release_parents(&lab, release).len(),
        2,
        "both members must remain parents"
    );
}

#[test]
fn a_rebase_refuses_a_composition_whose_every_member_landed() {
    // Given: a single-member release whose only branch merged upstream. jj
    // would re-parent the release straight onto the destination, leaving the
    // trunk as its only parent — and the base is never a parent.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", release]);
    assert!(cut.status.success(), "{cut:?}");
    lab.publish_pull("feat/alpha", 7);
    lab.merge_pull_with_merge_commit(7);
    let before = commit_at(&lab, release);

    // When: the rebase is pointed past the landing, explicitly.
    let output = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: it refuses rather than making the trunk a parent, and moves nothing.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(3),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains(
            "every member of release/2026-08-04 has landed in main@upstream; rebasing would \
             make the trunk the only parent, so nothing moved \u{2014} reap the release or \
             include new work"
        ),
        "missing fully-landed refusal: {stdout}"
    );
    assert_eq!(before, commit_at(&lab, release), "the release moved anyway");
}

#[test]
fn a_release_already_at_its_target_still_drops_landed_members() {
    // Given: both members squash-merged and the release already rebased onto
    // their covering commit with --no-drop, so it carries two landed members
    // as empty replayed chains.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);
    lab.publish_pull("feat/alpha", 7);
    lab.squash_merge_pull(7, None);
    let first_merge = commit_at(&lab, "main@upstream");
    lab.publish_pull("feat/beta", 8);
    lab.squash_merge_pull(8, None);
    let second_merge = commit_at(&lab, "main@upstream");
    let pulls = format!(
        "[{},{}]",
        pull_record(7, "MERGED", "feat/alpha", Some(first_merge.as_str())),
        pull_record(8, "MERGED", "feat/beta", Some(second_merge.as_str()))
    );
    let kept = knives_release_with_forge(&lab, &home, &pulls, &["rebase", "--no-drop"]);
    assert!(kept.status.success(), "{kept:?}");

    // When: the bare rebase finds the release already contains the target.
    let output = knives_release_with_forge(&lab, &home, &pulls, &["rebase"]);

    // Then: nothing moves, and dropping every landed member is refused because
    // it would leave the release without a parent.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(3),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("already contains"),
        "missing already-contains skip: {stdout}"
    );
    assert!(
        stdout.contains(
            "every member of release/2026-08-04 landed; dropping them all would leave it \
             without a parent, so nothing was dropped"
        ),
        "missing parentless-drop refusal: {stdout}"
    );
    assert_eq!(
        release_parents(&lab, release).len(),
        2,
        "a refused drop must leave the parents alone"
    );
}

#[test]
fn a_drop_alone_whose_landed_branch_another_writer_deletes_during_its_push_names_that_path() {
    // Given: alpha merged upstream by a merge commit and beta still open; the
    // release rebased onto the merge commit with --no-drop, so a bare rebase
    // finds that it already contains its target and drops alpha alone; the
    // working copy on the trunk, off the release; and a publish remote whose
    // hook, before it takes the drop's write, deletes alpha's bookmark, as a
    // cleanup of a landed branch would: the drop's second pass then finds no
    // landed member to drop, which no check says.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);
    lab.publish_pull("feat/alpha", 7);
    lab.merge_pull_with_merge_commit(7);
    let merged_at = commit_at(&lab, "main@upstream");
    let pulls = format!(
        "[{},{}]",
        pull_record(7, "MERGED", "feat/alpha", Some(merged_at.as_str())),
        pull_record(8, "OPEN", "feat/beta", None)
    );
    let kept = knives_release_with_forge(&lab, &home, &pulls, &["rebase", "--no-drop"]);
    assert!(kept.status.success(), "fixture: {}", both(&kept));
    lab.jj_work(["new", "main@origin"]);
    let marker = lab.temp_path().join("hook-deleted-the-landed-branch");
    let _hook = lab::take_knives_refs_after(
        &lab.temp_origin(),
        &lab::jj_once_from_hook(lab.work_path(), &marker, "bookmark delete feat/alpha"),
    );
    let before = Untouched::read(&lab, &home);

    // When: the bare rebase runs again.
    let output = knives_release_with_forge(&lab, &home, &pulls, &["rebase"]);

    // Then: it exits 3 and writes nothing: every visible commit and event is
    // as it was, and every bookmark but the one the other writer deleted, so
    // the drop's write that it pushed is no visible commit. It names the path
    // that the change made it take, and points to no check's answer, since
    // no check gave one.
    let out = both(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(marker.exists(), "the hook deleted no bookmark: {out}");
    let after = Untouched::read(&lab, &home);
    let written = after
        .published_edits
        .lines()
        .find(|line| !before.published_edits.contains(line))
        .and_then(|line| line.split_whitespace().nth(1))
        .map_or_else(
            || panic!("origin holds no edit the drop pushed: {out}"),
            knives::ids::CommitId::new,
        );
    let alpha = knives::ids::BookmarkRef::Local(knives::ids::BranchName::new("feat/alpha"));
    let others: Vec<_> = before
        .bookmarks
        .iter()
        .filter(|(reference, _)| *reference != alpha)
        .cloned()
        .collect();
    assert_eq!(after.bookmarks, others, "{out}");
    assert_eq!(
        (after.visible, after.events),
        (before.visible, before.events),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "demo: rebase wrote nothing: the fork changed while {} was pushed to origin as \
             refs/knives/edits/{written}: the first pass dropped landed members from {release}, \
             and now it finds none to drop; this command moved no bookmark and appended no event",
            written.short()
        )),
        "{out}"
    );
    assert!(!out.contains("a check gave another answer"), "{out}");
}

#[test]
fn a_drop_alone_whose_release_another_writer_restores_to_its_cut_during_its_push_names_that_path() {
    // Given: a recorded cut of alpha and beta; alpha merged upstream by a
    // merge commit and beta still open; the release rebased onto the merge
    // commit with --no-drop, which moves beta onto it, so a bare rebase
    // finds that it already contains its target and drops alpha alone; the
    // working copy on the trunk, off the release; and a publish remote whose
    // hook, before it takes the drop's write, puts beta and the release back
    // on their commits of the cut, as an undo of that rebase would. The cut
    // is a recorded write, which the gate of the release in hand accepts,
    // and it does not contain the target: the drop's second pass then
    // reaches the rebase's move, a path that no check names.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = lab::home_after_first_cut(&lab);
    let (cut, beta) = (commit_at(&lab, release), commit_at(&lab, "feat/beta"));
    lab.publish_pull("feat/alpha", 7);
    lab.merge_pull_with_merge_commit(7);
    let merged_at = commit_at(&lab, "main@upstream");
    let pulls = format!(
        "[{},{}]",
        pull_record(7, "MERGED", "feat/alpha", Some(merged_at.as_str())),
        pull_record(8, "OPEN", "feat/beta", None)
    );
    let kept = knives_release_with_forge(&lab, &home, &pulls, &["rebase", "--no-drop"]);
    assert!(kept.status.success(), "fixture: {}", both(&kept));
    lab.jj_work(["new", "main@origin"]);
    let beta_marker = lab.temp_path().join("hook-restored-beta");
    let release_marker = lab.temp_path().join("hook-restored-the-release");
    let restore_beta = lab::jj_once_from_hook(
        lab.work_path(),
        &beta_marker,
        &format!("bookmark set feat/beta -r {beta} --allow-backwards"),
    );
    let restore_release = lab::jj_once_from_hook(
        lab.work_path(),
        &release_marker,
        &format!("bookmark set {release} -r {cut} --allow-backwards"),
    );
    let _hook = lab::take_knives_refs_after(
        &lab.temp_origin(),
        &format!("{restore_beta}\n{restore_release}"),
    );
    let before = Untouched::read(&lab, &home);

    // When: the bare rebase runs again.
    let output = knives_release_with_forge(&lab, &home, &pulls, &["rebase"]);

    // Then: it exits 3 and writes nothing: every event is as it was, and so
    // is every bookmark but beta and the release, which are where the other
    // writer put them; the visible commits are those visible before and the
    // two the other writer put back, so the drop's write that it pushed is
    // no visible commit. It names the path that the change made it take,
    // and names no check's answer as changed, since no check gave one:
    // neither the target nor its publish remote's commit changed.
    let out = both(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        beta_marker.exists() && release_marker.exists(),
        "the hook restored nothing: {out}"
    );
    let after = Untouched::read(&lab, &home);
    let written = after
        .published_edits
        .lines()
        .find(|line| !before.published_edits.contains(line))
        .and_then(|line| line.split_whitespace().nth(1))
        .map_or_else(
            || panic!("origin holds no edit the drop pushed: {out}"),
            knives::ids::CommitId::new,
        );
    assert_eq!(after.events, before.events, "{out}");
    let bookmarks: Vec<_> = before
        .bookmarks
        .iter()
        .map(|(reference, commit)| match reference.branch().as_str() {
            "feat/beta" => (reference.clone(), beta.clone()),
            name if name == release => (reference.clone(), cut.clone()),
            _ => (reference.clone(), commit.clone()),
        })
        .collect();
    assert_eq!(after.bookmarks, bookmarks, "{out}");
    let visible: std::collections::BTreeSet<_> =
        before.visible.iter().chain([&cut, &beta]).collect();
    let now: std::collections::BTreeSet<_> = after.visible.iter().collect();
    assert_eq!(now, visible, "{out}");
    assert!(
        out.contains(&format!(
            "demo: rebase wrote nothing: the fork changed while {} was pushed to origin as \
             refs/knives/edits/{written}: the first pass dropped landed members from {release}, \
             which already contained {}, and now {release} does not contain it; this command \
             moved no bookmark and appended no event",
            written.short(),
            merged_at.short()
        )),
        "{out}"
    );
    // The driver names each changed answer as `<label> changed;`.
    for named in [
        " changed;",
        "the target changed",
        "its publish remote's commit changed",
    ] {
        assert!(!out.contains(named), "{named}\n{out}");
    }
    assert!(!out.contains("a check gave another answer"), "{out}");
}

/// A home whose registry names `integration` the fixed release branch, with
/// no local consumer.
fn fixed_home(lab: &Lab) -> tempfile::TempDir {
    let (home, _consumer) = release_test_home(lab);
    std::fs::remove_file(home.path().join("local-consumer")).expect("remove local consumer");
    let registry = home.path().join("repos.toml");
    let config = std::fs::read_to_string(&registry).expect("read registry");
    std::fs::write(
        &registry,
        format!("{config}release_branch = \"integration\"\n"),
    )
    .expect("configure fixed release branch");
    home
}

/// Both streams of a knives run, for an assertion's message.
fn both(output: &std::process::Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Push `integration` and fetch it back; its published commit.
fn publish(lab: &Lab) -> knives::ids::CommitId {
    lab.push_branch("integration");
    lab.fetch_work();
    let published = commit_at(lab, "integration@origin");
    assert_eq!(commit_at(lab, "integration"), published, "fixture: publish");
    published
}

/// A commit on `base` that writes `files`, its bookmark `name` created there
/// or moved there; the working copy off it. Its commit.
fn commit_files(
    lab: &Lab,
    name: &str,
    base: &str,
    files: &[(&str, &str)],
) -> knives::ids::CommitId {
    lab.jj_work(["new", "-r", base, "-m", name]);
    for (file, content) in files {
        std::fs::write(lab.work_path().join(file), content).expect("write file");
    }
    lab.jj_work(["bookmark", "set", name, "-r", "@", "--allow-backwards"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    commit_at(lab, name)
}

/// W0, a cut of `feat/alpha`, pushed and recorded; then P, published by hand
/// as two commits of one parent each on W0 (`fix-one.txt`, then
/// `fix-two.txt`) and tagged, and recorded with `cut --at P`: a recorded
/// release of plain commits, which merges no member. Returns the lab, its
/// home, P and
/// `c1`, P's first plain commit.
fn recorded_plain_commit_release() -> (
    Lab,
    tempfile::TempDir,
    knives::ids::CommitId,
    knives::ids::CommitId,
) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w0 = publish(&lab);
    let c1 = commit_files(&lab, "fix/one", w0.as_str(), &[("fix-one.txt", "one\n")]);
    let p = commit_files(&lab, "fix/two", "fix/one", &[("fix-two.txt", "two\n")]);
    lab.jj_work(["bookmark", "delete", "fix/one"]);
    lab.jj_work(["bookmark", "set", "integration", "-r", p.as_str()]);
    assert_eq!(publish(&lab), p, "fixture: P is the published commit");
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", p.as_str()]);
    let at_p = knives_release(&lab, &home, &["cut", "--at", p.as_str()]);
    assert_ne!(at_p.status.code(), Some(3), "fixture: {}", both(&at_p));
    (lab, home, p, c1)
}

#[test]
fn a_rebase_cleanup_over_a_recorded_release_of_plain_commits_takes_no_plain_commit_as_landed() {
    // Given: [`recorded_plain_commit_release`]; then `fix/one` set again at
    // `c1`, P's first plain commit, published as pull request #7, and
    // upstream's trunk fast-forwarded to it, so the forge reports #7 merged
    // by `c1`: the bare rebase's target is `c1`, which P already holds.
    let (lab, home, p, c1) = recorded_plain_commit_release();
    lab.jj_work(["bookmark", "set", "fix/one", "-r", c1.as_str()]);
    lab.publish_pull("fix/one", 7);
    lab.fast_forward_pull(7);
    assert_eq!(
        commit_at(&lab, "main@upstream"),
        c1,
        "fixture: the trunk is at c1"
    );
    let pulls = format!(
        "[{}]",
        pull_record(7, "MERGED", "fix/one", Some(c1.as_str()))
    );
    let before = events_about(&home, "integration").len();

    // When: the bare rebase runs, finds P already holds its target, and
    // runs the landed-member cleanup.
    let rebase = knives_release_with_forge(&lab, &home, &pulls, &["rebase"]);
    let out = both(&rebase);

    // Then: it takes `c1` as no landed member, since P merges no member: it
    // drops nothing and refuses nothing, names no `fix/one`, writes no
    // event, and leaves `integration` at P.
    assert!(
        out.contains(&format!("integration already contains {}", c1.short())),
        "the cleanup did not run: {out}"
    );
    assert!(rebase.status.success(), "{out}");
    assert!(!out.contains("landed"), "{out}");
    assert!(!out.contains("fix/one"), "{out}");
    assert_eq!(events_about(&home, "integration").len(), before, "{out}");
    assert_eq!(commit_at(&lab, "integration"), p, "{out}");
}

#[test]
fn a_release_already_containing_the_reference_by_ancestry_is_left_alone() {
    // Given: a release whose alpha parent merged the upstream advance, so the
    // seed trunk is reachable through alpha rather than a direct release parent.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let seed = Repo::open(&lab.work)
        .expect("open")
        .resolve_commit("main@upstream")
        .expect("seed tip");
    lab.advance_upstream("advance\n");
    lab.jj_work([
        "new",
        "feat/alpha",
        "main@upstream",
        "-m",
        "merge upstream into alpha",
    ]);
    lab.jj_work(["bookmark", "set", "feat/alpha", "-r", "@"]);
    lab.jj_work(["new"]);
    lab.jj_work(["new", "-r", "feat/alpha", "-r", "feat/beta", "-m", release]);
    lab.jj_work(["bookmark", "create", release, "-r", "@"]);
    lab.jj_work(["new"]);
    let (home, _consumer) = release_test_home(&lab);
    let before = Repo::open(&lab.work)
        .expect("open")
        .resolve_commit(release)
        .expect("release");

    // When: asked to include the seed, an ancestor of alpha's merged base.
    let output = knives_release(&lab, &home, &["rebase", seed.as_str()]);

    // Then: containment is recognized and the release does not move.
    assert!(output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("already contains"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let after = Repo::open(&lab.work)
        .expect("open")
        .resolve_commit(release)
        .expect("release");
    assert_eq!(
        before, after,
        "release moved for an already-contained commit"
    );
}

#[test]
fn a_release_contains_the_trunk_through_a_parents_history_not_as_a_direct_parent() {
    // Given: a member branch that merged the advanced upstream, and a release
    // whose direct parents are the seed trunk, that branch, and another branch.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.advance_upstream("advance\n");
    lab.jj_work([
        "new",
        "feat/alpha",
        "main@upstream",
        "-m",
        "merge upstream into alpha",
    ]);
    lab.jj_work(["bookmark", "set", "feat/alpha", "-r", "@"]);
    lab.jj_work(["new"]);
    lab.octopus(release, "feat/alpha", "feat/beta");

    // When/Then: the probe sees containment through ancestry.
    let repo = Repo::open(&lab.work).expect("open");
    assert_eq!(
        knives::commands::release::trunk_lag(&repo, Some(release), "main@upstream"),
        None,
        "trunk is contained through feat/alpha's merge; the probe must not report lag"
    );
}

#[test]
fn a_rebase_refuses_a_release_held_only_as_a_remote_ref() {
    // A rebase moves the release bookmark the same way an edit does, and it does
    // so after the duplicate has been made and described. With no local bookmark
    // to move, that leaves a described commit behind and fails on jj's bookmark
    // name parser instead of saying what is missing.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.push_branch("release/2026-08-04");
    lab.jj_work(["bookmark", "forget", "release/2026-08-04"]);
    lab.advance_upstream("upstream advance\n");
    let before = release_parents(&lab, "release/2026-08-04@origin");

    let output = knives_release(&lab, &home, &["rebase"]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    assert!(
        stdout.contains("jj bookmark track release/2026-08-04@origin"),
        "the refusal must say how to get a local bookmark to move: {stdout}"
    );
    assert_eq!(
        release_parents(&lab, "release/2026-08-04@origin"),
        before,
        "the remote-only release was rebased anyway"
    );
}

/// The tag a fork's earlier publication carries in these tests.
const OLD_RELEASE_TAG: &str = "v1.0.0-fork.20260803";

/// A fork whose previous publication is tagged — a release merge of the same
/// members, no longer an ancestor of the release in hand, its bookmark gone as
/// a reap leaves it — under the `immutable_heads()` rule `knives start` writes,
/// with upstream advanced past both. Returns the config home and the tagged
/// commit.
fn fork_with_an_old_tagged_release(lab: &Lab) -> (tempfile::TempDir, knives::ids::CommitId) {
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/2026-08-03", "feat/alpha", "feat/beta");
    lab.jj_work(["tag", "set", OLD_RELEASE_TAG, "-r", "release/2026-08-03"]);
    lab.jj_work(["bookmark", "forget", "release/2026-08-03"]);
    extend_branch(lab, "feat/beta", "beta.txt", "beta two\n");
    lab.octopus("release/2026-08-04", "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(lab);
    let started = knives_start(lab, &home, "feat/gamma");
    assert!(started.status.success(), "{started:?}");
    lab.advance_upstream("upstream advance\n");
    let tagged = commit_at(lab, OLD_RELEASE_TAG);
    assert!(
        Repo::open(&lab.work)
            .expect("open")
            .is_ancestor(&commit_at(lab, "feat/alpha"), &tagged)
            .expect("ancestry"),
        "the tagged release must sit on a member commit or the test proves nothing"
    );
    (home, tagged)
}

/// Visible commits other than `original` that carry its change id.
fn copies_of(lab: &Lab, original: &knives::ids::CommitId) -> Vec<String> {
    let change = lab.revision(&lab.work, original.as_str(), "change_id");
    lab.revision(
        &lab.work,
        &format!("change_id({change}) ~ {}", original.as_str()),
        "commit_id ++ \"\\n\"",
    )
    .lines()
    .map(ToOwned::to_owned)
    .collect()
}

#[test]
fn a_rebase_moves_members_beneath_an_old_tagged_release_and_abandons_its_stray_copy() {
    // Given: the members sit beneath the fork's own tagged publication. When
    // tags pinned ancestry, `jj rebase -b` refused: every member commit was
    // immutable through the tag.
    let lab = Lab::new();
    let (home, tagged) = fork_with_an_old_tagged_release(&lab);

    // When
    let output = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: the members moved onto upstream, the tagged original keeps its
    // commit id and tag, and the untagged copy the rebase made of it is gone
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let upstream = commit_at(&lab, "main@upstream");
    assert!(
        Repo::open(&lab.work)
            .expect("open")
            .is_ancestor(&upstream, &commit_at(&lab, "feat/alpha"))
            .expect("ancestry"),
        "the members must now sit on upstream"
    );
    assert_eq!(commit_at(&lab, OLD_RELEASE_TAG), tagged, "the tag moved");
    assert_eq!(
        copies_of(&lab, &tagged),
        Vec::<String>::new(),
        "the stray copy of the tagged release must be abandoned"
    );
    assert!(
        stdout.contains("abandoned") && stdout.contains(OLD_RELEASE_TAG),
        "the abandon must be reported: {stdout}"
    );
}

#[test]
fn a_rebase_keeps_and_reports_a_stray_copy_something_rests_on() {
    // Given: the checkout's working copy sitting on the old tagged release, as a
    // workspace left on a previous release tip is
    let lab = Lab::new();
    let (home, tagged) = fork_with_an_old_tagged_release(&lab);
    lab.jj_work(["new", OLD_RELEASE_TAG]);

    // When
    let output = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: the rebase went through, the copy the working copy now rests on is
    // kept, and the report names it and why
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(commit_at(&lab, OLD_RELEASE_TAG), tagged, "the tag moved");
    let copies = copies_of(&lab, &tagged);
    assert_eq!(copies.len(), 1, "exactly one copy, kept: {copies:?}");
    assert_eq!(
        lab.revision(&lab.work, "@-", "commit_id"),
        copies[0],
        "the working copy must still rest on the kept copy"
    );
    let short = &copies[0][..12];
    assert!(
        stdout.contains(&format!("kept {short}")) && stdout.contains("working copy of default"),
        "the kept copy and why must be reported: {stdout}"
    );
}

#[test]
fn a_rebase_abandons_stray_copies_of_tagged_commits_stacked_on_each_other() {
    // Given: a retention tag on a commit built on the old tagged release, the
    // shape oh-my-pi's keep/* tags take, with nothing else resting on either
    let lab = Lab::new();
    let (home, tagged) = fork_with_an_old_tagged_release(&lab);
    lab.jj_work(["new", OLD_RELEASE_TAG, "-m", "kept fix"]);
    std::fs::write(lab.work.join("fix.txt"), "fix\n").expect("write fix");
    lab.jj_work(["tag", "set", "keep/fix/x", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    let kept_fix = commit_at(&lab, "keep/fix/x");

    // When
    let output = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: both copies go, the lower one included, and both tags stay put
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(commit_at(&lab, OLD_RELEASE_TAG), tagged, "the tag moved");
    assert_eq!(commit_at(&lab, "keep/fix/x"), kept_fix, "the tag moved");
    assert_eq!(
        copies_of(&lab, &tagged),
        Vec::<String>::new(),
        "a copy whose only descendant is another abandoned copy must go too: {stdout}"
    );
    assert_eq!(copies_of(&lab, &kept_fix), Vec::<String>::new(), "{stdout}");
    assert!(
        !stdout.contains("kept"),
        "nothing rests on either: {stdout}"
    );
}

#[test]
fn a_rebase_keeps_a_stray_copy_a_bookmark_points_at() {
    // Given: a bookmark somebody left on the old tagged release
    let lab = Lab::new();
    let (home, tagged) = fork_with_an_old_tagged_release(&lab);
    lab.jj_work([
        "bookmark",
        "create",
        "old-release-backup",
        "-r",
        OLD_RELEASE_TAG,
    ]);

    // When
    let output = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: the bookmark followed the rewrite, so its copy stays and is named
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "stdout: {stdout}");
    let copies = copies_of(&lab, &tagged);
    assert_eq!(
        copies,
        vec![commit_at(&lab, "old-release-backup").as_str().to_owned()],
        "the bookmarked copy must be kept"
    );
    assert!(
        stdout.contains(&format!("kept {}", &copies[0][..12]))
            && stdout.contains("bookmark old-release-backup points at it"),
        "the kept copy and why must be reported: {stdout}"
    );
}

#[test]
fn a_rebase_keeps_a_stray_copy_that_is_a_working_copy() {
    // Given: the checkout editing the old tagged release itself, as a working
    // copy left there before the fork's rule pinned its tags is
    let lab = Lab::new();
    let (home, tagged) = fork_with_an_old_tagged_release(&lab);
    lab.jj_work(["edit", "--ignore-immutable", OLD_RELEASE_TAG]);

    // When
    let output = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: the working copy followed the rewrite onto the copy, which stays
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "stdout: {stdout}");
    let copies = copies_of(&lab, &tagged);
    assert_eq!(
        copies,
        vec![lab.revision(&lab.work, "@", "commit_id")],
        "the checked-out copy must be kept"
    );
    assert!(
        stdout.contains(&format!("kept {}", &copies[0][..12]))
            && stdout.contains("it is the working copy of default"),
        "the kept copy and why must be reported: {stdout}"
    );
}

#[test]
fn after_start_a_hand_restore_into_a_published_release_is_refused() {
    // Given: a fork whose earlier publication is tagged, under the rule
    // `knives start` writes.
    let lab = Lab::new();
    let (_home, tagged) = fork_with_an_old_tagged_release(&lab);

    // When: a hand `jj restore --into` the published release, as a script ran
    // one on a published release and five owners then built on the rewrite.
    let output = std::process::Command::new("jj")
        .args(["restore", "--from", "feat/alpha", "--into", OLD_RELEASE_TAG])
        .current_dir(&lab.work)
        .env("JJ_USER", "Knives Lab")
        .env("JJ_EMAIL", "knives-lab@example.test")
        .output()
        .expect("run jj");

    // Then: jj refuses it as immutable, and the tag still names the published
    // commit with no rewritten copy beside it.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && stderr.contains("immutable"),
        "the restore must be refused as immutable: {stderr}"
    );
    assert_eq!(commit_at(&lab, OLD_RELEASE_TAG), tagged, "the tag moved");
    assert_eq!(copies_of(&lab, &tagged), Vec::<String>::new());
}

#[test]
fn a_rebase_keeps_a_pin_a_person_added_to_the_rule() {
    // Given: the rule `knives start` wrote, which a person then made their
    // own (no knives doc) and widened to pin feat/alpha.
    let lab = Lab::new();
    let (home, _tagged) = fork_with_an_old_tagged_release(&lab);
    let written = knives::jj::repo_immutable_heads(&lab.work)
        .expect("read the rule")
        .expect("start wrote a rule");
    let rule = format!("{} | bookmarks(exact:\"feat/alpha\")", written.rule);
    lab.jj_work([
        "config",
        "set",
        "--repo",
        "revset-aliases.\"immutable_heads()\"",
        &format!(
            "{{ definition = {}, doc = \"alpha must not move\" }}",
            toml::Value::String(rule.clone())
        ),
    ]);
    let stated = knives::jj::repo_immutable_heads(&lab.work)
        .expect("read the rule")
        .expect("a rule");
    assert!(
        !stated.written_by_knives && stated.rule == rule,
        "{stated:?}"
    );
    let alpha = commit_at(&lab, "feat/alpha");

    // When
    let output = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: the rebase ran under the person's rule, which refused it, and
    // the pinned member did not move.
    assert!(
        !output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        commit_at(&lab, "feat/alpha"),
        alpha,
        "the pinned member moved"
    );
}

#[test]
fn a_release_branch_with_a_quote_yields_a_rule_jj_accepts() {
    // Given: a registry, read by the production reader, whose release branch
    // is a valid Git name holding a double quote.
    let branch = "integration\"quoted";
    let checked = std::process::Command::new("git")
        .args(["check-ref-format", "--branch", branch])
        .output()
        .expect("run git");
    assert!(
        checked.status.success(),
        "{branch} must be a valid Git branch"
    );
    let home = tempfile::tempdir().expect("config home");
    let config = home.path().join("repos.toml");
    std::fs::write(
        &config,
        format!(
            "[repos.demo]\nupstream = \"u\"\norigin = \"o\"\nrelease_branch = {}\n",
            toml::Value::String(branch.to_owned())
        ),
    )
    .expect("write the registry");
    let registry = knives::config::load(&config).expect("read the registry");
    let rule = registry.repos["demo"].immutable_heads();

    // When: the rule is stated in a checkout's jj config.
    let lab = Lab::new();
    knives::jj::set_repo_immutable_heads(&lab.work, &rule).expect("state the rule");

    // Then: jj reads it, and it names the branch whole.
    assert_eq!(
        lab.revision(&lab.work, "root()", "immutable"),
        "true",
        "jj must accept the rule: {rule}"
    );
    assert!(rule.contains(r#"exact:"integration\"quoted""#), "{rule}");
}

#[test]
fn the_rebase_rule_keeps_upstreams_tags_and_the_trunks_pinned() {
    // Given: a tag upstream published off its trunk, and destinations on each
    // trunk's tip; then both trunks advance past every tag. A rebase of the
    // tag onto its trunk's old tip moves only its own off-trunk commit, and a
    // rebase of a trunk onto its old tip moves only the new commit, which no
    // tag reaches: each can be refused by its own pin alone.
    let lab = Lab::new();
    lab.upstream_branch("maintenance", "maintenance.txt", "maintenance\n");
    lab.upstream_tag("upstream-maintenance-tag", "maintenance");
    lab.jj_work(["new", "main@upstream", "-m", "on upstream's trunk"]);
    lab.jj_work(["bookmark", "create", "on-upstream-trunk", "-r", "@"]);
    lab.jj_work(["new", "main@origin", "-m", "on origin's trunk"]);
    lab.jj_work(["bookmark", "create", "on-origin-trunk", "-r", "@"]);
    lab.advance_upstream("upstream advance\n");
    lab.advance_origin_branch("main", "origin advance\n");
    lab.jj_work(["git", "fetch", "--remote", "origin"]);
    let tag = commit_at(&lab, "upstream-maintenance-tag");
    assert_eq!(
        lab.revision(
            &lab.work,
            "remote_tags(remote=exact:\"upstream\") & upstream-maintenance-tag",
            "commit_id"
        ),
        tag.as_str(),
        "the tag must be one upstream's tags name, or the test proves nothing"
    );
    for (source, unrelated) in [
        (
            "upstream-maintenance-tag",
            "::main@upstream | ::main@origin",
        ),
        ("main@upstream", "::(tags() | remote_tags())"),
        ("main@origin", "::(tags() | remote_tags())"),
    ] {
        assert_eq!(
            lab.revision(&lab.work, &format!("{source} & ({unrelated})"), "commit_id"),
            "",
            "{source} must sit outside {unrelated}, or another pin refuses it instead"
        );
    }
    let rule = knives::config::RepoEntry::new("u", "o").rebase_immutable_heads();

    for (source, destination) in [
        ("upstream-maintenance-tag", "on-upstream-trunk"),
        ("main@upstream", "on-upstream-trunk"),
        ("main@origin", "on-origin-trunk"),
    ] {
        // When: the release rebase's move is pointed at it.
        let before = commit_at(&lab, source);
        let destination = commit_at(&lab, destination);
        let refused = knives::jj::Stage::new(&lab.work).rebase_branch_onto(
            (&before, &destination),
            (Some(&rule), "knives: move under the rebase rule"),
        );

        // Then: the rule the rebase runs under still refuses it.
        let error = refused.expect_err(source);
        assert!(error.to_string().contains("immutable"), "{source}: {error}");
        assert_eq!(commit_at(&lab, source), before, "{source} moved");
    }
}

#[test]
fn the_rebase_rule_pins_origins_trunk_by_name() {
    // Given: `trunk()` names upstream's trunk, as a checkout cloned from
    // upstream has it, and origin's trunk advanced past it with a commit no
    // tag reaches: only the pin on origin's trunk by name covers that commit.
    let lab = Lab::new();
    lab.jj_work(["new", "main@origin", "-m", "on origin's trunk"]);
    lab.jj_work(["bookmark", "create", "on-origin-trunk", "-r", "@"]);
    lab.advance_origin_branch("main", "origin advance\n");
    lab.jj_work(["git", "fetch", "--remote", "origin"]);
    lab.jj_work([
        "config",
        "set",
        "--repo",
        "revset-aliases.\"trunk()\"",
        "main@upstream",
    ]);
    assert_eq!(
        lab.revision(&lab.work, "trunk()", "commit_id"),
        commit_at(&lab, "main@upstream").as_str(),
        "trunk() must name upstream's trunk, or it pins origin's instead"
    );
    assert_eq!(
        lab.revision(
            &lab.work,
            "main@origin & ::(trunk() | tags() | remote_tags())",
            "commit_id"
        ),
        "",
        "origin's new trunk commit must sit outside every other pin"
    );
    let rule = knives::config::RepoEntry::new("u", "o").rebase_immutable_heads();
    let before = commit_at(&lab, "main@origin");

    // When: the release rebase's move is pointed at it.
    let refused = knives::jj::Stage::new(&lab.work).rebase_branch_onto(
        (&before, &commit_at(&lab, "on-origin-trunk")),
        (Some(&rule), "knives: move under the rebase rule"),
    );

    // Then: the rule the rebase runs under refuses it.
    let error = refused.expect_err("main@origin");
    assert!(error.to_string().contains("immutable"), "{error}");
    assert_eq!(commit_at(&lab, "main@origin"), before, "main@origin moved");
}

#[test]
fn a_pushed_release_cut_is_pinned_once_it_is_tagged() {
    // Given: a dated fork whose cut is pushed to origin and not tagged, under
    // the rule `knives start` writes.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/2026-08-03", "feat/alpha", "feat/beta");
    lab.push_branch("release/2026-08-03");
    let (home, _consumer) = release_test_home(&lab);
    let started = knives_start(&lab, &home, "feat/gamma");
    assert!(started.status.success(), "{started:?}");

    // Then: the rule does not pin a cut by its dated name, so the untagged
    // pushed cut is mutable; the tag the fork publishes it under pins it.
    let cut = "release/2026-08-03@origin";
    assert_eq!(lab.revision(&lab.work, cut, "immutable"), "false");
    lab.jj_work(["tag", "set", "v1.0.0-fork.20260803", "-r", cut]);
    assert_eq!(lab.revision(&lab.work, cut, "immutable"), "true");
}

#[test]
fn a_rebase_refuses_under_the_tag_pinning_rule_an_earlier_knives_start_wrote() {
    // Given: the fork's config still states a rule an earlier knives start
    // wrote, which pins every member beneath the tagged release
    let lab = Lab::new();
    let (home, tagged) = fork_with_an_old_tagged_release(&lab);
    let stale = "trunk() | tags() | remote_bookmarks(exact:\"main\", exact:\"upstream\") | remote_bookmarks(exact:\"main\", exact:\"origin\")";
    lab.jj_work([
        "config",
        "set",
        "--repo",
        "revset-aliases.\"immutable_heads()\"",
        &format!(
            "{{ definition = {}, doc = \"{}\" }}",
            toml::Value::String(stale.to_owned()),
            knives::jj::KNIVES_IMMUTABLE_HEADS_DOC
        ),
    ]);
    let release = commit_at(&lab, "release/2026-08-04");

    // When
    let output = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: it refuses before touching anything and names the refresh
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(3),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("knives start") && stdout.contains(stale),
        "the refusal must name the stale rule and the refresh: {stdout}"
    );
    assert_eq!(
        commit_at(&lab, "release/2026-08-04"),
        release,
        "the release moved"
    );
    assert_eq!(copies_of(&lab, &tagged), Vec::<String>::new());
}

/// Two releases of the same members, the older pushed when `push_older`, and an
/// advanced upstream. `jj rebase -b` rewrites every descendant of the moved
/// members, the older release merge among them.
fn two_releases_then_rebase(push_older: bool) -> (Lab, knives::ids::CommitId, String) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/2026-08-04", "feat/alpha", "feat/beta");
    if push_older {
        lab.push_branch("release/2026-08-04");
    }
    lab.octopus("release/2026-08-05", "feat/alpha", "feat/beta");
    let older = commit_at(&lab, "release/2026-08-04");
    let (home, _consumer) = release_test_home(&lab);
    lab.advance_upstream("advance\n");
    let output = knives_release(&lab, &home, &["rebase", "main@upstream"]);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    (lab, older, stdout)
}

#[test]
fn a_rebase_leaves_a_pushed_older_release_where_it_was() {
    // Given/When: a pushed older release, then the release in hand rebased.
    let (lab, older, stdout) = two_releases_then_rebase(true);

    // Then: the older release still names its commit, said so, and its
    // rewritten copy, which nothing rests on, is gone.
    assert_eq!(commit_at(&lab, "release/2026-08-04"), older, "{stdout}");
    assert!(
        stdout.contains(&format!(
            "demo: release/2026-08-04 stays at {}: it is pushed or published, and a rebase \
             moves only the release in hand and its members\n",
            older.short()
        )),
        "{stdout}"
    );
    assert_eq!(copies_of(&lab, &older), Vec::<String>::new(), "{stdout}");
}

#[test]
fn a_rebase_whose_record_fails_still_abandons_the_rebased_copy_of_a_pushed_release() {
    // Given: two releases of alpha and beta, the older pushed, which the
    // move rewrites; an advanced upstream; and a state file nobody can read,
    // which the re-describe reads to name who records its event, after the
    // move and before the cleanup of the copies the move made.
    let lab = Lab::new();
    let older_name = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(older_name, "feat/alpha", "feat/beta");
    lab.push_branch(older_name);
    lab.octopus("release/2026-08-05", "feat/alpha", "feat/beta");
    let older = commit_at(&lab, older_name);
    let (home, _consumer) = release_test_home(&lab);
    lab.advance_upstream("advance\n");
    std::fs::write(home.path().join("state.json"), "{not json").expect("corrupt state");

    // When: an anonymous terminal user rebases the release in hand.
    let output = release_command(
        &lab,
        &home,
        ReleaseOutput::Text,
        &["rebase", "main@upstream"],
    )
    .output()
    .expect("run knives release rebase");

    // Then: the command exits with the record's failure, the pushed release
    // keeps its commit, and the copy the move made of it is abandoned, said
    // so, as a rebase whose record succeeds does.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(3),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stderr.contains("state.json"), "{stderr}");
    assert_eq!(commit_at(&lab, older_name), older, "{stdout}");
    assert_eq!(
        copies_of(&lab, &older),
        Vec::<String>::new(),
        "the rebased copy of the pushed release is left visible\nstdout: {stdout}\nstderr: \
         {stderr}"
    );
    let abandoned = format!(
        ", the rebased copy of {} ({older_name}); the original keeps its name",
        older.short()
    );
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("demo: abandoned ") && line.ends_with(&abandoned)),
        "stdout: {stdout}\nstderr: {stderr}"
    );
}

#[test]
fn a_rebase_takes_a_never_pushed_older_release_along() {
    // Given/When: an older release nobody pushed, then the release in hand
    // rebased.
    let (lab, older, stdout) = two_releases_then_rebase(false);

    // Then: the name follows its rewrite, said so, and the old members do not
    // come back beside their rebased copies.
    assert_ne!(commit_at(&lab, "release/2026-08-04"), older, "{stdout}");
    assert!(
        stdout.contains(
            "demo: release/2026-08-04 follows the rebase: it was never pushed or published\n"
        ),
        "{stdout}"
    );
    let divergent = knives::jj::commits_matching(&lab.work, "divergent()").expect("divergent");
    assert!(divergent.is_empty(), "{divergent:?}\n{stdout}");
}

#[test]
fn a_rebase_refuses_a_published_release() {
    // Given: a pushed release a tag names, and an advanced upstream.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/2026-08-04", "feat/alpha", "feat/beta");
    lab.push_branch("release/2026-08-04");
    lab.jj_work(["tag", "set", "v1.0.0", "-r", "release/2026-08-04"]);
    let cut = commit_at(&lab, "release/2026-08-04");
    let (home, _consumer) = release_test_home(&lab);
    lab.advance_upstream("advance\n");

    // When: it is rebased.
    let output = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: refused, naming the tag and the way forward; nothing moves.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "demo: release/2026-08-04 is published (tag v1.0.0 names {}); rebasing it would \
             move a published release: cut a new dated release first, then rebase that\n",
            cut.short()
        )),
        "{stdout}"
    );
    assert_eq!(commit_at(&lab, "release/2026-08-04"), cut);
}

#[test]
fn a_rebase_whose_commit_store_takes_no_write_fails_before_it_reads_the_repository() {
    // Given (INFRA-10245): release/2026-08-04, a cut of alpha and beta, a
    // trunk that moved on, and an empty `packed-refs.lock` that no process
    // holds in the colocated checkout's Git directory. jj's Git backend
    // writes a `refs/jj/keep/` ref for each commit it writes, and Git's ref
    // store takes `packed-refs.lock` for that write while the file exists, so
    // the commit store takes no write. Every recording verb writes its first
    // commit only after its pass has read the plan and the repository.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = lab::home_after_first_cut(&lab);
    lab.advance_upstream("upstream advance\n");
    let release = commit_at(&lab, "release/2026-08-04");
    let lock = lab.work.join(".git/packed-refs.lock");
    std::fs::write(&lock, b"").expect("plant a stale packed-refs lock");

    // When: the release is rebased onto the upstream trunk, held at the
    // pass's first jj read of the repository: the checkout's rule, its
    // snapshot, or a revset query.
    let holding = lab::Holding::new(
        &lab::on_path("jj"),
        "*revset-aliases*|*util?snapshot*|*knives_internal_query*",
    );
    let mut rebase = release_command(
        &lab,
        &home,
        ReleaseOutput::Text,
        &["rebase", "main@upstream"],
    );
    let started = std::time::Instant::now();
    let failed = match holding.hold(&mut rebase) {
        Ok(child) => panic!(
            "the rebase read the repository through jj before it found that the commit store \
             takes no write: {}",
            lab::text(&holding.release(child))
        ),
        Err(output) => output,
    };
    let took = started.elapsed();

    // Then: it fails within seconds, having said nothing of the fork, with
    // the error its first commit write gives: the lock, and that the command
    // can be run again once it is gone. The lock is left as it was, and the
    // release has not moved.
    let out = lab::text(&failed);
    let stderr = String::from_utf8_lossy(&failed.stderr);
    let stdout = String::from_utf8_lossy(&failed.stdout);
    assert!(!failed.status.success(), "{out}");
    assert!(
        stderr.contains("could not open jj repository at commit store: Could not lock packed refs"),
        "{out}"
    );
    let shown = format!("Git ref lock: {lock:?}");
    assert!(
        stderr
            .lines()
            .any(|line| line.contains(&shown) && line.contains("Retry the command.")),
        "{out}"
    );
    assert!(
        !stdout.lines().any(|line| line.starts_with("demo:")),
        "the rebase read the fork before it failed: {out}"
    );
    assert!(
        took < std::time::Duration::from_secs(30),
        "the rebase took {took:?} to fail: {out}"
    );
    assert_eq!(
        std::fs::read(&lock).expect("the lock is left in place"),
        b"",
        "{out}"
    );
    assert_eq!(commit_at(&lab, "release/2026-08-04"), release, "{out}");

    // When: the lock is gone, and the rebase runs again.
    std::fs::remove_file(&lock).expect("remove the test's lock");
    let rebased = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: the commit store takes its writes, and the release moves.
    let out = lab::text(&rebased);
    assert!(rebased.status.success(), "{out}");
    assert_ne!(commit_at(&lab, "release/2026-08-04"), release, "{out}");
}
