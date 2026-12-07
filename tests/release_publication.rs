//! Each write a release command records is published to the fork's publish
//! remote before its event is appended: its commit is pushed, never forced,
//! as `refs/knives/{cuts,edits,adopts}/<full commit id>`. So a second clone
//! that shares no object store with the clone that wrote it resolves the
//! write's commit with a plain fetch of those refs, right after the write is
//! recorded. A push the remote refuses appends no event and leaves every
//! bookmark where it was before the command, and the same command records
//! the write once the remote takes the push.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use std::path::Path;

use knives::ids::{BookmarkRef, CommitId};
use knives::ledger::Entry;
use lab::{
    Lab, REFUSED_BY_HOOK, commit_at, git_output, home_after_first_cut, knives_release,
    ledger_entries as entries, refuse_knives_refs, release_parents, release_test_home, text,
};

const RELEASE: &str = "release/2026-08-04";

/// The newest entry of the `demo` fork's ledger in `home`.
fn newest_event(home: &tempfile::TempDir) -> Entry {
    entries(home).pop().expect("the ledger holds an entry")
}

/// Every local bookmark of the work checkout, with its commit.
fn local_bookmarks(lab: &Lab) -> Vec<(BookmarkRef, CommitId)> {
    knives::jj::Repo::open(lab.work_path())
        .expect("open the work checkout")
        .bookmark_tips()
        .expect("read the bookmarks")
        .into_iter()
        .filter(|(reference, _)| matches!(reference, BookmarkRef::Local(_)))
        .collect()
}

/// Whether the repository at `clone` holds `commit`: `git cat-file -t`.
fn holds(clone: &Path, commit: &CommitId) -> bool {
    std::process::Command::new("git")
        .args(["cat-file", "-t", commit.as_str()])
        .current_dir(clone)
        .output()
        .expect("run git cat-file")
        .status
        .success()
}

/// A second clone of the publish remote, with its own object store
/// ([`lab::clone_publish_remote`]), lacks `commit` until it fetches the
/// published refs with a plain `git fetch origin
/// 'refs/knives/*:refs/knives/*'`; then it resolves the commit, under
/// `reference`.
fn assert_a_second_clone_resolves(lab: &Lab, (name, commit, reference): (&str, &CommitId, &str)) {
    let clone = lab::clone_publish_remote(lab, name);
    assert!(
        !holds(&clone, commit),
        "the second clone holds {commit} before it fetches the published refs"
    );
    git_output(&clone, ["fetch", "origin", "refs/knives/*:refs/knives/*"]);
    assert_eq!(
        git_output(&clone, ["cat-file", "-t", commit.as_str()]),
        "commit"
    );
    assert_eq!(
        git_output(&clone, ["rev-parse", "--verify", reference]),
        commit.as_str()
    );
}

#[test]
fn a_cut_is_resolved_by_a_second_clone_of_the_publish_remote_right_after_it_is_recorded() {
    // Given: two branches and a registry whose publish remote is the lab's
    // bare origin; the release is never pushed.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);

    // When: the first cut is recorded.
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);

    // Then: its event records the cut's commit, and a second clone of the
    // publish remote resolves that commit under its cut ref, before any
    // later write.
    assert!(cut.status.success(), "{}", text(&cut));
    let created = commit_at(&lab, RELEASE);
    let event = newest_event(&home);
    assert!(
        event.text.starts_with(&format!("cut {RELEASE} as ")),
        "{event:?}"
    );
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(created.as_str())
    );
    assert_a_second_clone_resolves(
        &lab,
        (
            "second-after-cut",
            &created,
            &format!("refs/knives/cuts/{}", created.as_str()),
        ),
    );
}

#[test]
fn an_include_is_resolved_by_a_second_clone_of_the_publish_remote_right_after_it_is_recorded() {
    // Given: a recorded cut of alpha and beta, then gamma.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");

    // When: gamma is included.
    let include = knives_release(&lab, &home, &["include", "feat/gamma"]);

    // Then: its edit event records the edit's commit, and a second clone of
    // the publish remote resolves that commit under its edit ref, before any
    // later write.
    assert!(include.status.success(), "{}", text(&include));
    let written = commit_at(&lab, RELEASE);
    assert!(release_parents(&lab, RELEASE).contains(&commit_at(&lab, "feat/gamma")));
    let event = newest_event(&home);
    assert!(
        event.text.starts_with(&format!("edited {RELEASE} as ")),
        "{event:?}"
    );
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(written.as_str())
    );
    assert_a_second_clone_resolves(
        &lab,
        (
            "second-after-include",
            &written,
            &format!("refs/knives/edits/{}", written.as_str()),
        ),
    );
}

#[test]
fn an_adopt_is_resolved_by_a_second_clone_of_the_publish_remote_right_after_it_is_recorded() {
    // Given: a cut of two branches that conflict in one file, resolved by
    // hand on the release commit.
    let lab = Lab::new();
    lab.branch("feat/alpha", "shared.txt", "alpha\n");
    lab.branch("feat/beta", "shared.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert!(
        text(&cut).contains(&format!("cut {RELEASE} as")),
        "{}",
        text(&cut)
    );
    lab.jj_work(["edit", RELEASE]);
    std::fs::write(lab.work_path().join("shared.txt"), "alpha\nbeta\n").expect("resolve by hand");
    lab.jj_work(["new"]);
    let resolved = commit_at(&lab, RELEASE);

    // When: the resolution is adopted.
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE]);

    // Then: its adopt event records the resolved commit, and a second clone
    // of the publish remote resolves that commit under its adopt ref, before
    // any later write.
    assert!(adopted.status.success(), "{}", text(&adopted));
    let event = newest_event(&home);
    assert!(event.text.contains(" parent(s): adopted: "), "{event:?}");
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(resolved.as_str())
    );
    assert_a_second_clone_resolves(
        &lab,
        (
            "second-after-adopt",
            &resolved,
            &format!("refs/knives/adopts/{}", resolved.as_str()),
        ),
    );
}

#[test]
fn a_cut_whose_push_is_refused_records_nothing_and_records_the_cut_once_the_push_is_taken() {
    // Given: two branches, and a publish remote whose pre-receive hook
    // refuses every `refs/knives/*` ref.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let hook = refuse_knives_refs(&lab.temp_origin(), "");
    let bookmarks = local_bookmarks(&lab);

    // When: the cut runs.
    let refused = knives_release(&lab, &home, &["cut", RELEASE]);

    // Then: it exits 3, appends no event, makes no bookmark and moves none,
    // and its message names the commit, the remote, the ref and git's
    // answer, and says what it left.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(entries(&home).is_empty(), "{out}");
    assert_eq!(local_bookmarks(&lab), bookmarks, "{out}");
    let (_, after) = out
        .split_once("refs/knives/cuts/")
        .unwrap_or_else(|| panic!("the message names no cut ref: {out}"));
    let commit: String = after.chars().take_while(char::is_ascii_hexdigit).collect();
    assert_eq!(commit.len(), 40, "{out}");
    for expected in [
        format!("the write {commit} was not published to origin"),
        format!("`git push origin refs/knives/cuts/{commit}:refs/knives/cuts/{commit}`"),
        REFUSED_BY_HOOK.to_owned(),
        "no event was appended, and every bookmark is where it was before this command".to_owned(),
    ] {
        assert!(out.contains(&expected), "{expected}\n{out}");
    }
    assert_eq!(
        git_output(&lab.temp_origin(), ["for-each-ref", "refs/knives/"]),
        "",
        "{out}"
    );

    // When: the hook is removed and the same command runs again.
    std::fs::remove_file(&hook).expect("remove the hook");
    let recorded = knives_release(&lab, &home, &["cut", RELEASE]);

    // Then: it makes and records the cut, published under its cut ref.
    assert!(recorded.status.success(), "{}", text(&recorded));
    let created = commit_at(&lab, RELEASE);
    let event = newest_event(&home);
    assert!(
        event.text.starts_with(&format!("cut {RELEASE} as ")),
        "{event:?}"
    );
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(created.as_str())
    );
    let reference = format!("refs/knives/cuts/{}", created.as_str());
    assert_eq!(
        git_output(&lab.temp_origin(), ["rev-parse", "--verify", &reference]),
        created.as_str()
    );
}

#[test]
fn knives_fetch_reports_a_local_root_at_another_commit_than_the_publish_remotes_and_keeps_it() {
    // Given: a recorded cut, published as `refs/knives/cuts/<cut>`; and a
    // second clone with its own object store, whose local root of that cut
    // is at another commit, the trunk's.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert!(cut.status.success(), "{}", text(&cut));
    let created = commit_at(&lab, RELEASE);
    let clone = lab::own_store_clone(&lab, "second-with-another-root");
    let root = format!("refs/knives/cuts/{}", created.as_str());
    let other = git_output(&clone, ["rev-parse", "refs/remotes/origin/main"]);
    git_output(&clone, ["update-ref", root.as_str(), other.as_str()]);

    // When: knives' own fetch runs in the second clone.
    let sync = lab::knives_sync(&lab, &home, &clone);

    // Then: one line names the root, the commit it is at here and the cut
    // it is at on origin; the root keeps its value, and the fetch is no
    // failure.
    let out = text(&sync);
    assert!(sync.status.success(), "{out}");
    let here = format!("at {other} here");
    let remote = format!("at {} on origin", created.as_str());
    let names_both =
        |line: &str| line.contains(&root) && line.contains(&here) && line.contains(&remote);
    assert!(out.lines().any(names_both), "{out}");
    assert_eq!(git_output(&clone, ["rev-parse", root.as_str()]), other);
}

#[test]
fn knives_fetch_reads_existing_roots_in_one_listing_without_trying_to_create_them() {
    // Given: a second clone whose first knives fetch already kept the
    // published cut under its local root.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert!(cut.status.success(), "{}", text(&cut));
    let created = commit_at(&lab, RELEASE);
    let clone = lab::own_store_clone(&lab, "second-with-existing-root");
    let first = lab::knives_sync(&lab, &home, &clone);
    assert!(first.status.success(), "{}", text(&first));
    let trace = lab.temp_path().join("existing-root-git.trace");

    // When: a second knives fetch reads the same publication, tracing git.
    let fetched = lab::knives_command(
        &clone,
        home.path(),
        lab.temp_path(),
        &["--text", "sync", "demo", "--no-github"],
    )
    .env("GIT_TRACE", &trace)
    .output()
    .expect("fetch with git tracing");

    // Then: the existing root stays, with one listing of the staged refs
    // and roots and no per-root creation or symbolic-ref probe.
    let out = text(&fetched);
    assert!(fetched.status.success(), "{out}");
    let traced = std::fs::read_to_string(trace).expect("read git trace");
    assert_eq!(
        traced
            .lines()
            .filter(|line| {
                line.contains("for-each-ref") && line.contains("refs/knives-fetched/origin/")
            })
            .count(),
        1,
        "{traced}"
    );
    assert!(
        !traced.contains("symbolic-ref --quiet refs/knives/")
            && !traced.contains("update-ref --no-deref refs/knives/"),
        "{traced}"
    );
    let root = format!("refs/knives/cuts/{}", created.as_str());
    assert_eq!(git_output(&clone, ["rev-parse", &root]), created.as_str());
}

#[test]
fn knives_fetch_refuses_a_symbolic_local_root_without_overwriting_it() {
    // Given: a second clone whose root for the published cut is symbolic.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert!(cut.status.success(), "{}", text(&cut));
    let created = commit_at(&lab, RELEASE);
    let clone = lab::own_store_clone(&lab, "second-with-symbolic-root");
    let root = format!("refs/knives/cuts/{}", created.as_str());
    let target = "refs/remotes/origin/main";
    git_output(&clone, ["symbolic-ref", &root, target]);
    let before = entries(&home).len();

    // When: knives fetches that cut from the publish remote.
    let fetched = lab::knives_sync(&lab, &home, &clone);

    // Then: it reports the symbolic root, keeps it, and appends no event.
    let out = text(&fetched);
    assert_eq!(fetched.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "cannot take origin's {root}: {root} is symbolic or unreadable"
        )),
        "{out}"
    );
    assert_eq!(git_output(&clone, ["symbolic-ref", &root]), target);
    assert_eq!(entries(&home).len(), before);
}

#[test]
fn a_rebase_whose_push_is_refused_puts_back_every_bookmark_it_moved_and_keeps_another_operation() {
    // Given: a recorded cut of alpha and beta, an advanced upstream, and a
    // publish remote whose pre-receive hook refuses every `refs/knives/*`
    // ref after it makes, once, an operation of its own in the work
    // checkout: a bookmark `elsewhere` at the trunk, made while the rebase
    // runs, between its move and the operation that would record it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.advance_upstream("upstream advance\n");
    let trunk = commit_at(&lab, "main@origin");
    let marker = lab.temp_path().join("hook-made-its-operation");
    let hook = refuse_knives_refs(
        &lab.temp_origin(),
        &format!(
            "  if [ ! -e '{marker}' ]; then\n    touch '{marker}'\n    ( unset GIT_DIR \
             GIT_QUARANTINE_PATH GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES; jj \
             --repository '{work}' --ignore-working-copy bookmark create elsewhere -r {trunk} \
             >/dev/null 2>&1 )\n  fi",
            marker = marker.display(),
            work = lab.work_path().display(),
            trunk = trunk.as_str(),
        ),
    );
    let bookmarks = local_bookmarks(&lab);
    let recorded = entries(&home).len();

    // When: the release is rebased onto the advanced upstream.
    let refused = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: it exits 3, appends no event, and says that the rebase is put
    // back; every bookmark it moved, the release's and its members', is
    // where it was before it, no change is divergent, and the bookmark the
    // other operation made in between is kept.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(marker.exists(), "the hook made no operation: {out}");
    assert_eq!(entries(&home).len(), recorded, "{out}");
    for expected in [
        "is put back, so every bookmark it moved is where it was before it",
        "was not published to origin",
        "refs/knives/edits/",
        REFUSED_BY_HOOK,
    ] {
        assert!(out.contains(expected), "{expected}\n{out}");
    }
    let mut after = local_bookmarks(&lab);
    let elsewhere = BookmarkRef::Local(knives::ids::BranchName::new("elsewhere"));
    let kept = after
        .iter()
        .position(|(reference, _)| *reference == elsewhere)
        .unwrap_or_else(|| panic!("the other operation's bookmark is gone: {after:?}\n{out}"));
    assert_eq!(after.remove(kept).1, trunk, "{out}");
    assert_eq!(after, bookmarks, "{out}");
    let divergent = knives::jj::commits_matching(lab.work_path(), "divergent()")
        .expect("read divergent commits");
    assert!(divergent.is_empty(), "{divergent:?}\n{out}");

    // When: the hook is removed, the other bookmark too, and the same
    // command runs again.
    std::fs::remove_file(&hook).expect("remove the hook");
    lab.jj_work(["bookmark", "delete", "elsewhere"]);
    let rebased = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: it rebases the release and records the write, published under
    // its edit ref.
    assert!(rebased.status.success(), "{}", text(&rebased));
    let written = commit_at(&lab, RELEASE);
    let event = newest_event(&home);
    assert!(
        event
            .text
            .starts_with(&format!("edited {RELEASE} as {}", written.short()))
            && event.text.contains("rebased onto main@upstream"),
        "{event:?}"
    );
    assert!(
        knives::jj::Repo::open(lab.work_path())
            .expect("open the work checkout")
            .is_ancestor(&commit_at(&lab, "main@upstream"), &written)
            .expect("read ancestry"),
        "{}",
        text(&rebased)
    );
    let reference = format!("refs/knives/edits/{}", written.as_str());
    assert_eq!(
        git_output(&lab.temp_origin(), ["rev-parse", "--verify", &reference]),
        written.as_str()
    );
}

#[test]
fn a_rebase_whose_push_is_refused_past_a_merge_operation_puts_back_every_bookmark_it_moved() {
    // Given: a recorded cut of alpha and beta, an advanced upstream, and a
    // publish remote whose pre-receive hook refuses every `refs/knives/*`
    // ref after it makes, once, an operation of its own in the work
    // checkout: a bookmark `elsewhere` at the trunk, made with `jj
    // --at-operation` on the operation that checkout was at before the
    // rebase, as a session that loaded the repository then would make it.
    // The next load of the checkout reconciles it with the rebase's own
    // operations into an operation that merges both.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.advance_upstream("upstream advance\n");
    let trunk = commit_at(&lab, "main@origin");
    let loaded = lab::operation_ids(lab.work_path())
        .into_iter()
        .next()
        .expect("the op log has a head");
    let marker = lab.temp_path().join("hook-made-its-operation");
    refuse_knives_refs(
        &lab.temp_origin(),
        &format!(
            "  if [ ! -e '{marker}' ]; then\n    touch '{marker}'\n    ( unset GIT_DIR \
             GIT_QUARANTINE_PATH GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES; jj \
             --repository '{work}' --ignore-working-copy --at-operation {loaded} bookmark create \
             elsewhere -r {trunk} >/dev/null 2>&1 )\n  fi",
            marker = marker.display(),
            work = lab.work_path().display(),
            trunk = trunk.as_str(),
        ),
    );
    let bookmarks = local_bookmarks(&lab);
    let recorded = entries(&home).len();
    let merges = lab::merge_operations(lab.work_path());

    // When: the release is rebased onto the advanced upstream.
    let refused = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: it exits 3 and appends no event; the op log holds an operation
    // that merges the hook's with the rebase's own; and the rebase is put
    // back past it: every bookmark it moved, the release's and its
    // members', is where it was before it, no change is divergent, and the
    // bookmark the other operation made is kept.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(marker.exists(), "the hook made no operation: {out}");
    assert!(
        lab::merge_operations(lab.work_path()) > merges,
        "no operation merges the hook's: {out}"
    );
    assert_eq!(entries(&home).len(), recorded, "{out}");
    assert!(
        out.contains("is put back, so every bookmark it moved is where it was before it"),
        "{out}"
    );
    let mut after = local_bookmarks(&lab);
    let elsewhere = BookmarkRef::Local(knives::ids::BranchName::new("elsewhere"));
    let kept = after
        .iter()
        .position(|(reference, _)| *reference == elsewhere)
        .unwrap_or_else(|| panic!("the other operation's bookmark is gone: {after:?}\n{out}"));
    assert_eq!(after.remove(kept).1, trunk, "{out}");
    assert_eq!(after, bookmarks, "{out}");
    let divergent = knives::jj::commits_matching(lab.work_path(), "divergent()")
        .expect("read divergent commits");
    assert!(divergent.is_empty(), "{divergent:?}\n{out}");
}

#[test]
fn an_include_whose_release_another_writer_moves_during_its_push_moves_nothing_and_appends_nothing()
{
    // Given: a release and a hook that changes only its commit metadata.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let before = commit_at(&lab, RELEASE);
    let events = entries(&home);
    let marker = lab.temp_path().join("hook-reworded-release");
    let hook = lab::take_knives_refs_after(
        &lab.temp_origin(),
        &lab::jj_once_from_hook(
            lab.work_path(),
            &marker,
            &format!("metaedit --force-rewrite --ignore-immutable -r {RELEASE}"),
        ),
    );

    // When: the edit's publication succeeds after the other writer moves R.
    let refused = knives_release(&lab, &home, &["include", "feat/gamma"]);

    // Then: only the other writer's change remains; the published write is hidden.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    let after = commit_at(&lab, RELEASE);
    assert_ne!(after, before);
    assert_eq!(entries(&home), events, "{out}");
    assert!(!release_parents(&lab, RELEASE).contains(&commit_at(&lab, "feat/gamma")));
    let reference = git_output(
        &lab.temp_origin(),
        ["for-each-ref", "--format=%(refname)", "refs/knives/edits/"],
    );
    let written = CommitId::new(
        reference
            .strip_prefix("refs/knives/edits/")
            .expect("the edit was published"),
    );
    assert!(!lab::is_visible(&lab, &written));
    assert_eq!(
        git_output(&lab.temp_origin(), ["rev-parse", "--verify", &reference]),
        written.as_str()
    );
    for expected in [
        format!(
            "{RELEASE} names {} now, where it named {} before the push",
            after.short(),
            before.short()
        ),
        "moved no bookmark and appended no event".to_owned(),
        "the same command can run again".to_owned(),
    ] {
        assert!(out.contains(&expected), "{expected}\n{out}");
    }

    // When: the hook is gone, the same include writes and records a new edit.
    std::fs::remove_file(hook).expect("remove the hook");
    let included = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(included.status.success(), "{}", text(&included));
    assert_ne!(
        newest_event(&home).evidence.first(),
        Some(&written.to_string())
    );
    assert!(release_parents(&lab, RELEASE).contains(&commit_at(&lab, "feat/gamma")));
}

#[test]
fn an_include_whose_replaced_release_gains_a_bookmark_during_its_push_keeps_it_and_records_nothing()
{
    // Given: a release and a hook that keeps its replaced commit by another name.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let before = commit_at(&lab, RELEASE);
    let events = entries(&home);
    let marker = lab.temp_path().join("hook-kept-release");
    let _hook = lab::take_knives_refs_after(
        &lab.temp_origin(),
        &lab::jj_once_from_hook(
            lab.work_path(),
            &marker,
            &format!("bookmark create keep/cut -r {before}"),
        ),
    );

    // When: the remote accepts the write after the new keeper was created.
    let refused = knives_release(&lab, &home, &["include", "feat/gamma"]);

    // Then: the command moves neither name and appends no event.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert_eq!(commit_at(&lab, RELEASE), before, "{out}");
    assert_eq!(commit_at(&lab, "keep/cut"), before, "{out}");
    assert_eq!(entries(&home), events, "{out}");
    assert!(out.contains("the fork changed"), "{out}");
    assert!(
        out.contains("moved no bookmark and appended no event"),
        "{out}"
    );
    assert!(out.contains("the same command can run again"), "{out}");
}

#[test]
fn a_dated_cut_whose_name_another_writer_makes_during_its_push_writes_nothing() {
    // Given: two branches, no cut yet, and a hook that, before the publish
    // remote takes the cut's ref, makes the cut's name at alpha, as another
    // writer of the fork would.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let alpha = commit_at(&lab, "feat/alpha");
    let events = entries(&home);
    let marker = lab.temp_path().join("hook-made-the-name");
    let _hook = lab::take_knives_refs_after(
        &lab.temp_origin(),
        &lab::jj_once_from_hook(
            lab.work_path(),
            &marker,
            &format!("bookmark create {RELEASE} -r {alpha}"),
        ),
    );

    // When: the cut's push succeeds after the other writer made its name.
    let refused = knives_release(&lab, &home, &["cut", RELEASE]);

    // Then: the name stays where the other writer made it, no event is
    // appended, the pushed cut is no visible commit, and the cut's own
    // check, run again after the push, names the name.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert_eq!(commit_at(&lab, RELEASE), alpha, "{out}");
    assert_eq!(entries(&home), events, "{out}");
    let reference = git_output(
        &lab.temp_origin(),
        ["for-each-ref", "--format=%(refname)", "refs/knives/cuts/"],
    );
    let written = CommitId::new(
        reference
            .strip_prefix("refs/knives/cuts/")
            .expect("the cut was published"),
    );
    assert_ne!(written, alpha);
    assert!(!lab::is_visible(&lab, &written), "{out}");
    for expected in [
        format!(
            "refusing to cut {RELEASE}: {RELEASE} is the newest release, so a dated cut takes a \
             name that sorts after it"
        ),
        "the fork changed while".to_owned(),
        "a check gave another answer".to_owned(),
        "moved no bookmark and appended no event".to_owned(),
        "the same command can run again".to_owned(),
    ] {
        assert!(out.contains(&expected), "{expected}\n{out}");
    }
}
