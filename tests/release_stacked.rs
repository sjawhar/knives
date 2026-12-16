//! `knives release` plan: stacked-history detection (field report #1).
//!
//! A member whose own history past the upstream trunk carries a merge — most
//! often a prior release cut — carries everything that merge carried, however
//! flat its own direct parent count looks. These exercise the real defect: a
//! branch built on top of an old release renders "flat" until this fires, and
//! a plain feature branch does not fire at all. A fork that lands each branch
//! on its release, one merge of the release and the branch, builds the next
//! release of those landings: each holds the release cut the others hold too,
//! so only a landing that carries another line the release lacks is stacked.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use std::fmt::Write as _;

use knives::ids::CommitId;
use knives::ledger::{Historical, Kind, Ledger};
use lab::{Lab, commit_at, knives_release, ledger_path, release_parents, release_test_home};

#[test]
fn a_member_built_on_a_prior_release_is_reported_stacked() {
    // Given: an old dated release built from two branches, then a new branch
    // built directly on top of that old release — carrying its merge into
    // its own history — paired with a plain feature branch and cut as the
    // next release.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/2026-08-04", "feat/alpha", "feat/beta");
    lab.jj_work(["new", "release/2026-08-04", "-m", "feat/gamma content"]);
    lab.jj_work(["bookmark", "create", "feat/gamma", "-r", "@"]);
    lab.jj_work(["new"]);
    lab.branch("feat/delta", "delta.txt", "delta\n");
    lab.octopus("release/2026-08-05", "feat/gamma", "feat/delta");
    let (home, _consumer) = release_test_home(&lab);

    // When: the next release is planned.
    let output = knives_release(&lab, &home, &[]);
    let text = String::from_utf8_lossy(&output.stdout).to_string();

    // Then: the stacked member is named, the release cut it carries is named,
    // and the headline says how many of the parents are stacked.
    assert!(
        text.contains("feat/gamma") && text.contains("carries 1 merge commit(s)"),
        "stacked history not reported: {text}"
    );
    assert!(
        text.contains("release/2026-08-04"),
        "the carried release merge is not named: {text}"
    );
    assert!(
        text.contains("3 parent(s), 1 stacked on a prior merge"),
        "stacked summary not reported: {text}"
    );
}

#[test]
fn linear_members_render_flat_with_no_stacked_history_finding() {
    // Given: a release built from two branches, each forked directly off
    // the trunk with no merge in their own history.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/2026-08-04", "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);

    // When: the release is planned.
    let output = knives_release(&lab, &home, &[]);
    let text = String::from_utf8_lossy(&output.stdout).to_string();

    // Then: no member carries a merge, so the release renders flat.
    assert!(
        text.contains("3 parent(s), flat"),
        "flat summary not reported: {text}"
    );
    assert!(
        !text.contains("stacked on a prior merge"),
        "an unstacked release should not report stacked history: {text}"
    );
}

#[test]
fn a_branch_forked_past_a_stale_upstream_view_is_not_stacked() {
    // Given: a release, then upstream advancing and merging a pull by merge
    // commit, neither fetched from upstream by the work checkout - its
    // `main@upstream` view is behind both - while the fork's trunk mirrors
    // upstream. A new branch forked from the fork's trunk has upstream's own
    // merge in its history past the stale upstream view, both of that merge's
    // parents beyond it, and nothing of its own but linear work.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(
        cut.status.success(),
        "{}",
        String::from_utf8_lossy(&cut.stdout)
    );
    lab.publish_pull("feat/alpha", 7);
    lab.advance_upstream_unfetched("upstream advance\n");
    lab.merge_pull_with_merge_commit_unfetched(7);
    lab.mirror_upstream_trunk_to_origin();
    lab.branch("feat/beta", "beta.txt", "beta\n");

    // When: the plan is read and the branch is included.
    let plan = knives_release(&lab, &home, &[]);
    let plan_text = String::from_utf8_lossy(&plan.stdout).to_string();
    let include = knives_release(&lab, &home, &["include", "feat/beta"]);
    let include_text = String::from_utf8_lossy(&include.stdout).to_string();

    // Then: upstream's own merge is not charged to the branch - the fork's
    // trunk reaches it - so the plan points at include and include takes it.
    assert!(
        !plan_text.contains("feat/beta's history"),
        "a flat branch read as stacked against a stale trunk view: {plan_text}"
    );
    assert!(
        plan_text.contains("feat/beta is not in release/2026-08-04"),
        "{plan_text}"
    );
    assert!(
        include.status.success() && include_text.contains("included feat/beta"),
        "include refused a flat branch: {include_text}\n{}",
        String::from_utf8_lossy(&include.stderr)
    );
}

#[test]
fn the_first_cut_refuses_a_branch_whose_history_carries_a_merge() {
    // Given: no release yet, two plain branches, and a third built by merging
    // both - the shape that would make the first cut carry everything that
    // merge carried while reading as a flat three-parent cut.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("feat/consolidated", "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);

    // When: the first cut is attempted.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    let text = String::from_utf8_lossy(&output.stdout).to_string();

    // Then: it refuses, names the stacked branch, and cuts nothing.
    assert_eq!(output.status.code(), Some(3), "{text}");
    assert!(
        text.contains("feat/consolidated's history past the trunk carries 1 merge commit(s)")
            && text.contains("rebase it off the trunk before cutting"),
        "the stacked branch must be named and refused: {text}"
    );
    let repo = knives::jj::Repo::open(lab.work_path()).expect("open");
    assert!(
        repo.resolve_commit("release/2026-08-04").is_err(),
        "the cut must not have been published"
    );
}

/// A first cut of `feat/alpha` and `feat/beta`, then `feat/gamma`: a merge of
/// `feat/alpha` and `other`, then gamma's own commit. Returns the lab, its
/// home, the merge and gamma's tip.
fn a_member_merging(
    other: &str,
) -> (
    Lab,
    tempfile::TempDir,
    knives::ids::CommitId,
    knives::ids::CommitId,
) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    if other == "feat/delta" {
        lab.branch("feat/delta", "delta.txt", "delta\n");
    }
    lab.jj_work([
        "new",
        "feat/alpha",
        other,
        "-m",
        "merge alpha and another line",
    ]);
    let merge = knives::ids::CommitId::new(lab.revision(&lab.work, "@", "commit_id"));
    lab.jj_work(["new", "-m", "feat/gamma"]);
    std::fs::write(lab.work.join("gamma.txt"), "gamma\n").expect("write gamma");
    lab.jj_work(["bookmark", "create", "feat/gamma", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    let gamma = commit_at(&lab, "feat/gamma");
    (lab, home, merge, gamma)
}

#[test]
fn a_member_whose_merge_joins_lines_the_release_carries_is_included() {
    // Given: feat/gamma, whose history starts with a merge of two members the
    // release already carries: everything it brings past the release is its own.
    let (lab, home, merge, gamma) = a_member_merging("feat/beta");
    let alpha = commit_at(&lab, "feat/alpha");
    let beta = commit_at(&lab, "feat/beta");

    // When: it is included.
    let output = knives_release(&lab, &home, &["include", "feat/gamma"]);

    // Then: it becomes a parent beside the members it builds on, and the
    // output names the merge.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "demo: feat/gamma's history carries merge(s) {} whose other lines \
             release/2026-08-04 already carries; it brings only its own 2 commit(s)\n",
            merge.short()
        )),
        "{stdout}"
    );
    let parents = release_parents(&lab, "release/2026-08-04");
    assert_eq!(parents.len(), 3, "{parents:?}");
    for member in [&alpha, &beta, &gamma] {
        assert!(parents.contains(member), "{parents:?}");
    }

    // And: the plan reports no stacked member.
    let plan = knives_release(&lab, &home, &[]);
    let text = String::from_utf8_lossy(&plan.stdout);
    assert!(text.contains("3 parent(s), flat"), "{text}");
    assert!(!text.contains("carries 1 merge commit(s)"), "{text}");
}

#[test]
fn a_member_whose_merge_brings_a_line_the_release_lacks_is_refused_with_its_commits() {
    // Given: feat/gamma, whose merge joins alpha with feat/delta, a branch the
    // release does not carry.
    let (lab, home, merge, gamma) = a_member_merging("feat/delta");
    let delta = commit_at(&lab, "feat/delta");
    let before = release_parents(&lab, "release/2026-08-04");

    // When: it is included.
    let output = knives_release(&lab, &home, &["include", "feat/gamma"]);

    // Then: refused, listing every commit it would bring that the release
    // lacks, and nothing changes.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "it brings 3 commit(s) the release does not carry: {}, {}, {}",
            gamma.short(),
            merge.short(),
            delta.short()
        )),
        "{stdout}"
    );
    assert_eq!(release_parents(&lab, "release/2026-08-04"), before);
}

#[test]
fn a_named_advance_takes_a_member_whose_merge_brings_an_older_commit_of_another_member() {
    // Given: a release of alpha and beta (two commits, b1 then b2), then
    // feat/alpha grown by a merge with b1 and one commit of its own: the merge
    // brings nothing the release lacks, and alpha still continues one member.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let b1 = commit_at(&lab, "feat/beta");
    lab::extend_branch(&lab, "feat/beta", "beta.txt", "beta\nmore\n");
    let b2 = commit_at(&lab, "feat/beta");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.jj_work([
        "new",
        "feat/alpha",
        b1.as_str(),
        "-m",
        "merge beta's first commit",
    ]);
    let merge = knives::ids::CommitId::new(lab.revision(&lab.work, "@", "commit_id"));
    lab.jj_work(["new", "-m", "alpha more"]);
    std::fs::write(lab.work.join("alpha.txt"), "alpha\nmore\n").expect("write alpha");
    lab.jj_work(["bookmark", "set", "feat/alpha", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    let alpha = commit_at(&lab, "feat/alpha");

    // When: it is advanced by name.
    let output = knives_release(&lab, &home, &["advance", "feat/alpha"]);

    // Then: the member moves, the merge is named, and the plan notes it
    // without calling the member stacked.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "demo: feat/alpha's history carries merge(s) {} whose other lines \
             release/2026-08-04 already carries; it brings only its own 2 commit(s)\n",
            merge.short()
        )),
        "{stdout}"
    );
    let parents = release_parents(&lab, "release/2026-08-04");
    assert_eq!(parents.len(), 2, "{parents:?}");
    assert!(
        parents.contains(&alpha) && parents.contains(&b2),
        "{parents:?}"
    );
    let plan = knives_release(&lab, &home, &[]);
    let text = String::from_utf8_lossy(&plan.stdout);
    assert!(text.contains("2 parent(s), flat"), "{text}");
    assert!(
        text.contains(&format!(
            "member feat/alpha carries merge(s) {} whose side lines the other members already \
             carry",
            merge.short()
        )),
        "{text}"
    );
}

#[test]
fn a_branch_built_on_an_earlier_write_of_the_release_is_refused() {
    // Given: fix/y built on the first cut, then the release advanced to a new
    // merge, so no ref names the commit fix/y rests on; the ledger still
    // records knives writing it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    let first_write = commit_at(&lab, "release/2026-08-04");
    lab.jj_work(["new", "release/2026-08-04", "-m", "fix on the release"]);
    std::fs::write(lab.work.join("fix.txt"), "fix\n").expect("write fix");
    lab.jj_work(["bookmark", "create", "fix/y", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab::extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha\nmore\n");
    let advanced = knives_release(&lab, &home, &["advance", "feat/alpha"]);
    assert!(advanced.status.success(), "{advanced:?}");
    assert_ne!(commit_at(&lab, "release/2026-08-04"), first_write);
    let before = release_parents(&lab, "release/2026-08-04");

    // When: fix/y is included.
    let output = knives_release(&lab, &home, &["include", "fix/y"]);

    // Then: refused as carrying a release merge, which it names.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "an earlier release write the ledger records ({})",
            first_write.short()
        )),
        "{stdout}"
    );
    assert_eq!(release_parents(&lab, "release/2026-08-04"), before);
}

#[test]
fn a_named_advance_refuses_a_branch_on_an_older_release_before_reading_its_parents() {
    // Given: two releases of alpha and beta, and fix/x built on the older one.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/2026-08-04", "feat/alpha", "feat/beta");
    lab.octopus("release/2026-08-05", "feat/alpha", "feat/beta");
    lab.jj_work([
        "new",
        "release/2026-08-04",
        "-m",
        "fix on the older release",
    ]);
    std::fs::write(lab.work.join("fix.txt"), "fix\n").expect("write fix");
    lab.jj_work(["bookmark", "create", "fix/x", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    let (home, _consumer) = release_test_home(&lab);
    let before = release_parents(&lab, "release/2026-08-05");

    // When: it is advanced by name.
    let output = knives_release(&lab, &home, &["advance", "fix/x"]);

    // Then: refused as stacked on the older release, not sent to drop and
    // include, which would refuse it too.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    assert!(
        stdout.contains("releases in that history: release/2026-08-04")
            && stdout.contains("rebase it off the trunk before advancing onto it"),
        "{stdout}"
    );
    assert!(!stdout.contains("drop and include"), "{stdout}");
    assert_eq!(release_parents(&lab, "release/2026-08-05"), before);
}

#[test]
fn a_branch_merging_one_member_is_sent_to_include_which_adds_it_beside_that_member() {
    // Given: feat/c, which merges member feat/beta into its own line.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.branch("feat/c", "c.txt", "c\n");
    lab.jj_work(["new", "feat/c", "feat/beta", "-m", "merge beta into c"]);
    lab.jj_work(["new", "-m", "c more"]);
    std::fs::write(lab.work.join("c.txt"), "c\nmore\n").expect("write c");
    lab.jj_work(["bookmark", "set", "feat/c", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    let tip = commit_at(&lab, "feat/c");
    let beta = commit_at(&lab, "feat/beta");

    // When: a bare advance, a named advance, then an include.
    let bare = knives_release(&lab, &home, &["advance"]);
    let named = knives_release(&lab, &home, &["advance", "feat/c"]);
    let included = knives_release(&lab, &home, &["include", "feat/c"]);

    // Then: both advances point at include, which adds it beside beta.
    let bare_stdout = String::from_utf8_lossy(&bare.stdout);
    assert!(
        bare_stdout.contains("a bare advance leaves it alone: include it by name"),
        "{bare_stdout}"
    );
    let named_stdout = String::from_utf8_lossy(&named.stdout);
    assert_eq!(named.status.code(), Some(3), "{named_stdout}");
    assert!(
        named_stdout.contains(&format!(
            "demo: feat/c merges 1 member(s) of release/2026-08-04 ({}) and builds on them; \
             `knives release include feat/c` adds it beside them\n",
            beta.short()
        )),
        "{named_stdout}"
    );
    let included_stdout = String::from_utf8_lossy(&included.stdout);
    assert!(included.status.success(), "{included_stdout}");
    let parents = release_parents(&lab, "release/2026-08-04");
    assert_eq!(parents.len(), 3, "{parents:?}");
    assert!(
        parents.contains(&tip) && parents.contains(&beta),
        "{parents:?}"
    );
}

#[test]
fn a_bare_advance_sends_a_merge_branch_that_continues_no_member_to_include() {
    // Given: beta with b1 then b2, a release carrying b2, and feat/n: a new
    // line merged with b1, then one more commit; it continues no member.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let b1 = commit_at(&lab, "feat/beta");
    lab::extend_branch(&lab, "feat/beta", "beta.txt", "beta\nmore\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.branch("feat/n", "n.txt", "n\n");
    lab.jj_work([
        "new",
        "feat/n",
        b1.as_str(),
        "-m",
        "merge beta's first commit",
    ]);
    lab.jj_work(["new", "-m", "n more"]);
    std::fs::write(lab.work.join("n.txt"), "n\nmore\n").expect("write n");
    lab.jj_work(["bookmark", "set", "feat/n", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);

    // When: a bare advance runs.
    let output = knives_release(&lab, &home, &["advance"]);

    // Then: it names include, the verb that takes the branch.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "demo: feat/n's history carries merges of lines release/2026-08-04 already carries; \
             a bare advance leaves it alone: include it by name\n"
        ),
        "{stdout}"
    );
}

#[test]
fn a_member_grown_by_merging_another_member_advances_in_place() {
    // Given: a release of alpha (a1) and beta (b2), then feat/alpha grown by a
    // merge with feat/beta and one commit of its own.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    let beta = commit_at(&lab, "feat/beta");
    lab.jj_work([
        "new",
        "feat/alpha",
        "feat/beta",
        "-m",
        "merge beta into alpha",
    ]);
    lab.jj_work(["new", "-m", "alpha more"]);
    std::fs::write(lab.work.join("alpha.txt"), "alpha\nmore\n").expect("write alpha");
    lab.jj_work(["bookmark", "set", "feat/alpha", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    let alpha = commit_at(&lab, "feat/alpha");

    // When: a bare advance, an include, then a named advance.
    let bare = knives_release(&lab, &home, &["advance"]);
    let included = knives_release(&lab, &home, &["include", "feat/alpha"]);
    let advanced = knives_release(&lab, &home, &["advance", "feat/alpha"]);

    // Then: the first two point at advance, which replaces alpha's member and
    // keeps beta: exactly [alpha's tip, beta].
    let bare_stdout = String::from_utf8_lossy(&bare.stdout);
    assert!(
        bare_stdout.contains("a bare advance leaves it alone: advance it by name"),
        "{bare_stdout}"
    );
    let included_stdout = String::from_utf8_lossy(&included.stdout);
    assert_eq!(included.status.code(), Some(3), "{included_stdout}");
    assert!(
        included_stdout.contains("`knives release advance feat/alpha`"),
        "{included_stdout}"
    );
    let advanced_stdout = String::from_utf8_lossy(&advanced.stdout);
    assert!(advanced.status.success(), "{advanced_stdout}");
    let mut parents = release_parents(&lab, "release/2026-08-04");
    parents.sort();
    let mut expected = vec![alpha, beta];
    expected.sort();
    assert_eq!(parents, expected, "{advanced_stdout}");
}

#[test]
fn a_member_that_merged_its_own_old_tip_back_in_is_refused_as_stacked_everywhere() {
    // Given: a release of alpha (a1) and beta, then feat/alpha rebuilt as a new
    // commit on the trunk, merged with a1, plus one more commit.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    let old = commit_at(&lab, "feat/alpha");
    lab.jj_work(["new", "main@origin", "-m", "alpha rebuilt"]);
    std::fs::write(lab.work.join("alpha2.txt"), "alpha2\n").expect("write alpha2");
    lab.jj_work(["new", "@", old.as_str(), "-m", "merge old alpha back in"]);
    lab.jj_work(["new", "-m", "alpha more"]);
    std::fs::write(lab.work.join("alpha.txt"), "alpha\nmore\n").expect("write alpha");
    lab.jj_work(["bookmark", "set", "feat/alpha", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    let before = release_parents(&lab, "release/2026-08-04");

    // When: a bare advance, an include, then a named advance.
    let runs = [
        knives_release(&lab, &home, &["advance"]),
        knives_release(&lab, &home, &["include", "feat/alpha"]),
        knives_release(&lab, &home, &["advance", "feat/alpha"]),
    ];

    // Then: each says it carries its old tip's line and to rebase it off the
    // trunk; none points at a verb that would refuse it; nothing moves.
    for run in &runs {
        let stdout = String::from_utf8_lossy(&run.stdout);
        assert!(
            stdout.contains("branch feat/alpha's history past the trunk carries")
                && stdout.contains("rebase it off the trunk before advancing onto it"),
            "{stdout}"
        );
        assert!(
            !stdout.contains("it by name") && !stdout.contains("`knives release advance"),
            "{stdout}"
        );
        // The old tip is a release parent, so it is not among what the branch
        // would bring.
        assert!(!stdout.contains(old.short()), "{stdout}");
    }
    assert_eq!(release_parents(&lab, "release/2026-08-04"), before);
}

/// `feat/<name>`, a branch off the trunk that writes `<name>.txt`, landed on
/// `on` as a fork lands a branch: one merge of `on` and the branch, under the
/// bookmark `land/<name>`.
fn land(lab: &Lab, name: &str, on: &str) {
    let branch = format!("feat/{name}");
    let landing = format!("land/{name}");
    let message = format!("land {branch} on {on}");
    lab.branch(&branch, &format!("{name}.txt"), &format!("{name}\n"));
    lab.jj_work(["new", on, branch.as_str(), "-m", message.as_str()]);
    lab.jj_work(["bookmark", "create", landing.as_str(), "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
}

/// `release/2026-08-04`, a release of `feat/alpha` and `feat/beta`, with each
/// of `names` landed on it ([`land`]).
fn landings_on_a_release(names: &[&str]) -> Lab {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/2026-08-04", "feat/alpha", "feat/beta");
    for name in names {
        land(&lab, name, "release/2026-08-04");
    }
    lab
}

/// The plan's standard output for the newest release of `lab`.
fn plan_text(lab: &Lab, home: &tempfile::TempDir) -> String {
    String::from_utf8_lossy(&knives_release(lab, home, &[]).stdout).into_owned()
}

/// The plan's verdict on `land/gamma` and `land/delta` as members of
/// `text`'s release: flat, and neither reported or noted.
fn assert_landings_flat(text: &str) {
    assert!(text.contains("3 parent(s), flat"), "{text}");
    for landing in ["land/gamma", "land/delta"] {
        assert!(!text.contains(&format!("{landing}'s history")), "{text}");
        assert!(!text.contains(&format!("member {landing}")), "{text}");
    }
}

#[test]
fn landings_on_a_release_the_other_members_carry_are_not_stacked() {
    // Given: gamma and delta each landed on release/2026-08-04, and the next
    // release cut of the two landings. Each landing holds that release's merge
    // by construction, and the other landing holds it too.
    let lab = landings_on_a_release(&["gamma", "delta"]);
    lab.octopus("release/2026-08-05", "land/gamma", "land/delta");
    let (home, _consumer) = release_test_home(&lab);

    // When: the release is planned.
    let text = plan_text(&lab, &home);

    // Then: neither landing is reported, as stacked or as a note, and the
    // release reads flat.
    assert_landings_flat(&text);
}

#[test]
fn a_landing_built_on_another_landing_is_still_reported_stacked() {
    // Given: gamma and epsilon landed on release/2026-08-04, then delta landed
    // on gamma's landing instead of on the release, and the next release cut
    // of delta's and epsilon's landings: gamma's landing is no member of it.
    let lab = landings_on_a_release(&["gamma", "epsilon"]);
    land(&lab, "delta", "land/gamma");
    lab.octopus("release/2026-08-05", "land/delta", "land/epsilon");
    let (home, _consumer) = release_test_home(&lab);

    // When: the release is planned.
    let text = plan_text(&lab, &home);

    // Then: delta's landing is reported stacked, and the release does not
    // read flat.
    assert!(text.contains("branch land/delta's history"), "{text}");
    assert!(text.contains("stacked on a prior merge"), "{text}");
    assert!(!text.contains("parent(s), flat"), "{text}");
}

#[test]
fn a_landing_built_on_another_landing_is_the_one_stacked_member_and_names_the_merge() {
    // Given: the same release: epsilon's landing on release/2026-08-04, and
    // delta's landing on gamma's landing.
    let lab = landings_on_a_release(&["gamma", "epsilon"]);
    land(&lab, "delta", "land/gamma");
    lab.octopus("release/2026-08-05", "land/delta", "land/epsilon");
    let (home, _consumer) = release_test_home(&lab);
    let delta_landing = commit_at(&lab, "land/delta");
    let mut brought = [
        delta_landing.short().to_owned(),
        commit_at(&lab, "land/gamma").short().to_owned(),
        commit_at(&lab, "feat/delta").short().to_owned(),
        commit_at(&lab, "feat/gamma").short().to_owned(),
    ];
    brought.sort();

    // When: the release is planned.
    let text = plan_text(&lab, &home);

    // Then: only delta's landing is stacked. Its finding names the merge that
    // joins gamma's landing to delta's line, and lists the four commits it
    // brings: that merge, gamma's landing, and the two lines' own commits.
    assert!(
        text.contains("3 parent(s), 1 stacked on a prior merge"),
        "{text}"
    );
    assert!(!text.contains("land/epsilon's history"), "{text}");
    assert!(
        text.contains(&format!(
            "branch land/delta's history holds 1 release cut(s) the other members already \
             carry, and past them 1 merge commit(s) joining lines none of them has ({})",
            delta_landing.short()
        )),
        "{text}"
    );
    let listed = text
        .lines()
        .find(|line| line.contains("branch land/delta's history"))
        .and_then(|line| line.split_once("it brings 4 commit(s) the release does not carry: "))
        .map_or_else(
            || panic!("no list of the commits land/delta brings: {text}"),
            |(_, listed)| listed,
        );
    let mut listed: Vec<&str> = listed.split(", ").collect();
    listed.sort_unstable();
    assert_eq!(listed, brought, "{text}");
}

#[test]
fn include_takes_a_landing_on_a_release_the_members_carry() {
    // Given: the release of gamma's and delta's landings on
    // release/2026-08-04, then epsilon landed on that release too.
    let lab = landings_on_a_release(&["gamma", "delta", "epsilon"]);
    lab.octopus("release/2026-08-05", "land/gamma", "land/delta");
    let (home, _consumer) = release_test_home(&lab);
    let epsilon = commit_at(&lab, "land/epsilon");

    // When: epsilon's landing is included.
    let output = knives_release(&lab, &home, &["include", "land/epsilon"]);

    // Then: it is taken as a landing, not refused as stacked, and becomes a
    // parent of the release.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains(
            "demo: land/epsilon lands on 1 release cut(s) whose lines release/2026-08-05 \
             already carries; it brings only its own 2 commit(s)\n"
        ),
        "{stdout}"
    );
    assert!(
        release_parents(&lab, "release/2026-08-05").contains(&epsilon),
        "{stdout}"
    );
}

#[test]
fn a_release_cut_that_is_a_member_beside_a_landing_on_it_is_reported_stacked() {
    // Given: gamma landed on release/2026-08-04, then the next release cut of
    // release/2026-08-04 itself and that landing: the shape a release read as
    // a member takes. The landing carries the cut, and the cut carries itself.
    let lab = landings_on_a_release(&["gamma"]);
    lab.octopus("release/2026-08-05", "release/2026-08-04", "land/gamma");
    let (home, _consumer) = release_test_home(&lab);

    // When: the release is planned.
    let text = plan_text(&lab, &home);

    // Then: the release cut is reported stacked and named, as before the
    // landing rule; the landing on it reads as a landing.
    assert!(
        text.contains(
            "branch release/2026-08-04's history past the trunk carries 1 merge commit(s)"
        ) && text.contains("releases in that history: release/2026-08-04"),
        "{text}"
    );
    assert!(
        text.contains("3 parent(s), 1 stacked on a prior merge"),
        "{text}"
    );
    assert!(!text.contains("land/gamma's history"), "{text}");
}

#[test]
fn landings_on_an_earlier_write_no_ref_names_are_not_stacked() {
    // Given: release/2026-08-04 cut by knives, gamma and delta landed on that
    // write, then feat/alpha advanced, so the name holds a new write and only
    // the ledger records the one the landings rest on; then the next release
    // cut of the two landings.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    let first_write = commit_at(&lab, "release/2026-08-04");
    land(&lab, "gamma", "release/2026-08-04");
    land(&lab, "delta", "release/2026-08-04");
    lab::extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha\nmore\n");
    let advanced = knives_release(&lab, &home, &["advance", "feat/alpha"]);
    assert!(advanced.status.success(), "{advanced:?}");
    assert_ne!(commit_at(&lab, "release/2026-08-04"), first_write);
    lab.octopus("release/2026-08-05", "land/gamma", "land/delta");

    // When: the release is planned.
    let text = plan_text(&lab, &home);

    // Then: each landing's earlier write, which the ledger alone names, is
    // carried by the other landing, so neither is stacked.
    assert_landings_flat(&text);
}

#[test]
fn landings_on_a_release_whose_member_upstream_merged_are_not_stacked() {
    // Given: gamma and delta landed on release/2026-08-04, the next release
    // cut of the two landings, then upstream merging feat/alpha by merge
    // commit: release/2026-08-04 now has one parent past the trunk,
    // feat/beta, and is still the release each landing holds.
    let lab = landings_on_a_release(&["gamma", "delta"]);
    lab.octopus("release/2026-08-05", "land/gamma", "land/delta");
    let (home, _consumer) = release_test_home(&lab);
    lab.publish_pull("feat/alpha", 7);
    lab.merge_pull_with_merge_commit(7);

    // When: the release is planned.
    let text = plan_text(&lab, &home);

    // Then: neither landing is stacked.
    assert_landings_flat(&text);
}

#[test]
fn a_cut_of_a_landing_that_rewrote_a_line_of_its_release_carries_that_line() {
    // Given: release/2026-08-04 cut by knives from feat/alpha (`alpha one`,
    // `alpha two`) and feat/beta; land/gamma, one commit on that cut that
    // adds `gamma.txt` and rewrites `alpha two` as `alpha 2`; and
    // release/2026-08-05, a composition of feat/beta and land/gamma that no
    // knives write records. feat/alpha is no member of it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    let written = commit_at(&lab, "release/2026-08-04");
    lab.jj_work(["new", "release/2026-08-04", "-m", "land gamma"]);
    std::fs::write(lab.work_path().join("gamma.txt"), "gamma\n").expect("write gamma.txt");
    std::fs::write(lab.work_path().join("alpha.txt"), "alpha one\nalpha 2\n")
        .expect("rewrite alpha two in the landing");
    lab.jj_work(["bookmark", "create", "land/gamma", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.octopus("release/2026-08-05", "feat/beta", "land/gamma");

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);

    // Then: the cut goes ahead. feat/alpha, which the earlier cut records,
    // is read line by line in the candidate: its `alpha two` is lost there,
    // and land/gamma's own change, read from the cut it lands on, which
    // holds the line, rewrote it, so it is carried, and the cut says so.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        matches!(output.status.code(), Some(0 | 1)),
        "{stdout}\n{stderr}"
    );
    let _cut = commit_at(&lab, "release/2026-08-06");
    let landing = commit_at(&lab, "land/gamma");
    let carried = format!(
        "1 line(s) carried as rewritten by land/gamma@{}, whose own commit {} on {} deleted \
         or replaced them",
        landing.short(),
        landing.short(),
        written.short()
    );
    assert!(
        stdout.contains(&carried) || stderr.contains(&carried),
        "{stdout}\n{stderr}"
    );
}

#[test]
fn a_landing_merge_that_rewrote_a_line_of_its_release_never_carries_it() {
    // Given: release/2026-08-04 cut by knives from feat/alpha (`alpha one`,
    // `alpha two`) and feat/beta; land/gamma, a merge of that cut and
    // feat/gamma whose resolution rewrites `alpha two` as `alpha 2`; and
    // release/2026-08-05, a composition of feat/beta and land/gamma.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.jj_work([
        "new",
        "release/2026-08-04",
        "feat/gamma",
        "-m",
        "land feat/gamma on release/2026-08-04",
    ]);
    std::fs::write(lab.work_path().join("alpha.txt"), "alpha one\nalpha 2\n")
        .expect("rewrite alpha two in the merge");
    lab.jj_work(["bookmark", "create", "land/gamma", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.octopus("release/2026-08-05", "feat/beta", "land/gamma");

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);

    // Then: the cut is refused. land/gamma's own change holds a merge, whose
    // resolution is no member's change, so it earns no credit, and
    // feat/alpha's `alpha two` is lost.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(
        out.contains("alpha.txt:2: added line lost ‹alpha two›"),
        "{out}"
    );
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

#[test]
fn a_cut_that_replaces_a_landing_still_holds_the_lines_it_carried_from_an_older_cut() {
    // Given: release/2026-08-04 cut by knives from feat/alpha (`alpha one`,
    // `alpha two`) and feat/beta; land/gamma, a landing on that cut that
    // adds `gamma.txt` alone; release/2026-08-06 cut by knives from
    // feat/beta and land/gamma, which carries feat/alpha's lines through
    // land/gamma and lists only its two parents; then feat/gamma2, built on
    // the trunk, with the same `gamma.txt`, in land/gamma's place.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.jj_work(["new", "release/2026-08-04", "-m", "land gamma"]);
    std::fs::write(lab.work_path().join("gamma.txt"), "gamma\n").expect("write gamma.txt");
    lab.jj_work(["bookmark", "create", "land/gamma", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.octopus("release/2026-08-05", "feat/beta", "land/gamma");
    let second = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);
    assert_ne!(second.status.code(), Some(3), "{second:?}");
    lab.branch("feat/gamma2", "gamma.txt", "gamma\n");
    lab.octopus("release/2026-08-07", "feat/beta", "feat/gamma2");

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-08"]);

    // Then: the cut is refused. land/gamma, which the previous cut records,
    // is read from its fork point with the trunk, so feat/alpha's lines that
    // it carried are its to hold, and the candidate lacks them: no record
    // of feat/alpha holds them any more.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(out.contains("alpha.txt"), "{out}");
    assert!(out.contains("land/gamma@"), "{out}");
}

/// The next cut of release/2026-08-04, cut by knives from feat/alpha (`alpha
/// one`, `alpha two`) and feat/beta; feat/m, one commit on that cut adding
/// `m.txt`; release/2026-08-06, cut by knives from feat/beta and feat/m; then
/// land/c, one commit on feat/m adding `c.txt`, and land/r, a landing on
/// release/2026-08-04 adding `r.txt`; release/2026-08-07, a composition of
/// land/c and land/r. `rewriter`, land/c or land/r, also rewrites `alpha two`
/// as `alpha 2` in its commit. Its output.
fn cut_over_a_member_built_on_an_older_cut(rewriter: &str) -> std::process::Output {
    let (lab, home, _) = first_cut_of_alpha("alpha one\nalpha two\n");
    commit_on(&lab, "release/2026-08-04", "feat/m", &[("m.txt", "m\n")]);
    lab.octopus("release/2026-08-05", "feat/beta", "feat/m");
    let second = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);
    assert_ne!(second.status.code(), Some(3), "{second:?}");
    let rewrite = ("alpha.txt", "alpha one\nalpha 2\n");
    for (base, name, file) in [
        ("feat/m", "land/c", ("c.txt", "c\n")),
        ("release/2026-08-04", "land/r", ("r.txt", "r\n")),
    ] {
        if name == rewriter {
            commit_on(&lab, base, name, &[file, rewrite]);
        } else {
            commit_on(&lab, base, name, &[file]);
        }
    }
    lab.octopus("release/2026-08-07", "land/c", "land/r");
    knives_release(&lab, &home, &["cut", "release/2026-08-08"])
}

#[test]
fn a_landing_on_an_older_cut_never_carries_a_line_of_a_member_built_on_that_cut() {
    // Given: [`cut_over_a_member_built_on_an_older_cut`], where land/r, the
    // landing on release/2026-08-04, rewrites `alpha two`.
    // When: the next release is cut from that composition.
    let output = cut_over_a_member_built_on_an_older_cut("land/r");

    // Then: the cut is refused. feat/m, which the previous cut records, is
    // read from its fork point with the trunk, so release/2026-08-04's
    // `alpha two` is its to hold. land/r's commit sits on
    // release/2026-08-04, a write that does not hold feat/m: what it rewrote
    // is that write's line, not feat/m's in a recorded composition of it, so
    // it earns no credit, and `alpha two` is lost.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(
        out.contains("alpha.txt:2: added line lost ‹alpha two›"),
        "{out}"
    );
    assert!(out.contains("feat/m@"), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

#[test]
fn a_member_stacked_on_a_recorded_member_never_carries_a_line_it_rewrote() {
    // Given: [`cut_over_a_member_built_on_an_older_cut`], where land/c, one
    // commit on feat/m, rewrites `alpha two`.
    // When: the next release is cut from that composition.
    let output = cut_over_a_member_built_on_an_older_cut("land/c");

    // Then: the cut is refused. land/c's commit sits on feat/m itself, the
    // recorded member, not on a recorded composition that holds feat/m: it
    // is stacked on feat/m, so its rewrite of feat/m's `alpha two` earns no
    // credit, and the line is lost.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(
        out.contains("alpha.txt:2: added line lost ‹alpha two›"),
        "{out}"
    );
    assert!(out.contains("feat/m@"), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

#[test]
fn a_landing_that_also_merged_a_newer_trunk_is_read_from_its_fork_point() {
    // Given: release/2026-08-04 cut by knives from feat/alpha (`alpha one`,
    // `alpha two`) and feat/beta; a newer trunk commit; land/r, a merge of
    // that cut and the newer trunk that rewrites `alpha two` as `alpha 2`;
    // and release/2026-08-05, a composition of feat/beta and land/r.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.upstream_trunk_file("notes.txt", "notes\n");
    lab.mirror_upstream_trunk_to_origin();
    lab.jj_work(["git", "fetch", "--all-remotes"]);
    lab.jj_work([
        "new",
        "release/2026-08-04",
        "main@origin",
        "-m",
        "land r on release/2026-08-04 and the newer trunk",
    ]);
    std::fs::write(lab.work_path().join("alpha.txt"), "alpha one\nalpha 2\n")
        .expect("rewrite alpha two in the landing");
    lab.jj_work(["bookmark", "create", "land/r", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.octopus("release/2026-08-05", "feat/beta", "land/r");

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);

    // Then: the cut is refused. land/r's fork point with the trunk is the
    // newer trunk commit, which release/2026-08-04 does not descend from, so
    // land/r is read from its fork point, never from the cut: the trunk's
    // change would read as its own. That base lacks `alpha two`, so no
    // credit carries feat/alpha's line.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(
        out.contains("alpha.txt:2: added line lost ‹alpha two›"),
        "{out}"
    );
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

#[test]
fn a_landing_stacked_on_a_write_that_a_later_cut_lists_never_carries_its_line() {
    // Given: release/2026-08-04 cut by knives from feat/alpha (`alpha one`,
    // `alpha two`) and feat/beta; release/2026-08-06 cut from that cut and
    // feat/c, so it lists release/2026-08-04 as a member; land/r, built
    // directly on release/2026-08-04, rewriting `alpha two` as `alpha 2`;
    // and release/2026-08-07, a composition of land/r and feat/c.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.branch("feat/c", "c.txt", "c\n");
    lab.octopus("release/2026-08-05", "release/2026-08-04", "feat/c");
    let second = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);
    assert_ne!(second.status.code(), Some(3), "{second:?}");
    lab.jj_work(["new", "release/2026-08-04", "-m", "land r"]);
    std::fs::write(lab.work_path().join("alpha.txt"), "alpha one\nalpha 2\n")
        .expect("rewrite alpha two in the landing");
    lab.jj_work(["bookmark", "create", "land/r", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.octopus("release/2026-08-07", "land/r", "feat/c");

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-08"]);

    // Then: the cut is refused. release/2026-08-04, which the previous cut
    // lists, is read from its fork point with the trunk, and land/r is
    // stacked on it: its change starts on the recorded member itself, so it
    // earns no credit, and `alpha two` is lost.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(
        out.contains("alpha.txt:2: added line lost ‹alpha two›"),
        "{out}"
    );
    assert!(out.contains("release/2026-08-04@"), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

#[test]
fn a_landing_whose_merge_drops_a_recorded_member_never_carries_its_lines() {
    // Given: release/2026-08-04 cut by knives from feat/alpha (`alpha one`,
    // `alpha two`) and feat/beta; land/o, a merge of that cut and
    // feat/gamma whose tree is feat/gamma's alone, so feat/alpha is in its
    // history and none of feat/alpha's lines is in its tree; and
    // release/2026-08-05, a composition of feat/beta and land/o.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.jj_work([
        "new",
        "release/2026-08-04",
        "feat/gamma",
        "-m",
        "land feat/gamma, keeping its tree alone",
    ]);
    for file in ["alpha.txt", "beta.txt"] {
        std::fs::remove_file(lab.work_path().join(file)).expect("drop the cut's file");
    }
    lab.jj_work(["bookmark", "create", "land/o", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.octopus("release/2026-08-05", "feat/beta", "land/o");

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);

    // Then: the cut is refused. feat/alpha is in land/o's history only: its
    // own change replayed onto the candidate from its own base is no empty
    // change, and the merge that dropped its lines is no member's own
    // commit, so nothing carries them.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(
        out.contains("alpha.txt:2: added line lost ‹alpha two›"),
        "{out}"
    );
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

#[test]
fn a_rewrite_of_the_trunks_own_copy_of_a_recorded_members_lines_never_carries_them() {
    // Given: release/2026-08-04 cut by knives from feat/alpha (`alpha one`,
    // `alpha two`) and feat/beta; then the trunk, by commits of its own,
    // writes the same `alpha.txt` and a `notes.txt`; land/t, built on that
    // trunk, rewrites the trunk's `alpha two` as `alpha 2`; and
    // release/2026-08-05, a composition of feat/beta and land/t.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.upstream_trunk_file("alpha.txt", "alpha one\nalpha two\n");
    lab.upstream_trunk_file("notes.txt", "notes\n");
    lab.mirror_upstream_trunk_to_origin();
    lab.jj_work(["git", "fetch", "--all-remotes"]);
    lab.jj_work(["new", "main@origin", "-m", "land t"]);
    std::fs::write(lab.work_path().join("alpha.txt"), "alpha one\nalpha 2\n")
        .expect("rewrite the trunk's alpha two");
    lab.jj_work(["bookmark", "create", "land/t", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.octopus("release/2026-08-05", "feat/beta", "land/t");

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);

    // Then: the cut is refused. land/t's commit rewrote the trunk's copy of
    // the same text, which no recorded composition holding feat/alpha
    // wrote: the same bytes at another occurrence are no evidence that
    // feat/alpha's line was replaced, so `alpha two` is lost.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(
        out.contains("alpha.txt:2: added line lost ‹alpha two›"),
        "{out}"
    );
    assert!(out.contains("feat/alpha@"), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

#[test]
fn a_landing_commit_on_a_merge_that_rewrote_a_line_never_carries_it() {
    // Given: release/2026-08-04 cut by knives from feat/alpha (`alpha one`,
    // `alpha two`) and feat/beta; a merge of that cut and feat/gamma whose
    // resolution rewrites `alpha two` as `alpha 2`; land/gamma, one commit
    // on that merge that adds `land.txt` alone; and release/2026-08-05, a
    // composition of feat/beta and land/gamma.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.jj_work([
        "new",
        "release/2026-08-04",
        "feat/gamma",
        "-m",
        "merge feat/gamma into release/2026-08-04",
    ]);
    std::fs::write(lab.work_path().join("alpha.txt"), "alpha one\nalpha 2\n")
        .expect("rewrite alpha two in the merge");
    lab.jj_work(["new", "-m", "land gamma"]);
    std::fs::write(lab.work_path().join("land.txt"), "land\n").expect("write land.txt");
    lab.jj_work(["bookmark", "create", "land/gamma", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.octopus("release/2026-08-05", "feat/beta", "land/gamma");

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);

    // Then: the cut is refused. The replacement of `alpha two` came from a
    // merge's resolution only, and land/gamma's own commit on that merge
    // changed no line of `alpha.txt`, so nothing carries the line.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(
        out.contains("alpha.txt:2: added line lost ‹alpha two›"),
        "{out}"
    );
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

/// Marks the event that recorded the cut at `commit` as a Historical record
/// whose predecessor is `predecessor`, with the cut's own tree: the
/// association a Historical record gives its members, written into the
/// fixture's private ledger.
fn mark_historical(
    (lab, home): (&Lab, &tempfile::TempDir),
    commit: &CommitId,
    predecessor: &CommitId,
) {
    let ledger = Ledger::at(ledger_path(home.path()));
    let (path, original) = ledger
        .entry_reads()
        .expect("read entry files")
        .into_iter()
        .find_map(|(path, entry)| {
            let entry = entry.expect("entry");
            (entry.kind.is_event() && entry.evidence.first() == Some(&commit.to_string()))
                .then_some((path, entry))
        })
        .expect("the cut's event");
    let opened = knives::jj::Repo::open(lab.work_path()).expect("open the fixture");
    let mut historical = original;
    historical.kind = Kind::Historical;
    historical.historical = Some(Historical {
        predecessor: predecessor.to_string(),
        tree: opened
            .resolved_tree(commit)
            .expect("read the cut's tree")
            .expect("a resolved tree"),
    });
    std::fs::remove_file(path).expect("remove the cut's event");
    ledger
        .append(&historical)
        .expect("write the Historical record");
}

#[test]
fn a_landing_on_a_cut_beside_a_members_historical_pin_never_carries_its_lines() {
    // Given: the trunk's `base.txt` holds `base`; W, release/2026-08-04 cut
    // by knives from feat/a and feat/b, keeps it; Q, release/2026-08-06 cut
    // from feat/a, feat/b and feat/d, which replaces it with `replaced`;
    // feat/m, a merge of Q and W that puts `base` back; release/2026-08-08
    // cut from feat/m and feat/c, with `--allow-loss` for feat/d's line that
    // feat/m's merge took out, then recorded as a Historical record whose
    // predecessor is Q, so feat/m is read from Q; then land/r, built on W
    // alone, which writes `replaced`; and release/2026-08-09, a composition
    // of land/r and feat/c.
    let lab = lab::trunk_with(&[("base.txt", "base\n")]);
    lab.branch("feat/a", "a.txt", "a\n");
    lab.branch("feat/b", "b.txt", "b\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = |args: &[&str]| {
        let output = knives_release(&lab, &home, args);
        assert_ne!(output.status.code(), Some(3), "{output:?}");
        commit_at(&lab, args[1])
    };
    let w = cut(&["cut", "release/2026-08-04"]);
    lab.branch("feat/d", "base.txt", "replaced\n");
    hand_octopus(
        &lab,
        "release/2026-08-05",
        &["feat/a", "feat/b", "feat/d"],
        &[],
    );
    let q = cut(&["cut", "release/2026-08-06"]);
    lab::jj_in(
        lab.work_path(),
        &["new", q.as_str(), w.as_str(), "-m", "feat/m"],
    );
    std::fs::write(lab.work_path().join("base.txt"), "base\n").expect("put base back");
    lab.jj_work(["bookmark", "create", "feat/m", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.branch("feat/c", "c.txt", "c\n");
    lab.octopus("release/2026-08-07", "feat/m", "feat/c");
    let p = cut(&[
        "cut",
        "release/2026-08-08",
        "--allow-loss",
        "feat/m puts the trunk's base back on purpose",
    ]);
    mark_historical((&lab, &home), &p, &q);
    commit_on(&lab, w.as_str(), "land/r", &[("base.txt", "replaced\n")]);
    lab.octopus("release/2026-08-09", "land/r", "feat/c");

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-10"]);

    // Then: the cut is refused. land/r's commit sits on W, which does not
    // hold feat/m: W's `base` is the trunk's line, the same bytes that
    // feat/m put back, not feat/m's line in a recorded composition of it.
    // So both halves of feat/m's change are lost, and nothing carries them.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(out.contains("base.txt:1: added line lost ‹base›"), "{out}");
    assert!(
        out.contains("base.txt:1: removed line put back ‹replaced›"),
        "{out}"
    );
    assert!(out.contains("feat/m@"), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

/// The release `name` made by hand: a merge of the trunk and `members`, with
/// each of `files` then written over the merge, and the bookmark `name` on
/// it.
fn hand_octopus(lab: &Lab, name: &str, members: &[&str], files: &[(&str, &str)]) {
    let mut args = vec!["new", "main@origin"];
    args.extend(members);
    args.extend(["-m", name]);
    lab::jj_in(lab.work_path(), &args);
    for (file, text) in files {
        std::fs::write(lab.work_path().join(file), text).expect("write the release's file");
    }
    lab.jj_work(["bookmark", "create", name, "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
}

/// release/2026-08-04 cut by knives from feat/alpha, which adds `alpha.txt`
/// as `alpha`, and feat/beta: the lab, its home and the cut.
fn first_cut_of_alpha(alpha: &str) -> (Lab, tempfile::TempDir, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", alpha);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    let written = commit_at(&lab, "release/2026-08-04");
    (lab, home, written)
}

/// A commit on `base` writing each of `files`, with the bookmark `name` on
/// it; the working copy steps off it.
fn commit_on(lab: &Lab, base: &str, name: &str, files: &[(&str, &str)]) {
    lab.jj_work(["new", base, "-m", name]);
    for (file, text) in files {
        std::fs::write(lab.work_path().join(file), text).expect("write the commit's file");
    }
    lab.jj_work(["bookmark", "set", name, "-r", "@", "--allow-backwards"]);
    lab.jj_work(["new", "main@origin"]);
}

#[test]
fn a_landing_that_rewrote_one_line_of_a_members_change_carries_that_line_alone() {
    // Given: release/2026-08-04 cut by knives from feat/alpha (`alpha one`,
    // `alpha two`, `alpha three`) and feat/beta; land/r, one commit on that
    // cut that rewrites `alpha two` as `alpha 2` alone; and
    // release/2026-08-05, made by hand of feat/beta and land/r, whose own
    // merge also leaves `alpha three` out.
    let (lab, home, _) = first_cut_of_alpha("alpha one\nalpha two\nalpha three\n");
    commit_on(
        &lab,
        "release/2026-08-04",
        "land/r",
        &[("alpha.txt", "alpha one\nalpha 2\nalpha three\n")],
    );
    hand_octopus(
        &lab,
        "release/2026-08-05",
        &["feat/beta", "land/r"],
        &[("alpha.txt", "alpha one\nalpha 2\n")],
    );

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);

    // Then: the cut is refused. land/r's commit replaced `alpha two`, so that
    // line alone is carried as rewritten, the credit naming that commit;
    // `alpha three`, which no member's commit changed, stays lost.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    let landing = commit_at(&lab, "land/r");
    let carried = format!(
        "feat/alpha@{}: 1 line(s) carried as rewritten by land/r@{}, whose own commit {} on ",
        commit_at(&lab, "feat/alpha").short(),
        landing.short(),
        landing.short()
    );
    assert!(out.contains(&carried), "{out}");
    assert!(
        out.contains("alpha.txt:3: added line lost ‹alpha three›"),
        "{out}"
    );
    assert!(!out.contains("added line lost ‹alpha two›"), "{out}");
}

#[test]
fn a_landing_that_put_back_the_line_its_commit_rewrote_carries_nothing() {
    // Given: release/2026-08-04 cut by knives from feat/alpha (`alpha one`,
    // `alpha two`) and feat/beta; land/r, a commit on that cut that writes
    // `r.txt` and rewrites `alpha two` as `alpha 2`, then a commit that puts
    // `alpha two` back; and release/2026-08-05, made by hand of feat/beta
    // and land/r, whose own merge holds `alpha 2`, the text of land/r's
    // first commit.
    let (lab, home, _) = first_cut_of_alpha("alpha one\nalpha two\n");
    commit_on(
        &lab,
        "release/2026-08-04",
        "land/r",
        &[("r.txt", "r\n"), ("alpha.txt", "alpha one\nalpha 2\n")],
    );
    commit_on(
        &lab,
        "land/r",
        "land/r",
        &[("alpha.txt", "alpha one\nalpha two\n")],
    );
    hand_octopus(
        &lab,
        "release/2026-08-05",
        &["feat/beta", "land/r"],
        &[("alpha.txt", "alpha one\nalpha 2\n")],
    );

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);

    // Then: the cut is refused. land/r's first commit took `alpha two` away,
    // but its tip holds the line again: its own change takes nothing away,
    // so the patch the release's text matches carries nothing, and
    // `alpha two` is lost.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(
        out.contains("alpha.txt:2: added line lost ‹alpha two›"),
        "{out}"
    );
    assert!(out.contains("feat/alpha@"), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

#[test]
fn a_rewrite_whose_own_line_is_carried_forward_never_carries_the_line_it_replaced() {
    // Given: release/2026-08-04 cut by knives from feat/alpha (`alpha one`,
    // `alpha two`) and feat/beta; land/x, one commit on that cut that
    // rewrites `alpha two` as `alpha 2`; release/2026-08-06, cut from
    // release/2026-08-05, made by hand of feat/alpha, feat/beta and land/x,
    // which keeps `alpha two` and leaves land/x's `alpha 2` out, so land/x's
    // reading carries that line forward from then on; then
    // release/2026-08-07, made by hand of feat/beta and land/x, which holds
    // `alpha 3` there, neither line.
    let (lab, home, _) = first_cut_of_alpha("alpha one\nalpha two\n");
    commit_on(
        &lab,
        "release/2026-08-04",
        "land/x",
        &[("alpha.txt", "alpha one\nalpha 2\n")],
    );
    hand_octopus(
        &lab,
        "release/2026-08-05",
        &["feat/alpha", "feat/beta", "land/x"],
        &[("alpha.txt", "alpha one\nalpha two\n")],
    );
    let kept = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);
    assert_ne!(kept.status.code(), Some(3), "{kept:?}");
    assert_eq!(
        lab::file_at_revision(&lab, "release/2026-08-06", "alpha.txt"),
        "alpha one\nalpha two\n"
    );
    hand_octopus(
        &lab,
        "release/2026-08-07",
        &["feat/beta", "land/x"],
        &[("alpha.txt", "alpha one\nalpha 3\n")],
    );

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-08"]);

    // Then: the cut is refused. land/x's commit replaced feat/alpha's
    // `alpha two` with `alpha 2`, but the candidate holds no `alpha 2`: the
    // reading that carries land/x's own line forward is no evidence that its
    // replacement is here, so it carries nothing, and `alpha two` is lost.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(
        out.contains("alpha.txt:2: added line lost ‹alpha two›"),
        "{out}"
    );
    assert!(out.contains("feat/alpha@"), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

/// The trunk's `f.txt` of the replay rows, and feat/m's: feat/m turns the
/// second `x` into `b`. A shape a search over small files found: the line
/// diff of feat/m's tip and [`REPLAY_RELEASE`] pairs feat/m's `b` with
/// another line, so its line reading loses the `b`, though the release holds
/// feat/m's change.
const REPLAY_TRUNK: &str = "c\n}\nb\nx\nc\nx\n}\nc\n";
const REPLAY_MEMBER: &str = "c\n}\nb\nx\nc\nb\n}\nc\n";
/// feat/m's change, with another change beside it: the first `x` gone and
/// an `x` added at the end, as a clean merge of the two writes it.
const REPLAY_RELEASE: &str = "c\n}\nb\nc\nb\n}\nc\nx\n";

/// release/2026-08-04 cut by knives from feat/m ([`REPLAY_MEMBER`]) and
/// feat/beta; then feat/n, built on the trunk, whose commit writes `n.txt`
/// and gives `f.txt` feat/m's change and its own beside it
/// ([`REPLAY_RELEASE`]), and, `reverted`, then a commit that takes feat/m's
/// change out again; release/2026-08-05, a composition of feat/beta and
/// feat/n. The next cut's output and the lab.
fn cut_over_an_equivalent_change(reverted: bool) -> (std::process::Output, Lab) {
    let lab = lab::trunk_with(&[("f.txt", REPLAY_TRUNK)]);
    lab.branch("feat/m", "f.txt", REPLAY_MEMBER);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    commit_on(
        &lab,
        "main@origin",
        "feat/n",
        &[("f.txt", REPLAY_RELEASE), ("n.txt", "n\n")],
    );
    if reverted {
        commit_on(
            &lab,
            "feat/n",
            "feat/n",
            &[("f.txt", "c\n}\nb\nc\nx\n}\nc\nx\n")],
        );
    }
    lab.octopus("release/2026-08-05", "feat/beta", "feat/n");
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);
    (output, lab)
}

#[test]
fn a_recorded_member_whose_change_the_cut_holds_is_carried_though_its_lines_read_lost() {
    // Given: [`cut_over_an_equivalent_change`], feat/n not reverted.
    // When: the next release is cut from that composition.
    let (output, lab) = cut_over_an_equivalent_change(false);

    // Then: the cut goes ahead. feat/m's own lines read lost: the line diff
    // of its tip and the candidate pairs its `b` with another line. But
    // feat/m's own change from its base, replayed onto the candidate,
    // changes nothing: the candidate holds it, so feat/m is carried, and the
    // cut says so. No commit sits on a recorded write that holds feat/m, so
    // nothing else carries it.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        matches!(output.status.code(), Some(0 | 1)),
        "{stdout}\n{stderr}"
    );
    let out = format!("{stdout}\n{stderr}");
    let carried = format!(
        "feat/m@{}: carried: its own change from ",
        commit_at(&lab, "feat/m").short()
    );
    assert!(out.contains(&carried), "{out}");
    assert!(
        out.contains("replays onto this cut with no change"),
        "{out}"
    );
    assert!(!out.contains("carried as rewritten by"), "{out}");
    let _cut = commit_at(&lab, "release/2026-08-06");
}

#[test]
fn a_recorded_member_whose_equivalent_change_a_member_reverted_stays_lost() {
    // Given: [`cut_over_an_equivalent_change`], feat/n reverted.
    // When: the next release is cut from that composition.
    let (output, _lab) = cut_over_an_equivalent_change(true);

    // Then: the cut is refused. feat/n's first commit holds feat/m's change,
    // but its next commit takes it out: feat/m's change replayed onto the
    // candidate turns the `x` into `b` again, so the candidate does not hold
    // it, however cleanly it applies, and the `b` is lost.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(out.contains("added line lost ‹b›"), "{out}");
    assert!(out.contains("feat/m@"), "{out}");
    assert!(
        !out.contains("replays onto this cut with no change"),
        "{out}"
    );
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

/// The trunk's `path`, a release log or a notes file of the executable-bit
/// rows, and feat/m's: feat/m adds an entry to it and makes it executable.
const LOG_BASE: &str = "## [Unreleased]\n\n### Fixed\n\n- Base.\n\n## [1.0.0]\n\n- Old.\n";
const LOG_MEMBER: &str =
    "## [Unreleased]\n\n### Fixed\n\n- Member.\n- Base.\n\n## [1.0.0]\n\n- Old.\n";

/// release/2026-08-04 cut by knives from feat/m, which adds an entry to the
/// trunk's `path` ([`LOG_BASE`], [`LOG_MEMBER`]) and makes it executable,
/// and feat/beta; then feat/n, built on the trunk, that writes the same
/// entry and `n.txt` and leaves the file's executable bit off;
/// release/2026-08-05, a composition of feat/beta and feat/n. The next
/// cut's output.
fn cut_over_a_lost_executable_bit(path: &str) -> std::process::Output {
    use std::os::unix::fs::PermissionsExt as _;
    let lab = lab::trunk_with(&[(path, LOG_BASE)]);
    lab.jj_work(["new", "main@origin", "-m", "feat/m"]);
    std::fs::write(lab.work_path().join(path), LOG_MEMBER).expect("write feat/m's entry");
    std::fs::set_permissions(
        lab.work_path().join(path),
        std::fs::Permissions::from_mode(0o755),
    )
    .expect("make the file executable");
    lab.jj_work(["bookmark", "create", "feat/m", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    commit_on(
        &lab,
        "main@origin",
        "feat/n",
        &[(path, LOG_MEMBER), ("n.txt", "n\n")],
    );
    lab.octopus("release/2026-08-05", "feat/beta", "feat/n");
    knives_release(&lab, &home, &["cut", "release/2026-08-06"])
}

#[test]
fn a_release_log_whose_executable_bit_the_cut_lacks_stays_lost() {
    // Given: [`cut_over_a_lost_executable_bit`] on `CHANGELOG.md`, a release
    // log whose entry the candidate already holds.
    // When: the next release is cut from that composition.
    let output = cut_over_a_lost_executable_bit("CHANGELOG.md");

    // Then: the cut is refused. The gate's replay is `git merge-tree`, which
    // replays feat/m's whole change, its executable bit included: replayed
    // onto the candidate, it still makes the log executable, so the
    // candidate does not hold it, and the bit is lost.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(out.contains("CHANGELOG.md: "), "{out}");
    assert!(out.contains("executable yes"), "{out}");
    assert!(
        !out.contains("replays onto this cut with no change"),
        "{out}"
    );
}

#[test]
fn a_notes_file_whose_executable_bit_the_cut_lacks_stays_lost() {
    // Given: [`cut_over_a_lost_executable_bit`] on `NOTES.md`, no release
    // log. When: the next release is cut from that composition.
    let output = cut_over_a_lost_executable_bit("NOTES.md");

    // Then: the cut is refused, the bit lost, as for the release log.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(out.contains("NOTES.md: "), "{out}");
    assert!(out.contains("executable yes"), "{out}");
}

/// release/2026-08-04 cut by knives from feat/alpha (`alpha one`, `alpha
/// two`) and feat/beta; side/changed, one commit on that cut that rewrites
/// `alpha two` as `alpha 2`, and side/restored, one commit on it that puts
/// `alpha two` back; land/r, a merge of side/restored and feat/gamma, with
/// side/restored its first parent where `restored_first`, whose resolution
/// writes `alpha 2`; and release/2026-08-05, a composition of feat/beta and
/// land/r, and of side/changed too where `side_listed`. The next cut's
/// output.
fn cut_over_a_side_rewrite_undone(restored_first: bool, side_listed: bool) -> std::process::Output {
    let (lab, home, _) = first_cut_of_alpha("alpha one\nalpha two\n");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    commit_on(
        &lab,
        "release/2026-08-04",
        "side/changed",
        &[("alpha.txt", "alpha one\nalpha 2\n")],
    );
    commit_on(
        &lab,
        "side/changed",
        "side/restored",
        &[("alpha.txt", "alpha one\nalpha two\n")],
    );
    let (first, second) = if restored_first {
        ("side/restored", "feat/gamma")
    } else {
        ("feat/gamma", "side/restored")
    };
    lab.jj_work(["new", first, second, "-m", "land/r merge resolution"]);
    std::fs::write(lab.work_path().join("alpha.txt"), "alpha one\nalpha 2\n")
        .expect("rewrite alpha two in the merge");
    lab.jj_work(["bookmark", "create", "land/r", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    if side_listed {
        hand_octopus(
            &lab,
            "release/2026-08-05",
            &["feat/beta", "side/changed", "land/r"],
            &[],
        );
    } else {
        lab.octopus("release/2026-08-05", "feat/beta", "land/r");
    }
    knives_release(&lab, &home, &["cut", "release/2026-08-06"])
}

/// Asserts that `output`, a cut of [`cut_over_a_side_rewrite_undone`], is
/// refused with `alpha two` lost and nothing carried as rewritten.
fn assert_undone_rewrite_refused(output: &std::process::Output, case: &str) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{case}\n{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(
        out.contains("alpha.txt:2: added line lost ‹alpha two›"),
        "{case}\n{out}"
    );
    assert!(!out.contains("carried as rewritten by"), "{case}\n{out}");
}

#[test]
fn a_side_commit_a_landing_merged_after_it_was_undone_never_carries_the_line() {
    for restored_first in [false, true] {
        // Given: [`cut_over_a_side_rewrite_undone`], side/restored the
        // merge's second parent, then its first.
        // When: the next release is cut from that composition.
        let output = cut_over_a_side_rewrite_undone(restored_first, false);

        // Then: the cut is refused, whatever the merge's parent order.
        // side/changed's rewrite is undone by side/restored, a commit that
        // descends from it on the way to the candidate, and the `alpha 2`
        // the candidate holds is the merge's resolution, no member's
        // commit: nothing carries `alpha two`.
        assert_undone_rewrite_refused(&output, &format!("restored_first={restored_first}"));
    }
}

#[test]
fn a_rewrite_undone_before_its_landing_merge_never_carries_through_a_redundant_parent() {
    for restored_first in [true, false] {
        // Given: [`cut_over_a_side_rewrite_undone`] with side/changed also
        // a parent of the composition, though land/r already holds it.
        // When: the next release is cut from that composition.
        let output = cut_over_a_side_rewrite_undone(restored_first, true);

        // Then: the cut is refused, as without that parent: the extra
        // parent adds no commit, and side/restored still undoes the
        // rewrite on the way to the candidate.
        assert_undone_rewrite_refused(&output, &format!("restored_first={restored_first}"));
    }
}

#[test]
fn a_rewrite_its_landing_put_back_before_a_merge_dropped_the_line_carries_nothing() {
    // Given: release/2026-08-04 cut by knives from feat/alpha (`alpha one`,
    // `alpha two`) and feat/beta; land/r, a commit on that cut that writes
    // `r.txt` and rewrites `alpha two` as `alpha 2`, a commit that puts
    // `alpha two` back, then a merge with feat/gamma whose resolution writes
    // `alpha 2` again; and release/2026-08-05, a composition of feat/beta
    // and land/r.
    let (lab, home, _) = first_cut_of_alpha("alpha one\nalpha two\n");
    commit_on(
        &lab,
        "release/2026-08-04",
        "land/r",
        &[("r.txt", "r\n"), ("alpha.txt", "alpha one\nalpha 2\n")],
    );
    commit_on(
        &lab,
        "land/r",
        "land/r",
        &[("alpha.txt", "alpha one\nalpha two\n")],
    );
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.jj_work([
        "new",
        "land/r",
        "feat/gamma",
        "-m",
        "merge gamma into land/r",
    ]);
    std::fs::write(lab.work_path().join("alpha.txt"), "alpha one\nalpha 2\n")
        .expect("rewrite alpha two in the merge");
    lab.jj_work(["bookmark", "set", "land/r", "-r", "@", "--allow-backwards"]);
    lab.jj_work(["new", "main@origin"]);
    lab.octopus("release/2026-08-05", "feat/beta", "land/r");

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);

    // Then: the cut is refused. land/r's first commit took `alpha two`
    // away, but its next commit put the line back; the merge that took it
    // away again is a resolution, no member's commit.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(
        out.contains("alpha.txt:2: added line lost ‹alpha two›"),
        "{out}"
    );
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

#[test]
fn a_rewrite_a_later_recorded_write_put_back_carries_nothing() {
    // Given: release/2026-08-04 cut by knives from feat/alpha (`alpha one`,
    // `alpha two`) and feat/beta; land/x, one commit on that cut that
    // rewrites `alpha two` as `alpha 2`; release/2026-08-06, cut from
    // release/2026-08-05, made by hand of feat/alpha, feat/beta and land/x,
    // which keeps `alpha two`; then release/2026-08-07, a composition of
    // feat/beta and land/x, which holds land/x's `alpha 2`.
    let (lab, home, _) = first_cut_of_alpha("alpha one\nalpha two\n");
    commit_on(
        &lab,
        "release/2026-08-04",
        "land/x",
        &[("alpha.txt", "alpha one\nalpha 2\n")],
    );
    hand_octopus(
        &lab,
        "release/2026-08-05",
        &["feat/alpha", "feat/beta", "land/x"],
        &[("alpha.txt", "alpha one\nalpha two\n")],
    );
    let kept = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);
    assert_ne!(kept.status.code(), Some(3), "{kept:?}");
    assert_eq!(
        lab::file_at_revision(&lab, "release/2026-08-06", "alpha.txt"),
        "alpha one\nalpha two\n"
    );
    lab.octopus("release/2026-08-07", "feat/beta", "land/x");

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-08"]);

    // Then: the cut is refused. release/2026-08-06, a recorded write that
    // holds land/x's commit, put `alpha two` back over it: that write
    // overrules the commit, so the commit carries nothing, and `alpha two`
    // is lost.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(
        out.contains("alpha.txt:2: added line lost ‹alpha two›"),
        "{out}"
    );
    assert!(out.contains("feat/alpha@"), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

/// release/2026-08-04 cut by knives from feat/alpha (`alpha one`, `alpha
/// two`) and feat/beta; land/r, a commit on that cut that writes `r.txt`
/// and renames `alpha.txt` to `renamed.txt` whole, and, `deleted`, then a
/// commit that deletes `renamed.txt`; release/2026-08-05, a composition of
/// feat/beta and land/r. The next cut's output and the lab.
fn cut_over_a_rename(deleted: bool) -> (std::process::Output, Lab) {
    let (lab, home, _) = first_cut_of_alpha("alpha one\nalpha two\n");
    lab.jj_work(["new", "release/2026-08-04", "-m", "land/r"]);
    std::fs::remove_file(lab.work_path().join("alpha.txt")).expect("remove alpha.txt");
    std::fs::write(
        lab.work_path().join("renamed.txt"),
        "alpha one\nalpha two\n",
    )
    .expect("write renamed.txt");
    std::fs::write(lab.work_path().join("r.txt"), "r\n").expect("write r.txt");
    if deleted {
        lab.jj_work(["new", "-m", "land/r: drop renamed.txt"]);
        std::fs::remove_file(lab.work_path().join("renamed.txt")).expect("remove renamed.txt");
    }
    lab.jj_work(["bookmark", "create", "land/r", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.octopus("release/2026-08-05", "feat/beta", "land/r");
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);
    (output, lab)
}

#[test]
fn a_rename_whose_destination_the_cut_holds_carries_the_lines() {
    // Given: [`cut_over_a_rename`], `renamed.txt` kept.
    // When: the next release is cut from that composition.
    let (output, lab) = cut_over_a_rename(false);

    // Then: the cut goes ahead. land/r's commit took `alpha.txt` away and
    // wrote its lines to `renamed.txt`, which the candidate holds: both
    // lines are carried as rewritten.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        matches!(output.status.code(), Some(0 | 1)),
        "{stdout}\n{stderr}"
    );
    let out = format!("{stdout}\n{stderr}");
    let carried = format!(
        "feat/alpha@{}: 2 line(s) carried as rewritten by land/r@{}",
        commit_at(&lab, "feat/alpha").short(),
        commit_at(&lab, "land/r").short()
    );
    assert!(out.contains(&carried), "{out}");
}

#[test]
fn a_rename_whose_destination_the_cut_lacks_carries_nothing() {
    // Given: [`cut_over_a_rename`], `renamed.txt` deleted by land/r's next
    // commit.
    // When: the next release is cut from that composition.
    let (output, _lab) = cut_over_a_rename(true);

    // Then: the cut is refused. land/r's commit that took `alpha.txt` away
    // wrote its lines to `renamed.txt`, which the candidate does not hold,
    // and the commit that deleted `renamed.txt` changed no line of
    // `alpha.txt`: nothing carries feat/alpha's lines.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(out.contains("feat/alpha@"), "{out}");
    assert!(out.contains("alpha.txt"), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

#[test]
fn a_rewrite_on_a_recorded_write_that_lacks_the_member_never_carries_its_same_bytes() {
    // Given: release/2026-08-04 cut by knives from feat/gamma, which adds
    // `alpha.txt` (`alpha one`, `alpha two`) and `g.txt`, and feat/beta;
    // then feat/alpha, which adds the same `alpha.txt` alone, and
    // release/2026-08-06, cut from feat/alpha, feat/beta and feat/gamma;
    // land/t, one commit on release/2026-08-04, which does not hold
    // feat/alpha, that rewrites `alpha two` as `alpha 2`; and
    // release/2026-08-07, a composition of feat/beta and land/t.
    let lab = Lab::new();
    lab.jj_work(["new", "main@origin", "-m", "feat/gamma"]);
    std::fs::write(lab.work_path().join("alpha.txt"), "alpha one\nalpha two\n")
        .expect("write feat/gamma's alpha.txt");
    std::fs::write(lab.work_path().join("g.txt"), "g\n").expect("write g.txt");
    lab.jj_work(["bookmark", "create", "feat/gamma", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    let older = commit_at(&lab, "release/2026-08-04");
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    hand_octopus(
        &lab,
        "release/2026-08-05",
        &["feat/alpha", "feat/beta", "feat/gamma"],
        &[],
    );
    let second = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);
    assert_ne!(second.status.code(), Some(3), "{second:?}");
    commit_on(
        &lab,
        older.as_str(),
        "land/t",
        &[("alpha.txt", "alpha one\nalpha 2\n")],
    );
    lab.octopus("release/2026-08-07", "feat/beta", "land/t");

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-08"]);

    // Then: the cut is refused. land/t's commit sits on
    // release/2026-08-04, a recorded write that holds feat/gamma, so it
    // carries feat/gamma's `alpha two`; that write does not hold
    // feat/alpha, so the same bytes there are no line of feat/alpha's, and
    // feat/alpha's `alpha two` is lost.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    let (alpha, gamma, landing) = (
        commit_at(&lab, "feat/alpha"),
        commit_at(&lab, "feat/gamma"),
        commit_at(&lab, "land/t"),
    );
    assert!(
        out.contains(&format!(
            "feat/gamma@{}: 1 line(s) carried as rewritten by land/t@{}",
            gamma.short(),
            landing.short()
        )),
        "{out}"
    );
    assert!(
        !out.contains(&format!("feat/alpha@{}: 1 line(s) carried", alpha.short())),
        "{out}"
    );
    assert!(
        out.contains("alpha.txt:2: added line lost ‹alpha two›"),
        "{out}"
    );
}

/// release/2026-08-04 cut by knives from feat/alpha, which removes `old`
/// from the trunk's `f.txt` (`keep`, `old`), and feat/beta; land/c, a
/// commit on that cut that makes `f.txt` a symlink (`symlink`) or writes
/// `c.txt` alone, then a commit that writes `f.txt` as a text file holding
/// `keep` and `old`; release/2026-08-05, a composition of feat/beta and
/// land/c. The next cut's output and the lab.
fn cut_over_a_put_back_on_a_landing(symlink: bool) -> (std::process::Output, Lab) {
    let lab = lab::trunk_with(&[("f.txt", "keep\nold\n")]);
    lab.branch("feat/alpha", "f.txt", "keep\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.jj_work(["new", "release/2026-08-04", "-m", "land/c"]);
    if symlink {
        std::fs::remove_file(lab.work_path().join("f.txt")).expect("remove f.txt");
        std::os::unix::fs::symlink("beta.txt", lab.work_path().join("f.txt"))
            .expect("make f.txt a symlink");
    } else {
        std::fs::write(lab.work_path().join("c.txt"), "c\n").expect("write c.txt");
    }
    lab.jj_work(["new", "-m", "land/c: write f.txt"]);
    if symlink {
        std::fs::remove_file(lab.work_path().join("f.txt")).expect("remove the symlink");
    }
    std::fs::write(lab.work_path().join("f.txt"), "keep\nold\n").expect("write f.txt");
    lab.jj_work(["bookmark", "create", "land/c", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.octopus("release/2026-08-05", "feat/beta", "land/c");
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);
    (output, lab)
}

#[test]
fn a_put_back_by_a_landing_on_a_text_file_carries_the_removed_line() {
    // Given: [`cut_over_a_put_back_on_a_landing`], no symlink.
    // When: the next release is cut from that composition.
    let (output, lab) = cut_over_a_put_back_on_a_landing(false);

    // Then: the cut goes ahead. land/c's second commit's parent holds
    // release/2026-08-04's `f.txt` as text, so its put-back of `old`
    // replaced feat/alpha's removal, and the removal is carried.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        matches!(output.status.code(), Some(0 | 1)),
        "{stdout}\n{stderr}"
    );
    let out = format!("{stdout}\n{stderr}");
    let carried = format!(
        "feat/alpha@{}: 1 line(s) carried as rewritten by land/c@{}",
        commit_at(&lab, "feat/alpha").short(),
        commit_at(&lab, "land/c").short()
    );
    assert!(out.contains(&carried), "{out}");
}

#[test]
fn a_put_back_by_a_landing_on_a_symlink_never_carries_the_removed_line() {
    // Given: [`cut_over_a_put_back_on_a_landing`], `f.txt` a symlink in the
    // second commit's parent.
    // When: the next release is cut from that composition.
    let (output, _lab) = cut_over_a_put_back_on_a_landing(true);

    // Then: the cut is refused. The second commit's parent holds `f.txt`
    // as a symlink, no text that held feat/alpha's removal, so the commit
    // undid nothing of feat/alpha's, and `old` is put back.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(out.contains("removed line put back ‹old›"), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

#[test]
fn a_rewrite_whose_replacement_the_line_reading_misses_stays_lost() {
    // Given: the trunk's `f.txt` ([`REPLAY_TRUNK`] without its second `x`);
    // release/2026-08-04 cut by knives from feat/alpha, which adds
    // `obsolete` there, and feat/beta; land/r, one commit on that cut that
    // replaces `obsolete` with `b`; feat/n, built on the trunk, that moves
    // the first `x` to the end; and release/2026-08-05, a composition of
    // feat/beta, land/r and feat/n, whose `f.txt` is [`REPLAY_RELEASE`].
    let trunk = "c\n}\nb\nx\nc\n}\nc\n";
    let lab = lab::trunk_with(&[("f.txt", trunk)]);
    lab.branch("feat/alpha", "f.txt", "c\n}\nb\nx\nc\nobsolete\n}\nc\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    commit_on(
        &lab,
        "release/2026-08-04",
        "land/r",
        &[("f.txt", REPLAY_MEMBER)],
    );
    lab.branch("feat/n", "f.txt", "c\n}\nb\nc\n}\nc\nx\n");
    hand_octopus(
        &lab,
        "release/2026-08-05",
        &["feat/beta", "land/r", "feat/n"],
        &[("f.txt", REPLAY_RELEASE)],
    );

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);

    // Then: the cut is refused. land/r's commit replaced feat/alpha's
    // `obsolete` with `b`, and the candidate holds that change, but the
    // line reading of land/r's commit against the candidate pairs its `b`
    // with another line and reads it lost. The rule asks the line reading
    // whether the replacement is held and goes no further, so nothing
    // carries `obsolete`: a person reads it, with `--allow-loss`.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let out = format!("{stdout}\n{stderr}");
    assert!(out.contains("added line lost ‹obsolete›"), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

/// The cut's output, its stdout and stderr together.
fn output_text(output: &std::process::Output) -> String {
    format!(
        "exit={:?}\n{}\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// release/2026-08-04 cut by knives from feat/alpha (`alpha one`, `alpha
/// two`) and feat/beta; side/changed, one commit on that cut that rewrites
/// `alpha two` as `alpha 2`; feat/undo, one commit on it that puts `alpha
/// two` back and writes `undo.txt`; land/r, a merge of the two, with
/// side/changed its first parent where `changed_first`, whose resolution
/// writes `alpha 2`; release/2026-08-05, a composition of feat/beta and
/// land/r. The next cut's output.
fn cut_over_an_undo_on_a_merge_parent(changed_first: bool) -> std::process::Output {
    let (lab, home, _) = first_cut_of_alpha("alpha one\nalpha two\n");
    commit_on(
        &lab,
        "release/2026-08-04",
        "side/changed",
        &[("alpha.txt", "alpha one\nalpha 2\n")],
    );
    commit_on(
        &lab,
        "side/changed",
        "feat/undo",
        &[
            ("alpha.txt", "alpha one\nalpha two\n"),
            ("undo.txt", "undo\n"),
        ],
    );
    let (first, second) = if changed_first {
        ("side/changed", "feat/undo")
    } else {
        ("feat/undo", "side/changed")
    };
    lab.jj_work(["new", first, second, "-m", "land/r merge"]);
    std::fs::write(lab.work_path().join("alpha.txt"), "alpha one\nalpha 2\n")
        .expect("rewrite alpha two in the merge");
    lab.jj_work(["bookmark", "create", "land/r", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.octopus("release/2026-08-05", "feat/beta", "land/r");
    knives_release(&lab, &home, &["cut", "release/2026-08-06"])
}

#[test]
fn a_rewrite_undone_on_either_merge_parent_never_carries_the_line() {
    for changed_first in [true, false] {
        // Given: [`cut_over_an_undo_on_a_merge_parent`], side/changed the
        // merge's first parent, then its second.
        // When: the next release is cut from that composition.
        let output = cut_over_an_undo_on_a_merge_parent(changed_first);

        // Then: the cut is refused, whatever the merge's parent order:
        // feat/undo descends from side/changed's rewrite and puts `alpha
        // two` back, and the `alpha 2` the candidate holds is the merge's
        // resolution.
        assert_undone_rewrite_refused(&output, &format!("changed_first={changed_first}"));
    }
}

/// release/2026-08-04 cut by knives from feat/alpha (`alpha one`, `alpha
/// two`) and feat/beta; land/r, a commit on that cut that rewrites `alpha
/// two` as `alpha 2` and writes `r.txt`; feat/colleague, built on it, that
/// puts `alpha two` back, then writes `col.txt`; land/r moved to a merge of
/// the two, land/r's commit its first parent where `own_first`, whose
/// resolution writes `alpha 2`; release/2026-08-05, a composition of
/// feat/beta and land/r. The next cut's output.
fn cut_over_a_colleague_undo(own_first: bool) -> std::process::Output {
    let (lab, home, _) = first_cut_of_alpha("alpha one\nalpha two\n");
    commit_on(
        &lab,
        "release/2026-08-04",
        "land/r",
        &[("alpha.txt", "alpha one\nalpha 2\n"), ("r.txt", "r\n")],
    );
    commit_on(
        &lab,
        "land/r",
        "feat/colleague",
        &[("alpha.txt", "alpha one\nalpha two\n")],
    );
    commit_on(
        &lab,
        "feat/colleague",
        "feat/colleague",
        &[("col.txt", "col\n")],
    );
    let (first, second) = if own_first {
        ("land/r", "feat/colleague")
    } else {
        ("feat/colleague", "land/r")
    };
    lab.jj_work(["new", first, second, "-m", "land/r merges feat/colleague"]);
    std::fs::write(lab.work_path().join("alpha.txt"), "alpha one\nalpha 2\n")
        .expect("rewrite alpha two in the merge");
    lab.jj_work(["bookmark", "set", "land/r", "-r", "@", "--allow-backwards"]);
    lab.jj_work(["new", "main@origin"]);
    lab.octopus("release/2026-08-05", "feat/beta", "land/r");
    knives_release(&lab, &home, &["cut", "release/2026-08-06"])
}

#[test]
fn a_landing_rewrite_a_merged_colleague_undid_never_carries_the_line() {
    for own_first in [true, false] {
        // Given: [`cut_over_a_colleague_undo`], land/r's commit the merge's
        // first parent, then its second.
        // When: the next release is cut from that composition.
        let output = cut_over_a_colleague_undo(own_first);

        // Then: the cut is refused, whatever the merge's parent order:
        // feat/colleague's commit descends from land/r's rewrite and puts
        // `alpha two` back.
        assert_undone_rewrite_refused(&output, &format!("own_first={own_first}"));
    }
}

#[test]
fn a_side_rewrite_a_landing_merged_carries_the_line_on_either_merge_parent() {
    for rewrote_first in [true, false] {
        // Given: release/2026-08-04 cut by knives from feat/alpha (`alpha
        // one`, `alpha two`) and feat/beta; side/rewrote, one commit on that
        // cut that rewrites `alpha two` as `alpha 2`; side/metadata, one
        // commit on that cut that writes `m.txt`; land/r, a merge of the
        // two, side/rewrote its first parent, then its second; and
        // release/2026-08-05, a composition of feat/beta and land/r.
        let (lab, home, _) = first_cut_of_alpha("alpha one\nalpha two\n");
        commit_on(
            &lab,
            "release/2026-08-04",
            "side/rewrote",
            &[("alpha.txt", "alpha one\nalpha 2\n")],
        );
        commit_on(
            &lab,
            "release/2026-08-04",
            "side/metadata",
            &[("m.txt", "m\n")],
        );
        let (first, second) = if rewrote_first {
            ("side/rewrote", "side/metadata")
        } else {
            ("side/metadata", "side/rewrote")
        };
        lab.jj_work(["new", first, second, "-m", "land/r"]);
        lab.jj_work(["bookmark", "create", "land/r", "-r", "@"]);
        lab.jj_work(["new", "main@origin"]);
        lab.octopus("release/2026-08-05", "feat/beta", "land/r");

        // When: the next release is cut from that composition.
        let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);

        // Then: the cut goes ahead, whatever the merge's parent order:
        // side/rewrote's commit is land/r's, through either parent, and
        // nothing undoes it, so `alpha two` is carried as rewritten.
        let out = output_text(&output);
        assert!(
            matches!(output.status.code(), Some(0 | 1)),
            "rewrote_first={rewrote_first}\n{out}"
        );
        let carried = format!(
            "feat/alpha@{}: 1 line(s) carried as rewritten by land/r@{}",
            commit_at(&lab, "feat/alpha").short(),
            commit_at(&lab, "land/r").short()
        );
        assert!(
            out.contains(&carried),
            "rewrote_first={rewrote_first}\n{out}"
        );
    }
}

/// release/2026-08-04 cut by knives from feat/alpha (`alpha one`, `alpha
/// two`) and feat/beta on a trunk whose `base.txt` holds `base`; land/r, a
/// commit on that cut that deletes `alpha.txt` and appends its lines to
/// `base.txt`, and, `reverted`, then a commit that puts `base.txt` back to
/// `base`; release/2026-08-05, a composition of feat/beta and land/r. The
/// next cut's output and the lab.
fn cut_over_a_move_into_an_existing_file(reverted: bool) -> (std::process::Output, Lab) {
    let lab = lab::trunk_with(&[("base.txt", "base\n")]);
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.jj_work(["new", "release/2026-08-04", "-m", "land/r: move alpha"]);
    std::fs::remove_file(lab.work_path().join("alpha.txt")).expect("remove alpha.txt");
    std::fs::write(
        lab.work_path().join("base.txt"),
        "base\nalpha one\nalpha two\n",
    )
    .expect("move alpha's lines into base.txt");
    if reverted {
        lab.jj_work(["new", "-m", "land/r: restore base.txt"]);
        std::fs::write(lab.work_path().join("base.txt"), "base\n").expect("restore base.txt");
    }
    lab.jj_work(["bookmark", "create", "land/r", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.octopus("release/2026-08-05", "feat/beta", "land/r");
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);
    (output, lab)
}

#[test]
fn a_move_into_an_existing_file_the_cut_holds_carries_the_lines() {
    // Given: [`cut_over_a_move_into_an_existing_file`], not reverted.
    // When: the next release is cut from that composition.
    let (output, lab) = cut_over_a_move_into_an_existing_file(false);

    // Then: the cut goes ahead. land/r's commit took `alpha.txt` away and
    // wrote its lines to `base.txt`; the candidate holds that whole change,
    // so both lines are carried as rewritten.
    let out = output_text(&output);
    assert!(matches!(output.status.code(), Some(0 | 1)), "{out}");
    let carried = format!(
        "feat/alpha@{}: 2 line(s) carried as rewritten by land/r@{}",
        commit_at(&lab, "feat/alpha").short(),
        commit_at(&lab, "land/r").short()
    );
    assert!(out.contains(&carried), "{out}");
}

#[test]
fn a_move_into_an_existing_file_a_later_commit_undid_carries_nothing() {
    // Given: [`cut_over_a_move_into_an_existing_file`], reverted.
    // When: the next release is cut from that composition.
    let (output, _lab) = cut_over_a_move_into_an_existing_file(true);

    // Then: the cut is refused. land/r's commit that took `alpha.txt` away
    // wrote its lines into `base.txt`, and the next commit took them out
    // again: the candidate does not hold that commit's whole change, so it
    // carries nothing, and the commit that restored `base.txt` changed no
    // line of `alpha.txt`.
    let out = output_text(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains("feat/alpha@"), "{out}");
    assert!(out.contains("alpha.txt"), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

#[test]
fn a_rename_split_across_commits_reads_as_a_deletion_and_carries() {
    // Given: release/2026-08-04 cut by knives from feat/alpha (`alpha one`,
    // `alpha two`) and feat/beta; land/r, a commit on that cut that deletes
    // `alpha.txt` and writes `r.txt`, a commit that writes `renamed.txt`
    // with `alpha.txt`'s lines, and a commit that deletes `renamed.txt`;
    // release/2026-08-05, a composition of feat/beta and land/r.
    let (lab, home, _) = first_cut_of_alpha("alpha one\nalpha two\n");
    lab.jj_work(["new", "release/2026-08-04", "-m", "land/r: delete alpha"]);
    std::fs::remove_file(lab.work_path().join("alpha.txt")).expect("remove alpha.txt");
    std::fs::write(lab.work_path().join("r.txt"), "r\n").expect("write r.txt");
    lab.jj_work(["new", "-m", "land/r: add renamed"]);
    std::fs::write(
        lab.work_path().join("renamed.txt"),
        "alpha one\nalpha two\n",
    )
    .expect("write renamed.txt");
    lab.jj_work(["new", "-m", "land/r: drop renamed"]);
    std::fs::remove_file(lab.work_path().join("renamed.txt")).expect("remove renamed.txt");
    lab.jj_work(["bookmark", "create", "land/r", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.octopus("release/2026-08-05", "feat/beta", "land/r");

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);

    // Then: the cut goes ahead. Each commit is read by its own change: the
    // first deleted `alpha.txt` and wrote `r.txt`, and the candidate holds
    // that whole change, so it carries feat/alpha's lines as deleted. The
    // commits that wrote and deleted `renamed.txt` changed no line of
    // `alpha.txt`, and no reading of separate commits pairs a deletion with
    // a later addition as one move.
    let out = output_text(&output);
    assert!(matches!(output.status.code(), Some(0 | 1)), "{out}");
    assert!(
        out.contains(&format!(
            "feat/alpha@{}: 2 line(s) carried as rewritten by land/r@",
            commit_at(&lab, "feat/alpha").short()
        )),
        "{out}"
    );
}

#[test]
fn a_deletion_whose_commit_also_wrote_a_file_a_later_commit_removed_stays_lost() {
    // Given: release/2026-08-04 cut by knives from feat/alpha (`alpha one`,
    // `alpha two`) and feat/beta; land/r, a commit on that cut that deletes
    // `alpha.txt` and writes an unrelated `scratch.txt`, then a commit that
    // deletes `scratch.txt`; release/2026-08-05, a composition of feat/beta
    // and land/r.
    let (lab, home, _) = first_cut_of_alpha("alpha one\nalpha two\n");
    lab.jj_work(["new", "release/2026-08-04", "-m", "land/r: delete alpha"]);
    std::fs::remove_file(lab.work_path().join("alpha.txt")).expect("remove alpha.txt");
    std::fs::write(lab.work_path().join("scratch.txt"), "scratch\n").expect("write scratch.txt");
    lab.jj_work(["new", "-m", "land/r: drop scratch"]);
    std::fs::remove_file(lab.work_path().join("scratch.txt")).expect("remove scratch.txt");
    lab.jj_work(["bookmark", "create", "land/r", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.octopus("release/2026-08-05", "feat/beta", "land/r");

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);

    // Then: the cut is refused, a refusal the rule makes on purpose. The
    // deleting commit's whole change is not held, since the candidate
    // lacks its `scratch.txt`, and nothing tells an unrelated file from
    // the place the deleted lines moved to: a person reads it, with
    // `--allow-loss`.
    let out = output_text(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains("feat/alpha@"), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

#[test]
fn a_rewrite_a_later_commit_of_its_landing_rewrote_again_stays_lost() {
    // Given: release/2026-08-04 cut by knives from feat/alpha (`alpha one`,
    // `alpha two`) and feat/beta; land/r, a commit on that cut that rewrites
    // `alpha two` as `alpha 2` and writes `r.txt`, then a commit that
    // rewrites `alpha 2` as `alpha 3`; release/2026-08-05, a composition of
    // feat/beta and land/r.
    let (lab, home, _) = first_cut_of_alpha("alpha one\nalpha two\n");
    commit_on(
        &lab,
        "release/2026-08-04",
        "land/r",
        &[("alpha.txt", "alpha one\nalpha 2\n"), ("r.txt", "r\n")],
    );
    commit_on(
        &lab,
        "land/r",
        "land/r",
        &[("alpha.txt", "alpha one\nalpha 3\n")],
    );
    lab.octopus("release/2026-08-05", "feat/beta", "land/r");

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);

    // Then: the cut is refused, a refusal the rule makes on purpose. The
    // first commit's replacement `alpha 2` is not held, and the second
    // commit's parent no longer holds `alpha two`, so neither commit is
    // evidence for it: a person reads the fixup, with `--allow-loss`.
    let out = output_text(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains("alpha.txt:2: added line lost ‹alpha two›"),
        "{out}"
    );
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

/// The trunk's `CHANGELOG.md` of the release-log rows: an `[Unreleased]`
/// section with the lines of `unreleased`, then a released section whose
/// first entry is `- Retry missing jobs.`.
fn changelog(unreleased: &[&str]) -> String {
    let mut text = String::from("## [Unreleased]\n\n### Fixed\n\n");
    for line in unreleased {
        text.push_str(line);
        text.push('\n');
    }
    text.push_str("- Keep unrelated fixes.\n\n## [1.0.0]\n\n### Changed\n\n");
    text.push_str("- Retry missing jobs.\n- Remove old jobs.\n");
    text
}

/// release/2026-08-04 cut by knives from feat/alpha, which adds `- Retry
/// missing jobs.` to the trunk's `[Unreleased]` ([`changelog`]), and
/// feat/beta; feat/n, built on the trunk, that adds `- Report failed jobs.`
/// there instead, or, `kept`, both entries, and writes `n.txt`;
/// release/2026-08-05, a composition of feat/beta and feat/n. The next
/// cut's output.
fn cut_over_a_release_log_entry(kept: bool) -> std::process::Output {
    let lab = lab::trunk_with(&[("CHANGELOG.md", changelog(&[]).as_str())]);
    let member = changelog(&["- Retry missing jobs."]);
    lab.branch("feat/alpha", "CHANGELOG.md", &member);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    let other = if kept {
        changelog(&["- Retry missing jobs.", "- Report failed jobs."])
    } else {
        changelog(&["- Report failed jobs."])
    };
    commit_on(
        &lab,
        "main@origin",
        "feat/n",
        &[("CHANGELOG.md", other.as_str()), ("n.txt", "n\n")],
    );
    lab.octopus("release/2026-08-05", "feat/beta", "feat/n");
    knives_release(&lab, &home, &["cut", "release/2026-08-06"])
}

#[test]
fn a_release_log_entry_held_only_in_a_released_section_stays_lost() {
    // Given: [`cut_over_a_release_log_entry`], feat/n's entry alone.
    // When: the next release is cut from that composition.
    let output = cut_over_a_release_log_entry(false);

    // Then: the cut is refused. The candidate's `[Unreleased]` lacks
    // feat/alpha's entry, and the same words under `[1.0.0]` are an older
    // entry: feat/alpha's change replayed onto the candidate conflicts, as
    // `git merge-tree` reads it, so nothing carries the entry.
    let out = output_text(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains("added line lost ‹- Retry missing jobs.›"),
        "{out}"
    );
    assert!(
        !out.contains("replays onto this cut with no change"),
        "{out}"
    );
}

#[test]
fn a_release_log_entry_held_beside_another_in_the_unreleased_section_is_carried() {
    // Given: [`cut_over_a_release_log_entry`], both entries.
    // When: the next release is cut from that composition.
    let output = cut_over_a_release_log_entry(true);

    // Then: the cut goes ahead: the candidate's `[Unreleased]` holds
    // feat/alpha's entry.
    let out = output_text(&output);
    assert!(matches!(output.status.code(), Some(0 | 1)), "{out}");
}

/// release/2026-08-04 cut by knives from feat/alpha (`alpha one`, `alpha
/// two`) and feat/beta; land/r, one commit on that cut that rewrites `alpha
/// two` as `alpha 2`; release/2026-08-06 cut from feat/beta and land/r;
/// release/2026-08-08 cut from feat/alpha and feat/beta with `--allow-drop`
/// for land/r, which holds `alpha two` again; then feat/m, one commit that
/// adds `m.txt`, on release/2026-08-06 or, `stacked`, on land/r; and
/// release/2026-08-09, a composition of feat/beta and feat/m. The next cut's
/// output and the lab.
fn cut_over_a_rewrite_a_later_cut_dropped(stacked: bool) -> (std::process::Output, Lab) {
    let (lab, home, _) = first_cut_of_alpha("alpha one\nalpha two\n");
    commit_on(
        &lab,
        "release/2026-08-04",
        "land/r",
        &[("alpha.txt", "alpha one\nalpha 2\n")],
    );
    hand_octopus(&lab, "release/2026-08-05", &["feat/beta", "land/r"], &[]);
    let second = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);
    assert_ne!(second.status.code(), Some(3), "{second:?}");
    let older = commit_at(&lab, "release/2026-08-06");
    let landing = commit_at(&lab, "land/r");
    hand_octopus(
        &lab,
        "release/2026-08-07",
        &["feat/alpha", "feat/beta"],
        &[],
    );
    let third = knives_release(
        &lab,
        &home,
        &[
            "cut",
            "release/2026-08-08",
            "--allow-drop",
            landing.as_str(),
        ],
    );
    assert_ne!(third.status.code(), Some(3), "{third:?}");
    assert_eq!(
        lab::file_at_revision(&lab, "release/2026-08-08", "alpha.txt"),
        "alpha one\nalpha two\n"
    );
    let base = if stacked { "land/r" } else { older.as_str() };
    commit_on(&lab, base, "feat/m", &[("m.txt", "m\n")]);
    hand_octopus(&lab, "release/2026-08-09", &["feat/beta", "feat/m"], &[]);
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-10"]);
    (output, lab)
}

#[test]
fn a_rewrite_a_later_cut_dropped_never_carries_through_a_member_built_on_an_older_cut() {
    // Given: [`cut_over_a_rewrite_a_later_cut_dropped`], feat/m on
    // release/2026-08-06.
    // When: the next release is cut from that composition.
    let (output, _lab) = cut_over_a_rewrite_a_later_cut_dropped(false);

    // Then: the cut is refused. land/r's commit is held by
    // release/2026-08-06, a recorded write in feat/m's own history, so it
    // is not feat/m's commit; and release/2026-08-08, a later recorded
    // write, lists feat/alpha and holds `alpha two` without that commit.
    // feat/m's own commit changed only `m.txt`, so `alpha two` is lost.
    let out = output_text(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains("alpha.txt:2: added line lost ‹alpha two›"),
        "{out}"
    );
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

#[test]
fn a_rewrite_a_later_cut_dropped_never_carries_through_a_member_stacked_on_it() {
    // Given: [`cut_over_a_rewrite_a_later_cut_dropped`], feat/m on land/r.
    // When: the next release is cut from that composition.
    let (output, _lab) = cut_over_a_rewrite_a_later_cut_dropped(true);

    // Then: the cut is refused. land/r's commit is in feat/m's history, but
    // release/2026-08-06 held it and release/2026-08-08, a later recorded
    // write that lists feat/alpha, holds `alpha two` without it: the series
    // put the line back over that commit, so it carries nothing.
    let out = output_text(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains("alpha.txt:2: added line lost ‹alpha two›"),
        "{out}"
    );
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

/// The trunk's `lib.js` of the move rows, and the same with `run(value,
/// 2);` after `value = 1`.
const LIB_BASE: &str = "import x\nvalue = 1\nlog()\n";
const LIB_MOVED: &str = "import x\nvalue = 1\nrun(value, 2);\nlog()\n";

/// release/2026-08-04 cut by knives from feat/alpha, which adds `alpha.txt`
/// holding `run(value, 2);`, and feat/beta, on a trunk whose `lib.js` is
/// [`LIB_BASE`]; land/r, a commit on that cut that deletes `alpha.txt` and
/// moves its line into `lib.js` ([`LIB_MOVED`]), then, where `later` is
/// given, a commit that writes `lib.js` as `later`; release/2026-08-05, a
/// composition of feat/beta and land/r. The next cut's output and the lab.
fn cut_over_a_move_into_lib(later: Option<&str>) -> (std::process::Output, Lab) {
    let lab = lab::trunk_with(&[("lib.js", LIB_BASE)]);
    lab.branch("feat/alpha", "alpha.txt", "run(value, 2);\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.jj_work(["new", "release/2026-08-04", "-m", "land/r: move run"]);
    std::fs::remove_file(lab.work_path().join("alpha.txt")).expect("remove alpha.txt");
    std::fs::write(lab.work_path().join("lib.js"), LIB_MOVED).expect("move run into lib.js");
    if let Some(text) = later {
        lab.jj_work(["new", "-m", "land/r: change lib.js"]);
        std::fs::write(lab.work_path().join("lib.js"), text).expect("write lib.js");
    }
    lab.jj_work(["bookmark", "create", "land/r", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.octopus("release/2026-08-05", "feat/beta", "land/r");
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);
    (output, lab)
}

#[test]
fn a_move_the_cut_holds_carries_the_moved_line() {
    // Given: [`cut_over_a_move_into_lib`], no later commit.
    // When: the next release is cut from that composition.
    let (output, lab) = cut_over_a_move_into_lib(None);

    // Then: the cut goes ahead: the candidate holds land/r's whole move.
    let out = output_text(&output);
    assert!(matches!(output.status.code(), Some(0 | 1)), "{out}");
    assert!(
        out.contains(&format!(
            "feat/alpha@{}: 1 line(s) carried as rewritten by land/r@",
            commit_at(&lab, "feat/alpha").short()
        )),
        "{out}"
    );
}

#[test]
fn a_move_whose_line_a_later_commit_commented_out_carries_nothing() {
    // Given: [`cut_over_a_move_into_lib`], a later commit that turns the
    // moved line into `// run(value, 2);`.
    // When: the next release is cut from that composition.
    let (output, _lab) =
        cut_over_a_move_into_lib(Some("import x\nvalue = 1\n// run(value, 2);\nlog()\n"));

    // Then: the cut is refused. The candidate holds the moved line only by
    // its words, inside a comment: a line held only by its words is not
    // held, so land/r's move is not held whole and carries nothing.
    let out = output_text(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains("alpha.txt"), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

#[test]
fn a_move_whose_line_a_later_commit_removed_carries_nothing() {
    // Given: [`cut_over_a_move_into_lib`], a later commit that takes the
    // moved line out of `lib.js`.
    // When: the next release is cut from that composition.
    let (output, _lab) = cut_over_a_move_into_lib(Some(LIB_BASE));

    // Then: the cut is refused: the candidate lacks the moved line.
    let out = output_text(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains("alpha.txt"), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

#[test]
fn a_member_whose_change_merge_tree_conflicts_on_by_its_attributes_stays_lost() {
    // Given: [`cut_over_an_equivalent_change`]'s files, the trunk's
    // `.gitattributes` saying `f.txt merge=binary`: release/2026-08-04 cut by
    // knives from feat/m and feat/beta; feat/n, built on the trunk, whose
    // commit gives `f.txt` feat/m's change and its own beside it;
    // release/2026-08-05, a composition of feat/beta and feat/n.
    let lab = lab::trunk_with(&[
        ("f.txt", REPLAY_TRUNK),
        (".gitattributes", "f.txt merge=binary\n"),
    ]);
    lab.branch("feat/m", "f.txt", REPLAY_MEMBER);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    commit_on(
        &lab,
        "main@origin",
        "feat/n",
        &[("f.txt", REPLAY_RELEASE), ("n.txt", "n\n")],
    );
    lab.octopus("release/2026-08-05", "feat/beta", "feat/n");

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);

    // Then: the cut is refused. `git merge-tree --write-tree
    // --merge-base=<base> <candidate> <feat/m>` merges `f.txt` as binary, as
    // the candidate's attributes say, and reports a conflict: the replay is
    // that command, so it does not carry feat/m, and its `b` is lost.
    let out = output_text(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains("added line lost ‹b›"), "{out}");
    assert!(
        !out.contains("replays onto this cut with no change"),
        "{out}"
    );
}

#[test]
fn a_member_whose_change_the_cut_holds_under_a_renamed_path_is_carried() {
    // Given: the trunk's `f.txt`, thirty distinct lines; release/2026-08-04
    // cut by knives from feat/m, which adds `the member line` at its end,
    // and feat/beta; feat/n, built on the trunk, whose commit renames
    // `f.txt` to `renamed.txt` with feat/m's line in it and writes `n.txt`;
    // release/2026-08-05, a composition of feat/beta and feat/n.
    let context: String = (1..=30).fold(String::new(), |mut text, n| {
        let _ = writeln!(text, "context with distinct number {n:02}");
        text
    });
    let member = format!("{context}the member line\n");
    let lab = lab::trunk_with(&[("f.txt", context.as_str())]);
    lab.branch("feat/m", "f.txt", &member);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.jj_work(["new", "main@origin", "-m", "feat/n"]);
    std::fs::remove_file(lab.work_path().join("f.txt")).expect("remove f.txt");
    std::fs::write(lab.work_path().join("renamed.txt"), &member).expect("write renamed.txt");
    std::fs::write(lab.work_path().join("n.txt"), "n\n").expect("write n.txt");
    lab.jj_work(["bookmark", "create", "feat/n", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.octopus("release/2026-08-05", "feat/beta", "feat/n");

    // When: the next release is cut from that composition.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);

    // Then: the cut goes ahead. feat/m's line reads lost at `f.txt`, but
    // `git merge-tree` finds the rename and replays feat/m's change onto
    // `renamed.txt`, which already holds it: the candidate is unchanged, so
    // feat/m is carried.
    let out = output_text(&output);
    assert!(matches!(output.status.code(), Some(0 | 1)), "{out}");
    assert!(
        out.contains(&format!(
            "feat/m@{}: carried: its own change from ",
            commit_at(&lab, "feat/m").short()
        )),
        "{out}"
    );
}
