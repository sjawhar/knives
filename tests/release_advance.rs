//! `knives release advance`: a member's parent follows its branch.
//!
//! Named parents move first, then all, and a named advance claims nothing about
//! members it never read. A bare advance skips an ambiguous parent, a branch
//! that merges several members and a branch stacked on the release, and under
//! the fixed scheme ignores the release bookmark; `--from` recovers a branch
//! rebuilt with `jj duplicate`, requires exactly one branch and a commit that is
//! a parent. The trunk and the release are refused by name. An advance over a
//! rewrite of the old tip's own lines loses them: it is refused, or with
//! `--allow-loss` records them and keeps the old tip as a loss reference, so
//! the next cut charges none of them; where this repository does not hold the
//! write the old tip is read against, it is refused and names the fetch.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use knives::ids::CommitId;
use knives::jj::Repo;
use lab::{
    Lab, Resolution, adopt, adopted_release, commit_at, conflicts_of, edit_by_hand, extend_branch,
    f_with, file_at_revision, home_after_first_cut, knives_release, operation_ids, release_parents,
    release_test_home, text, trunk_with,
};

#[test]
fn advance_moves_only_the_named_parents_then_all() {
    // Given: both members have advanced. Advancing is a content change beyond
    // any single include, so it moves exactly what was named, and everything
    // only when nothing is.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    let repo = Repo::open(&lab.work).expect("open");
    let old_alpha = repo.resolve_commit("feat/alpha").expect("old alpha");
    let old_beta = repo.resolve_commit("feat/beta").expect("old beta");
    extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha\nmore\n");
    extend_branch(&lab, "feat/beta", "beta.txt", "beta\nmore\n");
    let repo = Repo::open(&lab.work).expect("reopen");
    let new_alpha = repo.resolve_commit("feat/alpha").expect("new alpha");
    let new_beta = repo.resolve_commit("feat/beta").expect("new beta");

    // When: only alpha is advanced by name.
    let output = knives_release(&lab, &home, &["advance", "feat/alpha"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");

    // Then: alpha moved, beta did not.
    let parents = release_parents(&lab, "release/2026-08-04");
    assert!(
        parents.contains(&new_alpha),
        "the named member did not reach its tip: {parents:?}"
    );
    assert!(
        !parents.contains(&old_alpha),
        "the named member's old parent stayed: {parents:?}"
    );
    assert!(
        parents.contains(&old_beta),
        "advance moved an unnamed member: {parents:?}"
    );
    assert_eq!(
        file_at_revision(&lab, "release/2026-08-04", "alpha.txt"),
        "alpha\nmore\n"
    );
    assert!(
        stdout.contains("advanced feat/alpha"),
        "the delta must name what moved: {stdout}"
    );
    let after_named = parents.len();

    // And: a bare advance moves every member that has advanced.
    let output = knives_release(&lab, &home, &["advance"]);
    assert!(output.status.success(), "{output:?}");
    let parents = release_parents(&lab, "release/2026-08-04");
    assert!(
        parents.contains(&new_beta),
        "the bare advance left the advanced member behind: {parents:?}"
    );
    assert!(
        !parents.contains(&old_beta),
        "the bare advance kept the stale parent: {parents:?}"
    );
    assert_eq!(
        parents.len(),
        after_named,
        "a bare advance added or lost a parent: {parents:?}"
    );
    assert!(
        parents.contains(&new_alpha),
        "the bare advance moved the already-advanced member back: {parents:?}"
    );
    assert_eq!(
        file_at_revision(&lab, "release/2026-08-04", "beta.txt"),
        "beta\nmore\n"
    );
}

#[test]
fn a_named_advance_claims_nothing_about_the_members_it_never_read() {
    // Given: one member already at its tip and one that has advanced. A named
    // advance looked only at what it was given, so "every member is at its
    // branch tip" is a fact it is not in a position to state.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    extend_branch(&lab, "feat/beta", "beta.txt", "beta\nmore\n");
    let before = release_parents(&lab, "release/2026-08-04");

    // When: only the member that has not moved is named.
    let output = knives_release(&lab, &home, &["advance", "feat/alpha"]);

    // Then: it reports alpha, stays quiet about beta, and moves nothing.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(
        stdout.contains("feat/alpha is already at its tip"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("every member of"),
        "a named advance claimed the sweep only a bare advance performs: {stdout}"
    );
    assert_eq!(release_parents(&lab, "release/2026-08-04"), before);
}

#[test]
fn a_bare_advance_with_an_ambiguous_parent_changes_nothing() {
    // Given: one released parent with two advanced branches descending from it.
    // A bare advance promises every advanced member; advancing some while
    // skipping the ambiguous one would report success on a composition nobody
    // asked for.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    let released = commit_at(&lab, "feat/alpha");
    lab.jj_work(["new", "feat/alpha", "-m", "alpha follow-up"]);
    std::fs::write(lab.work.join("alpha.txt"), "alpha\nmore\n").expect("extend alpha");
    lab.jj_work(["bookmark", "set", "feat/alpha", "-r", "@"]);
    lab.jj_work(["new", released.as_str(), "-m", "rival follow-up"]);
    std::fs::write(lab.work.join("rival.txt"), "rival\n").expect("write rival");
    lab.jj_work(["bookmark", "create", "feat/rival", "-r", "@"]);
    lab.jj_work(["new"]);
    let before = release_parents(&lab, "release/2026-08-04");

    let output = knives_release(&lab, &home, &["advance"]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    assert!(stdout.contains("nothing advanced"), "{stdout}");
    assert!(
        stdout.contains("several advanced branches")
            && stdout.contains("feat/alpha")
            && stdout.contains("feat/rival"),
        "the refusal must name the branches it could not choose between: {stdout}"
    );
    assert_eq!(
        release_parents(&lab, "release/2026-08-04"),
        before,
        "an ambiguous bare advance mutated the release"
    );
}

#[test]
fn a_bare_advance_skips_a_branch_that_merges_several_members() {
    // Given: two released members, and a third branch built by merging both of
    // their released tips directly -- the shape of an integration branch built
    // across several former members, or of a member rebuilt with `jj
    // duplicate`, whose new tip has no ancestry back to its own stale parent
    // but happens to leave some *other* branch still reachable from it. Its
    // current tip descends from both stale parents, so each parent's ancestry
    // search finds it as the sole successor; deduping that result would
    // silently fold two distinct members into one.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    let old_alpha = commit_at(&lab, "feat/alpha");
    let old_beta = commit_at(&lab, "feat/beta");
    let before = release_parents(&lab, "release/2026-08-04");
    assert!(
        before.contains(&old_alpha) && before.contains(&old_beta),
        "{before:?}"
    );
    lab.jj_work([
        "new",
        "feat/alpha",
        "feat/beta",
        "-m",
        "consolidated across both",
    ]);
    std::fs::write(lab.work.join("consolidated.txt"), "consolidated\n")
        .expect("write consolidated content");
    lab.jj_work(["bookmark", "create", "feat/consolidated", "-r", "@"]);
    lab.jj_work(["new"]);

    let output = knives_release(&lab, &home, &["advance"]);

    // Then: a branch whose history merges two members is not a candidate for
    // a bare advance, which would read it as the successor of each; it is
    // named, with the verb that takes it by name (`include`, beside the members
    // it merges), and nothing moves. The release is left exactly as it was.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(
        stdout.contains(
            "demo: feat/consolidated's history carries merges of lines release/2026-08-04 \
             already carries; a bare advance leaves it alone: include it by name\n"
        ),
        "the merging branch must be named and skipped: {stdout}"
    );
    assert_eq!(
        release_parents(&lab, "release/2026-08-04"),
        before,
        "an overreaching bare advance mutated the release"
    );
}

#[test]
fn advance_from_recovers_a_branch_rebuilt_with_jj_duplicate() {
    // Given: two released members, then feat/alpha rebuilt the way `jj
    // duplicate` rebuilds a branch onto a new base -- same content, a fresh
    // change id sharing no ancestry with the commit the release still carries.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    let old_alpha = commit_at(&lab, "feat/alpha");
    let old_beta = commit_at(&lab, "feat/beta");
    lab.jj_work(["new", "main", "-m", "alpha rebuilt onto a new base"]);
    std::fs::write(lab.work.join("alpha.txt"), "alpha\n").expect("rebuild alpha content");
    lab.jj_work([
        "bookmark",
        "set",
        "feat/alpha",
        "-r",
        "@",
        "--allow-backwards",
    ]);
    lab.jj_work(["new"]);
    let rebuilt_alpha = commit_at(&lab, "feat/alpha");
    assert_ne!(
        rebuilt_alpha, old_alpha,
        "the rebuild must be a fresh commit"
    );

    // When: nothing can pair the rebuilt branch with its parent — no ancestry, no
    // shared change id, and (the cut's own record removed) no name on file — a
    // plain named advance is refused, not guessed at.
    std::fs::remove_dir_all(home.path().join("ledger")).expect("forget the cut record");
    let plain = knives_release(&lab, &home, &["advance", "feat/alpha"]);
    let plain_stdout = String::from_utf8_lossy(&plain.stdout);
    assert_eq!(plain.status.code(), Some(3), "{plain_stdout}");
    assert!(
        plain_stdout.contains("carries no parent of feat/alpha"),
        "{plain_stdout}"
    );

    // But naming the exact old parent it replaces succeeds.
    let output = knives_release(
        &lab,
        &home,
        &["advance", "feat/alpha", "--from", old_alpha.as_str()],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("advanced feat/alpha"), "{stdout}");
    let parents = release_parents(&lab, "release/2026-08-04");
    assert!(
        parents.contains(&rebuilt_alpha),
        "the rebuilt branch did not land: {parents:?}"
    );
    assert!(
        !parents.contains(&old_alpha),
        "the old parent stayed: {parents:?}"
    );
    assert!(
        parents.contains(&old_beta),
        "an unrelated member moved too: {parents:?}"
    );
    assert_eq!(parents.len(), 2, "{parents:?}");
}

#[test]
fn advance_from_requires_exactly_one_branch() {
    // Given: --from asserts one specific mapping. More than one named branch
    // makes that assertion ambiguous, so it is refused before touching
    // anything, not applied to the first branch and silently ignored for
    // the rest.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    let old_alpha = commit_at(&lab, "feat/alpha");
    let before = release_parents(&lab, "release/2026-08-04");

    let output = knives_release(
        &lab,
        &home,
        &[
            "advance",
            "feat/alpha",
            "feat/beta",
            "--from",
            old_alpha.as_str(),
        ],
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(2), "{stdout}");
    assert!(stdout.contains("give exactly one branch"), "{stdout}");
    assert_eq!(
        release_parents(&lab, "release/2026-08-04"),
        before,
        "a rejected --from still mutated the release"
    );
}

#[test]
fn advance_from_refuses_when_the_named_commit_is_not_a_parent() {
    // Given: feat/alpha rebuilt onto a new base (so it is not already at its
    // released tip), and --from naming a commit that never was a member --
    // not even its own true old parent.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let stray = commit_at(&lab, "feat/gamma");
    lab.jj_work(["new", "main", "-m", "alpha rebuilt onto a new base"]);
    std::fs::write(lab.work.join("alpha.txt"), "alpha\n").expect("rebuild alpha content");
    lab.jj_work([
        "bookmark",
        "set",
        "feat/alpha",
        "-r",
        "@",
        "--allow-backwards",
    ]);
    lab.jj_work(["new"]);
    let before = release_parents(&lab, "release/2026-08-04");

    let output = knives_release(
        &lab,
        &home,
        &["advance", "feat/alpha", "--from", stray.as_str()],
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    assert!(
        stdout.contains("is not a parent of release/2026-08-04"),
        "{stdout}"
    );
    assert!(
        stdout.contains("knives release include feat/alpha"),
        "{stdout}"
    );
    assert_eq!(
        release_parents(&lab, "release/2026-08-04"),
        before,
        "a refused --from still mutated the release"
    );
}

#[test]
fn a_bare_advance_under_the_fixed_scheme_ignores_the_release_bookmark() {
    // Given: a fixed release branch, whose own bookmark descends from every
    // member parent. A bare advance looks for bookmarks that moved past a
    // parent, so the release is the one bookmark it must never count as one:
    // "advancing" a member onto the release commit would make the release its
    // own member, and under this scheme the name never changes to reveal it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = tempfile::tempdir().expect("create config home");
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.demo]\nupstream = \"{}\"\norigin = \"https://forge.invalid/acme/work.git\"\nrelease_branch = \"integration\"\n",
            lab.upstream.display(),
        ),
    )
    .expect("write fixed-scheme registry");
    let consumer = tempfile::tempdir().expect("create local consumer");
    std::fs::write(
        home.path().join("local-consumer"),
        consumer.path().display().to_string(),
    )
    .expect("write local consumer fixture path");
    let first = knives_release(&lab, &home, &["cut"]);
    let released = Repo::open(&lab.work)
        .expect("open first fixed cut")
        .resolve_commit("integration")
        .unwrap_or_else(|error| panic!("first fixed cut was not named: {error}\n{first:?}"));
    extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha\nmore\n");
    let advanced_alpha = commit_at(&lab, "feat/alpha");

    let output = knives_release(&lab, &home, &["advance"]);

    // Then: the member moved to its branch tip, and the release bookmark was
    // not mistaken for a branch that carries it.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("advanced feat/alpha"), "{stdout}");
    let parents = release_parents(&lab, "integration");
    assert!(parents.contains(&advanced_alpha), "{parents:?}");
    assert!(
        !parents.contains(&released),
        "the release bookmark was treated as a member's successor: {parents:?}"
    );
    assert_eq!(
        file_at_revision(&lab, "integration", "alpha.txt"),
        "alpha\nmore\n"
    );
}

#[test]
fn a_bare_advance_ignores_a_branch_stacked_on_the_release() {
    // Given: a cut, and a branch somebody built on top of it — #4's third loss
    // mode's shape, and the reason `reap` refuses cuts with local descendants.
    // Such a branch descends from every member, so ancestry alone calls it their
    // advanced tip; advancing onto it would fold work nobody included into the
    // release and put the old cut in the new cut's own ancestry.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    let before = release_parents(&lab, "release/2026-08-04");
    lab.jj_work(["new", "release/2026-08-04", "-m", "stacked on the cut"]);
    std::fs::write(lab.work.join("stacked.txt"), "stacked\n").expect("write stacked content");
    lab.jj_work(["bookmark", "create", "feat/stacked", "-r", "@"]);
    lab.jj_work(["new"]);

    let output = knives_release(&lab, &home, &["advance"]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(
        stdout.contains("every member of release/2026-08-04 is at its branch tip"),
        "a branch stacked on the release is not an advanced member: {stdout}"
    );
    assert_eq!(
        release_parents(&lab, "release/2026-08-04"),
        before,
        "the bare advance folded a stacked branch into the release"
    );

    // And: the plan says what the branch actually is, rather than advising the
    // verb that refuses it.
    let plan = knives_release(&lab, &home, &[]);
    let planned = String::from_utf8_lossy(&plan.stdout);
    assert!(
        planned.contains("feat/stacked is stacked on release/2026-08-04"),
        "the plan called a stacked branch an advanced member: {planned}"
    );
}

#[test]
fn advancing_a_named_stacked_branch_is_refused() {
    // Given: the same stacked branch, named outright. Honouring it would make
    // the release contain its own predecessor, so it is answered, not improvised.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    let before = release_parents(&lab, "release/2026-08-04");
    lab.jj_work(["new", "release/2026-08-04", "-m", "stacked on the cut"]);
    std::fs::write(lab.work.join("stacked.txt"), "stacked\n").expect("write stacked content");
    lab.jj_work(["bookmark", "create", "feat/stacked", "-r", "@"]);
    lab.jj_work(["new"]);

    let output = knives_release(&lab, &home, &["advance", "feat/stacked"]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    assert!(
        stdout.contains("feat/stacked is stacked on release/2026-08-04"),
        "the refusal must say what is wrong with the branch: {stdout}"
    );
    assert_eq!(
        release_parents(&lab, "release/2026-08-04"),
        before,
        "the refusal still moved a parent"
    );
}

#[test]
fn advance_refuses_the_trunk_and_the_release_by_name() {
    // Given: a cut. A bare advance never treats the trunk or a release bookmark
    // as a branch that carries a member, and naming one must not reach the mover
    // it is kept away from: a member advanced onto the trunk gives the release a
    // second base, and one advanced onto a release makes it carry a whole cut.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    let before = release_parents(&lab, "release/2026-08-04");

    for named in ["main", "release/2026-08-04"] {
        let output = knives_release(&lab, &home, &["advance", named]);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.code(), Some(3), "{named}: {stdout}");
        assert!(
            stdout.contains("is the trunk or a release name"),
            "{named} must be refused as unadvanceable: {stdout}"
        );
        assert_eq!(
            release_parents(&lab, "release/2026-08-04"),
            before,
            "advancing {named} moved a parent"
        );
    }
}

/// The dated release every test below starts from.
const RELEASE: &str = "release/2026-08-04";

/// The fork's ledger entries, read anew.
fn entries(home: &tempfile::TempDir) -> Vec<knives::ledger::Entry> {
    knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries
}

/// The newest entry of the fork's ledger.
fn newest_event(home: &tempfile::TempDir) -> knives::ledger::Entry {
    entries(home).pop().expect("a ledger entry")
}

/// [`RELEASE`], the first cut of `feat/alpha` (`alpha one`, `alpha two`)
/// and `feat/beta`; then a commit on `feat/alpha` that rewrites `alpha two`.
/// Returns the lab, its home and `feat/alpha`'s old tip, the cut's member.
fn alpha_rewritten_after_the_first_cut() -> (Lab, tempfile::TempDir, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    let old = commit_at(&lab, "feat/alpha");
    extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha one\nalpha TWO\n");
    (lab, home, old)
}

#[test]
fn an_advance_over_a_rewrite_of_its_old_tips_lines_is_refused_and_writes_nothing() {
    // Given: [`alpha_rewritten_after_the_first_cut`].
    let (lab, home, old) = alpha_rewritten_after_the_first_cut();
    let (release, before) = (commit_at(&lab, RELEASE), entries(&home).len());

    // When: `feat/alpha` is advanced with no `--allow-loss`.
    let output = knives_release(&lab, &home, &["advance", "feat/alpha"]);

    // Then: refused, naming `alpha two` under the old tip and the remedy
    // `--allow-loss`; the release and the ledger are as they were.
    let out = text(&output);
    let refusal = format!(
        "demo: refusing to write {RELEASE}: alpha.txt would lose feat/alpha@{}'s lines; nothing \
         written",
        old.short()
    );
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains(&refusal), "{out}");
    assert!(out.contains("alpha two"), "{out}");
    assert!(out.contains("--allow-loss"), "{out}");
    assert_eq!(commit_at(&lab, RELEASE), release, "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn an_advance_records_its_old_tips_lost_lines_so_a_cut_charges_none_and_a_later_loss_is_refused() {
    // Given: [`alpha_rewritten_after_the_first_cut`].
    let (lab, home, old) = alpha_rewritten_after_the_first_cut();
    let new = commit_at(&lab, "feat/alpha");

    // When: `feat/alpha` is advanced with `--allow-loss <reason>`.
    let reason = "review: feat/alpha rewrote alpha two";
    let advanced = knives_release(
        &lab,
        &home,
        &["advance", "feat/alpha", "--allow-loss", reason],
    );

    // Then: written; its event records `alpha.txt` lost for the old tip with
    // the reason, and keeps the old tip as a loss reference, in neither its
    // evidence nor its parents.
    assert_eq!(advanced.status.code(), Some(0), "{}", text(&advanced));
    assert!(release_parents(&lab, RELEASE).contains(&new));
    let edit = newest_event(&home);
    let lost = format!(
        "; lost: alpha.txt (feat/alpha@{}: 1 line(s)); why lost: {reason}",
        old.short()
    );
    let old_sha = old.as_str();
    assert!(
        edit.text.starts_with(&format!("edited {RELEASE} as ")),
        "{edit:?}"
    );
    assert!(edit.text.contains(&lost), "{edit:?}");
    assert_eq!(edit.loss_references, [old_sha], "{edit:?}");
    assert!(!edit.evidence.iter().any(|sha| sha == old_sha), "{edit:?}");
    assert!(
        !edit.parents.iter().any(|parent| parent.commit == old_sha),
        "{edit:?}"
    );

    // When: a fix by hand changes no member parent and is adopted.
    let advanced_commit = commit_at(&lab, RELEASE);
    let parents = release_parents(&lab, RELEASE);
    edit_by_hand(&lab, RELEASE, &[("fix.txt", "a fix by hand\n")]);
    let repaired = commit_at(&lab, RELEASE);
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", RELEASE, "--why", "review: unrelated fix"],
    );

    // Then: the adopt records that commit, replacing the advance, and the
    // old tip stays outside the member parents.
    let out = text(&adopted);
    assert_eq!(adopted.status.code(), Some(0), "{out}");
    let adoption = newest_event(&home);
    assert_eq!(
        adoption.evidence.first().map(String::as_str),
        Some(repaired.as_str()),
        "{adoption:?}"
    );
    assert!(
        adoption.text.contains(&format!(
            "adopted: replaces the recorded edit {}",
            advanced_commit.short()
        )),
        "{adoption:?}"
    );
    assert_eq!(release_parents(&lab, RELEASE), parents, "{out}");
    assert!(!parents.contains(&old), "{parents:?}");

    // When: the next release is cut, with no flag.
    let cut = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: it is cut, and no line of the old tip is charged again.
    let out = text(&cut);
    assert!(cut.status.success(), "{out}");
    assert!(!out.contains("alpha two"), "{out}");
    assert!(!out.contains("--allow-loss"), "{out}");
    assert!(!out.contains("--allow-drop"), "{out}");
    let recorded = newest_event(&home);
    assert!(
        recorded.text.starts_with("cut release/2026-08-05 as "),
        "{recorded:?}"
    );
    assert!(!recorded.text.contains("; lost: "), "{recorded:?}");
    assert_eq!(
        release_parents(&lab, "release/2026-08-05"),
        parents,
        "{out}"
    );

    // When: `feat/alpha` moves on again, rewriting `alpha one`, a line of the
    // old tip that its new tip still holds, and is advanced with no
    // `--allow-loss`.
    extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha ONE\nalpha TWO\n");
    let (release, before) = (commit_at(&lab, "release/2026-08-05"), entries(&home).len());
    let later = knives_release(&lab, &home, &["advance", "feat/alpha"]);

    // Then: refused, naming `alpha one`, never `alpha two`, which the first
    // advance recorded; nothing is written.
    let out = text(&later);
    assert_eq!(later.status.code(), Some(3), "{out}");
    assert!(out.contains("alpha one"), "{out}");
    assert!(!out.contains("alpha two"), "{out}");
    assert_eq!(commit_at(&lab, "release/2026-08-05"), release, "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

/// Record an edit event of [`RELEASE`] in `home`'s ledger at `absent`, a
/// commit this repository does not hold, that lists `members` (each a
/// branch and its commit): the newest write, as another clone's write that
/// this one never fetched.
fn record_absent_write(
    (lab, home): (&Lab, &tempfile::TempDir),
    absent: &CommitId,
    members: &[(&str, CommitId)],
) {
    let provenance: Vec<(String, CommitId)> = members
        .iter()
        .map(|(branch, member)| ((*branch).to_owned(), member.clone()))
        .collect();
    let event_text = format!(
        "edited {RELEASE} as {} (change zzzzzzzzzzzz) with {} parent(s): included feat/gamma; \
         parents: {}",
        absent.short(),
        provenance.len(),
        knives::release_model::members_event_text(&provenance)
    );
    knives::ledger::Scribe::new(
        knives::ledger::Ledger::at(home.path().join("ledger").join("demo")),
        knives::ids::UpstreamName::new("demo"),
        lab.work.clone(),
        "fixture".to_owned(),
    )
    .record(&knives::ledger::Draft {
        evidence: std::iter::once(absent)
            .chain(members.iter().map(|(_, member)| member))
            .map(|commit| commit.as_str().to_owned())
            .collect(),
        parents: members
            .iter()
            .map(|(branch, member)| knives::ledger::RecordedParent {
                commit: member.as_str().to_owned(),
                branches: vec![(*branch).to_owned()],
            })
            .collect(),
        ..knives::ledger::Draft::event(Some(RELEASE), event_text, None)
    })
    .expect("append the edit event");
}

#[test]
fn an_advance_whose_old_tips_reference_this_clone_lacks_is_refused_naming_its_fetch() {
    // Given: [`alpha_rewritten_after_the_first_cut`], and a newer write of
    // the release that lists the old tip, recorded at a commit this
    // repository does not hold.
    let (lab, home, old) = alpha_rewritten_after_the_first_cut();
    let absent = CommitId::new("f".repeat(40));
    assert!(
        Repo::open(&lab.work)
            .expect("open the work checkout")
            .resolve_commit(absent.as_str())
            .is_err(),
        "fixture: the write is absent"
    );
    let members = [
        ("feat/alpha", old.clone()),
        ("feat/beta", commit_at(&lab, "feat/beta")),
    ];
    record_absent_write((&lab, &home), &absent, &members);
    let (release, before) = (commit_at(&lab, RELEASE), entries(&home).len());

    // When: `feat/alpha` is advanced, with `--allow-loss`.
    let output = knives_release(
        &lab,
        &home,
        &["advance", "feat/alpha", "--allow-loss", "review: rewritten"],
    );

    // Then: refused whatever `--allow-loss` gives, naming the old tip, the
    // absent write, `alpha two` and the fetch; nothing is written.
    let out = text(&output);
    let named = format!(
        "it lacks lines of feat/alpha@{}, the old tip of a member it replaces, that the recorded \
         edit {} of {RELEASE} lists",
        old.short(),
        absent.short()
    );
    let fetch = format!("fetch {}, then run the advance again", absent.short());
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains(&named), "{out}");
    assert!(out.contains("alpha two"), "{out}");
    assert!(out.contains(&fetch), "{out}");
    assert_eq!(commit_at(&lab, RELEASE), release, "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

/// An advance of D over the resolution of D and A: D's old tip holds
/// `compare_fix` at line 5 and `d809_only` at line 6. The new tip rewrites
/// the former, leaves the latter, and the advance leaves `f` conflicted.
/// Every old-tip line outside that path is kept.
fn advance_with_a_conflicted_old_tip() -> (Lab, tempfile::TempDir, CommitId) {
    let (lab, home) = adopted_release(Resolution::DVersion);
    let old = commit_at(&lab, "feat/d");
    extend_branch(
        &lab,
        "feat/d",
        "f",
        &f_with(&[(5, "other_fix ()"), (6, "d809_only ()")]),
    );
    let advanced = knives_release(&lab, &home, &["advance", "feat/d"]);
    assert_eq!(advanced.status.code(), Some(0), "{}", text(&advanced));
    assert_eq!(conflicts_of(&lab, RELEASE), ["f"], "{}", text(&advanced));
    (lab, home, old)
}

#[test]
fn an_adopt_of_an_advances_conflict_refuses_its_old_tips_lost_line() {
    // Given: an advance leaves every changed line of its old tip at a
    // conflicted path, then the resolution takes the new tip's line.
    let (lab, home, old) = advance_with_a_conflicted_old_tip();
    let advanced = newest_event(&home);
    edit_by_hand(
        &lab,
        RELEASE,
        &[("f", &f_with(&[(5, "other_fix ()"), (6, "d809_only ()")]))],
    );
    let (before, commit, operations) = (
        entries(&home).len(),
        commit_at(&lab, RELEASE),
        operation_ids(&lab.work),
    );

    // When: the resolution is adopted without --allow-loss.
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE]);

    // Then: refused, naming the old tip and its line; the advance kept that
    // tip as a loss reference without recording any loss, and the refusal
    // writes no event or operation and moves no bookmark.
    let out = text(&adopted);
    assert_eq!(adopted.status.code(), Some(3), "{out}");
    assert!(out.contains(&format!("feat/d@{}", old.short())), "{out}");
    assert!(
        out.contains("f:5: added line lost ‹let l5 = compare_fix ()›"),
        "{out}"
    );
    assert!(out.contains("--allow-loss <reason>"), "{out}");
    assert!(!out.contains("--allow-drop"), "{out}");
    assert_eq!(advanced.loss_references, [old.as_str()], "{advanced:?}");
    assert!(!advanced.text.contains("; lost: "), "{advanced:?}");
    assert_eq!(entries(&home).len(), before, "{out}");
    assert_eq!(commit_at(&lab, RELEASE), commit, "{out}");
    assert_eq!(operation_ids(&lab.work), operations, "{out}");
}

#[test]
fn an_adopt_records_a_conflicted_old_tips_loss_and_the_next_cut_charges_none() {
    // Given: the same advance and resolution, which loses the old tip's
    // line 5. Every empty or whitespace-only reason is a usage error.
    let (lab, home, old) = advance_with_a_conflicted_old_tip();
    edit_by_hand(
        &lab,
        RELEASE,
        &[("f", &f_with(&[(5, "other_fix ()"), (6, "d809_only ()")]))],
    );
    let before = entries(&home).len();
    for blank in ["", " \t "] {
        let output = knives_release(&lab, &home, &["adopt", RELEASE, "--allow-loss", blank]);
        assert_eq!(output.status.code(), Some(2), "{}", text(&output));
        assert!(text(&output).contains("not be empty or only whitespace"));
        assert_eq!(entries(&home).len(), before);
    }

    // When: that loss is stated with its review reason.
    let reason = "review: D replaces compare_fix with other_fix";
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE, "--allow-loss", reason]);

    // Then: recorded as include records a loss, keeping O as a reference
    // but never a member; the next cut charges none of those lines.
    let out = text(&adopted);
    assert_eq!(adopted.status.code(), Some(1), "{out}");
    let event = newest_event(&home);
    assert!(
        event.text.contains(&format!(
            "; lost: f (feat/d@{}: 1 line(s)); why lost: {reason}",
            old.short()
        )),
        "{event:?}"
    );
    assert_eq!(event.loss_references, [old.as_str()], "{event:?}");
    assert!(
        !event.evidence.iter().any(|tip| tip == old.as_str()),
        "{event:?}"
    );
    assert!(
        !event
            .parents
            .iter()
            .any(|parent| parent.commit == old.as_str()),
        "{event:?}"
    );
    let cut = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    let out = text(&cut);
    assert!(cut.status.success(), "{out}");
    assert!(!out.contains("--allow-loss"), "{out}");
    assert!(!newest_event(&home).text.contains("; lost: "), "{out}");
}

/// A resolution that keeps both line-5 fixes and D's complete new block,
/// with `six` as line 6. It loses no current member's block merely to keep
/// the superseded tip's `compare_fix` line too.
fn both_fixes(six: &str) -> String {
    f_with(&[(5, "other_fix ()"), (6, six)]).replacen(
        "let l5 = other_fix ()\n",
        "let l5 = compare_fix ()\nlet l5 = other_fix ()\n",
        1,
    )
}

#[test]
fn an_adopt_that_keeps_a_conflicted_old_tips_line_needs_no_loss_flag() {
    // Given: an advance conflicts at the old tip's changed path.
    let (lab, home, old) = advance_with_a_conflicted_old_tip();
    edit_by_hand(&lab, RELEASE, &[("f", &both_fixes("d809_only ()"))]);

    // When: the resolution keeps every old-tip line and is adopted.
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE]);

    // Then: no superseded-tip line is charged and no loss is recorded.
    let out = text(&adopted);
    assert_eq!(adopted.status.code(), Some(0), "{out}");
    assert!(!out.contains("--allow-loss"), "{out}");
    let event = newest_event(&home);
    assert_eq!(event.loss_references, [old.as_str()], "{event:?}");
    assert!(!event.text.contains("; lost: "), "{event:?}");
}

/// D's earlier listing write either keeps `d809_only` or records its
/// removal by hand. D then replaces both lines of its old tip, leaving `f`
/// conflicted, with no side holding `d809_only` (only a base can).
fn old_line_absent_from_every_conflict_side(
    previously_lost: bool,
) -> (Lab, tempfile::TempDir, CommitId) {
    let (lab, home) = adopted_release(Resolution::DVersion);
    let old = commit_at(&lab, "feat/d");
    if previously_lost {
        edit_by_hand(&lab, RELEASE, &[("f", &f_with(&[(5, "compare_fix ()")]))]);
        adopt(&lab, &home, RELEASE, "review: retire d809_only");
        assert!(newest_event(&home).text.contains("feat/d 1 of 2 in f"));
    }
    extend_branch(
        &lab,
        "feat/d",
        "f",
        &f_with(&[(5, "other_fix ()"), (6, "new_six ()")]),
    );
    let advanced = knives_release(&lab, &home, &["advance", "feat/d"]);
    assert_eq!(advanced.status.code(), Some(0), "{}", text(&advanced));
    assert_eq!(conflicts_of(&lab, RELEASE), ["f"]);
    edit_by_hand(&lab, RELEASE, &[("f", &both_fixes("new_six ()"))]);
    (lab, home, old)
}

#[test]
fn an_adopt_does_not_recharge_an_earlier_loss_absent_from_every_conflict_side() {
    // Given: the old tip's line was recorded absent by its earlier listing
    // write, and neither W's merged content nor a region's added side holds it.
    let (lab, home, old) = old_line_absent_from_every_conflict_side(true);

    // When: the resolution, which still lacks that line, is adopted.
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE]);

    // Then: not charged again, and O stays a reference for a later adopt.
    let out = text(&adopted);
    assert_eq!(adopted.status.code(), Some(0), "{out}");
    let event = newest_event(&home);
    assert_eq!(event.loss_references, [old.as_str()], "{event:?}");
    assert!(!event.text.contains("; lost: "), "{event:?}");
}

#[test]
fn an_adopt_charges_a_line_no_conflict_side_holds_when_the_earlier_write_held_it() {
    // Given: the inverse: O's earlier listing write kept d809_only, though
    // every added side of W's conflict, and the adopted tree, lack it.
    let (lab, home, old) = old_line_absent_from_every_conflict_side(false);
    let before = entries(&home).len();

    // When: the resolution is adopted without stating that loss.
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE]);

    // Then: refused naming exactly that line under O, not compare_fix,
    // which the resolution keeps. Absence from W alone proves nothing.
    let out = text(&adopted);
    assert_eq!(adopted.status.code(), Some(3), "{out}");
    assert!(out.contains(&format!("feat/d@{}", old.short())), "{out}");
    assert!(
        out.contains("f:6: added line lost ‹let l6 = d809_only ()›"),
        "{out}"
    );
    assert!(!out.contains("f:5: added line lost"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn an_adopt_replacing_an_adopt_keeps_and_reads_the_original_loss_reference() {
    // Given: an adopt keeps O's lines, with O as a loss reference.
    let (lab, home, old) = advance_with_a_conflicted_old_tip();
    edit_by_hand(&lab, RELEASE, &[("f", &both_fixes("d809_only ()"))]);
    adopt(&lab, &home, RELEASE, "review: keep the old line");
    let first = commit_at(&lab, RELEASE);
    edit_by_hand(
        &lab,
        RELEASE,
        &[("f", &f_with(&[(5, "other_fix ()"), (6, "d809_only ()")]))],
    );

    // When: another adopt replaces that adopt and loses O's line.
    let refused = knives_release(&lab, &home, &["adopt", RELEASE, "--why", "review: new fix"]);

    // Then: it still finds O and refuses; with a reason it records O again.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains(&format!("feat/d@{}", old.short())), "{out}");
    let allowed = knives_release(
        &lab,
        &home,
        &[
            "adopt",
            RELEASE,
            "--why",
            "review: new fix",
            "--allow-loss",
            "review: retire old fix",
        ],
    );
    let out = text(&allowed);
    assert_eq!(allowed.status.code(), Some(1), "{out}");
    let event = newest_event(&home);
    assert_eq!(event.loss_references, [old.as_str()], "{event:?}");
    assert!(
        event
            .text
            .contains(&format!("replaces the recorded edit {}", first.short())),
        "{event:?}"
    );
    assert!(event.text.contains("; lost: f "), "{event:?}");
    edit_by_hand(&lab, RELEASE, &[("fix.txt", "unrelated repair\n")]);
    let again = knives_release(
        &lab,
        &home,
        &["adopt", RELEASE, "--why", "review: unrelated"],
    );
    assert_eq!(again.status.code(), Some(0), "{}", text(&again));
    assert_eq!(newest_event(&home).loss_references, [old.as_str()]);
    assert!(!newest_event(&home).text.contains("; lost: "));
}

#[test]
fn advance_from_keeps_no_reference_for_a_tip_only_another_member_holds() {
    // Given: beta is stacked on alpha's old tip, and alpha is rebuilt from
    // the trunk with no ancestry to that tip.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let old = commit_at(&lab, "feat/alpha");
    lab.jj_work(["new", "feat/alpha", "-m", "beta"]);
    std::fs::write(lab.work.join("beta.txt"), "beta\n").expect("write beta");
    lab.jj_work(["bookmark", "create", "feat/beta", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.jj_work(["new", "main@origin", "-m", "rebuilt alpha"]);
    std::fs::write(lab.work.join("alpha.txt"), "alpha one\nalpha TWO\n").expect("rebuild alpha");
    lab.jj_work([
        "bookmark",
        "set",
        "feat/alpha",
        "-r",
        "@",
        "--allow-backwards",
    ]);
    lab.jj_work(["new", "main@origin"]);
    assert!(
        !Repo::open(&lab.work)
            .expect("open")
            .is_ancestor(&old, &commit_at(&lab, "feat/alpha"))
            .expect("ancestry")
    );

    // When: --from maps that new tip to the old one, and its conflict is
    // resolved to the new version and adopted.
    let advanced = knives_release(
        &lab,
        &home,
        &["advance", "feat/alpha", "--from", old.as_str()],
    );
    assert_eq!(advanced.status.code(), Some(0), "{}", text(&advanced));
    assert_eq!(newest_event(&home).loss_references, Vec::<String>::new());
    edit_by_hand(&lab, RELEASE, &[("alpha.txt", "alpha one\nalpha TWO\n")]);
    adopt(&lab, &home, RELEASE, "review: take rebuilt alpha");

    // Then: neither advance nor adopt carries O's loss forward through a
    // loss reference: the next cut still charges alpha two and refuses.
    assert_eq!(newest_event(&home).loss_references, Vec::<String>::new());
    let cut = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    let out = text(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(
        out.contains("alpha two") && out.contains("--allow-loss"),
        "{out}"
    );
}

#[test]
fn an_adopt_carries_an_earlier_loss_deleted_in_a_clean_hunk_beside_a_conflict() {
    // Given: O and beta merge cleanly. An adopt records O's line 20 absent.
    // Advancing O then conflicts at lines 5-7, while the hand deletion of
    // line 20 merges cleanly. A raw whole-file side still holds line 20,
    // but W's merged content outside the conflict does not.
    let lab = trunk_with(&[("f", &f_with(&[]))]);
    lab.branch(
        "feat/alpha",
        "f",
        &f_with(&[(5, "old_five ()"), (20, "old_twenty ()")]),
    );
    lab.branch("feat/beta", "f", &f_with(&[(7, "beta_seven ()")]));
    let old = commit_at(&lab, "feat/alpha");
    let (home, _consumer) = home_after_first_cut(&lab);
    assert_eq!(conflicts_of(&lab, RELEASE), Vec::<String>::new());
    edit_by_hand(
        &lab,
        RELEASE,
        &[("f", &f_with(&[(5, "old_five ()"), (7, "beta_seven ()")]))],
    );
    adopt(&lab, &home, RELEASE, "review: retire old_twenty");
    extend_branch(
        &lab,
        "feat/alpha",
        "f",
        &f_with(&[
            (5, "new_five ()"),
            (6, "new_six ()"),
            (7, "new_seven ()"),
            (20, "old_twenty ()"),
        ]),
    );
    let advanced = knives_release(&lab, &home, &["advance", "feat/alpha"]);
    assert_eq!(advanced.status.code(), Some(0), "{}", text(&advanced));
    assert_eq!(conflicts_of(&lab, RELEASE), ["f"]);
    let conflicted = file_at_revision(&lab, RELEASE, "f");
    assert!(!conflicted.contains("old_twenty"), "{conflicted}");
    let resolved = f_with(&[(5, "new_five ()"), (6, "new_six ()"), (7, "new_seven ()")]).replacen(
        "let l5 = new_five ()\n",
        "let l5 = old_five ()\nlet l7 = beta_seven ()\nlet l5 = new_five ()\n",
        1,
    );
    edit_by_hand(&lab, RELEASE, &[("f", &resolved)]);

    // When: the resolution still lacks line 20, and is adopted without a flag.
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE]);

    // Then: that earlier loss is not charged again. Reading W's raw
    // whole-file adds, instead of its merged hunks, would charge it.
    let out = text(&adopted);
    assert_eq!(adopted.status.code(), Some(0), "{out}");
    let event = newest_event(&home);
    assert_eq!(event.loss_references, [old.as_str()], "{event:?}");
    assert!(!event.text.contains("; lost: "), "{event:?}");
}
