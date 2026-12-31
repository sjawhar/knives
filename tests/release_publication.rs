//! Each write a release command records is published to the fork's publish
//! remote before its event is appended: its commit is pushed, never forced,
//! as `refs/knives/{cuts,edits,adopts}/<full commit id>`. So a second clone
//! that shares no object store with the clone that wrote it resolves the
//! write's commit with a plain fetch of those refs, right after the write is
//! recorded. A push the remote refuses appends no event and leaves every
//! bookmark where it was before the command, and the same command records
//! the write once the remote takes the push. A push that another writer's
//! push of the same ref at the same commit beat publishes the write all the
//! same; one at another commit is refused. A cut killed after the remote
//! took its cut ref, and before its event, records once when run again. A
//! publish remote that pushes
//! to another repository than the one it fetches from is refused before the
//! push, as a refused push is. A write whose fork another writer changed
//! during its push moves nothing and appends nothing, and says the same
//! command can run again.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use std::path::{Path, PathBuf};

use knives::ids::{BookmarkRef, CommitId};
use knives::ledger::Entry;
use lab::{
    Lab, REFUSED_BY_HOOK, commit_at, extend_branch, git_bare_repository, git_output,
    home_after_first_cut, knives_release, knives_start, ledger_entries as entries,
    refuse_knives_refs, release_parents, release_test_home, text,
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

/// Make the bare remote at `remote` create each `refs/knives/cuts/*` ref a
/// push names at `at`, a shell word read in the hook where `$new` is the
/// commit the push names, before the remote takes the push: as another
/// writer's push of the same ref would, landing first. The remote then
/// refuses the push's own creation of the ref, which it holds already.
fn another_writer_pushes_cut_refs_first(remote: &Path, at: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let hook = remote.join("hooks").join("pre-receive");
    std::fs::create_dir_all(hook.parent().expect("a hook has a directory"))
        .expect("create the remote's hooks directory");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\nwhile read old new ref; do\n  case \"$ref\" in\n    refs/knives/cuts/*)\n      \
             ( unset GIT_QUARANTINE_PATH; git update-ref \"$ref\" {at} '' ) || exit 1 ;;\n  esac\n\
             done\nexit 0\n"
        ),
    )
    .expect("write the pre-receive hook");
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))
        .expect("make the hook executable");
    hook
}

#[test]
fn a_cut_whose_ref_another_writer_pushed_at_the_same_commit_during_its_push_records_the_cut() {
    // Given: two branches, and a publish remote where another writer's push
    // of each cut ref, at the commit the cut's own push names, lands while
    // that push is in flight, as two records of one release at once push
    // the same ref.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    another_writer_pushes_cut_refs_first(&lab.temp_origin(), "\"$new\"");

    // When: the cut runs.
    let recorded = knives_release(&lab, &home, &["cut", RELEASE]);

    // Then: the remote holds the cut's ref at the cut's commit, as the
    // cut's own push would have left it, so the cut is published and
    // recorded: one event, of the cut.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    let created = commit_at(&lab, RELEASE);
    let reference = format!("refs/knives/cuts/{}", created.as_str());
    assert_eq!(
        git_output(&lab.temp_origin(), ["rev-parse", "--verify", &reference]),
        created.as_str()
    );
    let events = entries(&home);
    assert_eq!(events.len(), 1, "{out}");
    assert_eq!(
        events[0].evidence.first().map(String::as_str),
        Some(created.as_str()),
        "{out}"
    );
}

#[test]
fn a_cut_whose_ref_another_writer_pushed_at_another_commit_during_its_push_records_nothing() {
    // Given: two branches, and a publish remote where another writer's push
    // of each cut ref, at another commit than the cut's (the remote's
    // `main`), lands while the cut's own push is in flight.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let main = git_output(
        &lab.temp_origin(),
        ["rev-parse", "--verify", "refs/heads/main"],
    );
    another_writer_pushes_cut_refs_first(&lab.temp_origin(), &main);
    let bookmarks = local_bookmarks(&lab);

    // When: the cut runs.
    let refused = knives_release(&lab, &home, &["cut", RELEASE]);

    // Then: the write is not published, so it exits 3, appends no event and
    // moves no bookmark, and the remote's ref stays at the other commit.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(entries(&home).is_empty(), "{out}");
    assert_eq!(local_bookmarks(&lab), bookmarks, "{out}");
    assert!(out.contains("was not published to origin"), "{out}");
    let listed = git_output(
        &lab.temp_origin(),
        [
            "for-each-ref",
            "--format=%(objectname)",
            "refs/knives/cuts/",
        ],
    );
    assert_eq!(listed.trim(), main.trim(), "{out}");
}

#[test]
fn a_cut_killed_after_the_remote_took_its_cut_ref_records_once_when_run_again() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::process::CommandExt as _;

    // Given: two branches, and a publish remote whose post-receive hook,
    // which runs after the remote took the refs a push names, marks each
    // push of a cut ref and waits for a gate.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let bookmarks = local_bookmarks(&lab);
    let gates = tempfile::tempdir().expect("gate directory");
    let (marker, gate) = (gates.path().join("pushed"), gates.path().join("gate"));
    let hook = lab.temp_origin().join("hooks").join("post-receive");
    std::fs::create_dir_all(hook.parent().expect("a hook has a directory"))
        .expect("create the remote's hooks directory");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\nwhile read old new ref; do\n  case \"$ref\" in\n  refs/knives/cuts/*)\n    \
             : > '{marker}'\n    n=0\n    while [ ! -e '{gate}' ] && [ \"$n\" -lt 12000 ]; do \
             sleep 0.02; n=$((n + 1)); done;;\n  esac\ndone\n",
            marker = marker.display(),
            gate = gate.display(),
        ),
    )
    .expect("write the post-receive hook");
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))
        .expect("make the hook executable");

    // When: the cut runs in a process group of its own, and is killed with
    // SIGKILL once the remote holds its cut ref, before it returns from
    // that push, so before it moves a bookmark or appends its event.
    let mut command =
        lab::release_command(&lab, &home, lab::ReleaseOutput::Text, &["cut", RELEASE]);
    command
        .process_group(0)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn().expect("spawn the cut");
    let mut reached = false;
    for _ in 0..12_000 {
        if marker.exists() {
            reached = true;
            break;
        }
        if child.try_wait().expect("poll the cut").is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if !reached {
        let _ = child.kill();
        let output = child.wait_with_output().expect("collect the cut");
        panic!("the cut never pushed its cut ref: {}", text(&output));
    }
    let group = rustix::process::Pid::from_child(&child);
    rustix::process::kill_process_group(group, rustix::process::Signal::KILL)
        .expect("kill the cut's process group");
    let killed = child.wait_with_output().expect("collect the killed cut");
    std::fs::write(&gate, "").expect("open the gate");
    std::fs::remove_file(&hook).expect("remove the post-receive hook");

    // Then: the cut died by the signal; the remote holds a cut ref no event
    // records; no event was appended and no bookmark made or moved.
    assert_eq!(killed.status.code(), None, "{}", text(&killed));
    let mut orphan = String::new();
    for _ in 0..12_000 {
        orphan = git_output(
            &lab.temp_origin(),
            ["for-each-ref", "--format=%(refname)", "refs/knives/cuts/"],
        );
        if !orphan.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(orphan.starts_with("refs/knives/cuts/"), "{orphan}");
    assert!(entries(&home).is_empty(), "the killed cut appended nothing");
    assert_eq!(
        local_bookmarks(&lab),
        bookmarks,
        "the killed cut moved nothing"
    );

    // When: the same command runs again.
    let recorded = knives_release(&lab, &home, &["cut", RELEASE]);

    // Then: it makes and records the cut once, published under its cut ref.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    let created = commit_at(&lab, RELEASE);
    let events = entries(&home);
    assert_eq!(events.len(), 1, "{out}");
    assert_eq!(
        events[0].evidence.first().map(String::as_str),
        Some(created.as_str()),
        "{out}"
    );
    let reference = format!("refs/knives/cuts/{}", created.as_str());
    assert_eq!(
        git_output(&lab.temp_origin(), ["rev-parse", "--verify", &reference]),
        created.as_str()
    );
}

/// A bare repository at `name` under the lab, beside its publish remote,
/// `origin`: one that no clone of the fork fetches from.
fn another_repository(lab: &Lab, name: &str) -> PathBuf {
    let repository = lab.temp_path().join(name);
    git_bare_repository(&repository);
    repository
}

/// Every ref under `refs/knives/` of the repository at `repository`, as
/// `git for-each-ref` lists them.
fn knives_refs(repository: &Path) -> String {
    git_output(repository, ["for-each-ref", "refs/knives/"])
}

/// What a refusal of a publish remote that pushes to another repository
/// says it left.
const LEFT: &str = "no event was appended, and every bookmark is where it was before this command";

#[test]
fn a_cut_whose_push_url_names_another_repository_is_refused_and_pushes_nothing() {
    // Given: two branches, and a publish remote, `origin`, whose push URL
    // names a second bare repository, which no clone that fetches from
    // `origin` reads.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let elsewhere = another_repository(&lab, "elsewhere.git");
    let elsewhere_url = elsewhere.to_str().expect("utf-8 path");
    git_output(
        lab.work_path(),
        ["config", "remote.origin.pushurl", elsewhere_url],
    );
    let fetch_url = git_output(lab.work_path(), ["remote", "get-url", "origin"]);
    let bookmarks = local_bookmarks(&lab);

    // When: the cut runs.
    let refused = knives_release(&lab, &home, &["cut", RELEASE]);

    // Then: nothing reaches the second repository or `origin`, no event is
    // appended, no bookmark is made or moved, it exits 3, and its message
    // names the remote, its fetch URL and its push URL, and says what it
    // left.
    let out = text(&refused);
    let events = entries(&home);
    assert_eq!(knives_refs(&elsewhere), "", "events: {events:?}\n{out}");
    assert!(events.is_empty(), "{events:?}\n{out}");
    assert_eq!(knives_refs(&lab.temp_origin()), "", "{out}");
    assert_eq!(local_bookmarks(&lab), bookmarks, "{out}");
    assert_eq!(refused.status.code(), Some(3), "{out}");
    for expected in [
        format!(
            "was not published to origin: origin fetches from {fetch_url} and pushes to \
             {elsewhere_url}"
        ),
        format!("names another repository than its fetch URL ({elsewhere_url})"),
        LEFT.to_owned(),
    ] {
        assert!(out.contains(&expected), "{expected}\n{out}");
    }

    // When: the push URL is removed and the same command runs again.
    git_output(
        lab.work_path(),
        ["config", "--unset", "remote.origin.pushurl"],
    );
    let recorded = knives_release(&lab, &home, &["cut", RELEASE]);

    // Then: it makes and records the cut, published to `origin` alone.
    assert!(recorded.status.success(), "{}", text(&recorded));
    let created = commit_at(&lab, RELEASE);
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(created.as_str())
    );
    let reference = format!("refs/knives/cuts/{}", created.as_str());
    assert_eq!(
        git_output(&lab.temp_origin(), ["rev-parse", "--verify", &reference]),
        created.as_str()
    );
    assert_eq!(knives_refs(&elsewhere), "");
}

#[test]
fn a_cut_whose_push_url_names_its_publish_remote_another_way_is_published() {
    // Given: two branches, and a publish remote, `origin`, whose push URL
    // is an ssh URL that git rewrites (`url.<base>.insteadOf`) to
    // `origin`'s fetch URL with a trailing `/`: the repository `origin`
    // fetches from, spelled another way.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let push_url = "ssh://git@forge.invalid/acme/work.git";
    let fetch_url = git_output(lab.work_path(), ["remote", "get-url", "origin"]);
    let rewrite = format!("url.{fetch_url}/.insteadOf");
    git_output(lab.work_path(), ["config", &rewrite, push_url]);
    git_output(
        lab.work_path(),
        ["config", "remote.origin.pushurl", push_url],
    );
    let expanded = git_output(
        lab.work_path(),
        ["remote", "get-url", "--push", "--all", "origin"],
    );
    assert_eq!(expanded, format!("{fetch_url}/"));

    // When: the cut runs.
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);

    // Then: it is recorded and published to `origin`, as a cut whose push
    // URL is its fetch URL is, and a second clone of `origin` resolves it.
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
            "second-after-rewritten-push-url",
            &created,
            &format!("refs/knives/cuts/{}", created.as_str()),
        ),
    );
}

#[test]
fn a_cut_whose_second_push_url_names_another_repository_is_refused_and_pushes_nothing() {
    // Given: two branches, and a publish remote, `origin`, with two push
    // URLs: its own fetch URL, and a second bare repository, which no clone
    // that fetches from `origin` reads.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let elsewhere = another_repository(&lab, "elsewhere.git");
    let elsewhere_url = elsewhere.to_str().expect("utf-8 path");
    let fetch_url = git_output(lab.work_path(), ["remote", "get-url", "origin"]);
    git_output(
        lab.work_path(),
        ["config", "remote.origin.pushurl", &fetch_url],
    );
    git_output(
        lab.work_path(),
        ["config", "--add", "remote.origin.pushurl", elsewhere_url],
    );
    let bookmarks = local_bookmarks(&lab);

    // When: the cut runs.
    let refused = knives_release(&lab, &home, &["cut", RELEASE]);

    // Then: nothing reaches either repository, no event is appended, no
    // bookmark is made or moved, it exits 3, and its message names the
    // remote, its fetch URL and each push URL, and says what it left.
    let out = text(&refused);
    let events = entries(&home);
    assert_eq!(knives_refs(&elsewhere), "", "events: {events:?}\n{out}");
    assert!(events.is_empty(), "{events:?}\n{out}");
    assert_eq!(knives_refs(&lab.temp_origin()), "", "{out}");
    assert_eq!(local_bookmarks(&lab), bookmarks, "{out}");
    assert_eq!(refused.status.code(), Some(3), "{out}");
    for expected in [
        format!(
            "was not published to origin: origin fetches from {fetch_url} and pushes to \
             {fetch_url}, {elsewhere_url}"
        ),
        format!("names another repository than its fetch URL ({elsewhere_url})"),
        LEFT.to_owned(),
    ] {
        assert!(out.contains(&expected), "{expected}\n{out}");
    }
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
fn a_rebase_whose_push_is_refused_moves_no_bookmark_and_keeps_another_operation() {
    // Given: a recorded cut of alpha and beta, an advanced upstream, and a
    // publish remote whose pre-receive hook refuses every `refs/knives/*`
    // ref after it makes, once, an operation of its own in the work
    // checkout: a bookmark `elsewhere` at the trunk, made while the rebase's
    // writes are staged and pushed.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.advance_upstream("upstream advance\n");
    let trunk = commit_at(&lab, "main@origin");
    let marker = lab.temp_path().join("hook-made-its-operation");
    let hook = refuse_knives_refs(
        &lab.temp_origin(),
        &lab::jj_once_from_hook(
            lab.work_path(),
            &marker,
            &format!("bookmark create elsewhere -r {trunk}"),
        ),
    );
    let bookmarks = local_bookmarks(&lab);
    let recorded = entries(&home).len();
    let operations = lab::operation_ids(lab.work_path()).len();

    // When: the release is rebased onto the advanced upstream.
    let refused = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: it exits 3 and appends no event, naming the refused push; no
    // bookmark moved, the release's and its members' among them, and no
    // change is divergent; the bookmark the other operation made is kept;
    // and the rebase published no operation of its own, so it has nothing
    // to put back.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(marker.exists(), "the hook made no operation: {out}");
    assert_eq!(entries(&home).len(), recorded, "{out}");
    for expected in [
        "was not published to origin",
        "refs/knives/edits/",
        REFUSED_BY_HOOK,
        "no event was appended, and every bookmark is where it was before this command",
    ] {
        assert!(out.contains(expected), "{expected}\n{out}");
    }
    assert!(!out.contains("put back"), "{out}");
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
    assert_eq!(
        lab::operation_ids(lab.work_path()).len(),
        operations + 1,
        "only the hook's operation is new: {out}"
    );

    // When: the hook is removed, the other bookmark too, and the same
    // command runs again at once.
    std::fs::remove_file(&hook).expect("remove the hook");
    lab.jj_work(["bookmark", "delete", "elsewhere"]);
    let rebased = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: it rebases the release and records the write, published under
    // its edit ref, although its writes may be the very commits the refused
    // run staged.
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
fn a_rebase_whose_push_is_refused_past_a_merge_operation_moves_no_bookmark() {
    // Given: a recorded cut of alpha and beta, an advanced upstream, a
    // bookmark `marker` made after the operation `loaded`, and a publish
    // remote whose pre-receive hook refuses every `refs/knives/*` ref after
    // it makes, once, an operation of its own in the work checkout: a
    // bookmark `elsewhere` at the trunk, made with `jj --at-operation` on
    // `loaded`, as a session that loaded the repository then would make it.
    // The next load of the checkout reconciles it with the operation that
    // made `marker` into an operation that merges both.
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
    lab.jj_work(["bookmark", "create", "marker", "-r", trunk.as_str()]);
    let marker = lab.temp_path().join("hook-made-its-operation");
    refuse_knives_refs(
        &lab.temp_origin(),
        &lab::jj_once_from_hook(
            lab.work_path(),
            &marker,
            &format!("--at-operation {loaded} bookmark create elsewhere -r {trunk}"),
        ),
    );
    let bookmarks = local_bookmarks(&lab);
    let recorded = entries(&home).len();
    let merges = lab::merge_operations(lab.work_path());

    // When: the release is rebased onto the advanced upstream.
    let refused = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: it exits 3 and appends no event; the op log holds an operation
    // that merges the hook's with the one before it; and past it no
    // bookmark moved, the release's and its members' among them, no change
    // is divergent, the bookmark the other operation made is kept, and
    // nothing is put back.
    let mut after = local_bookmarks(&lab);
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(marker.exists(), "the hook made no operation: {out}");
    assert!(
        lab::merge_operations(lab.work_path()) > merges,
        "no operation merges the hook's: {out}"
    );
    assert_eq!(entries(&home).len(), recorded, "{out}");
    assert!(
        out.contains("no event was appended, and every bookmark is where it was"),
        "{out}"
    );
    assert!(!out.contains("put back"), "{out}");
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

/// The one write origin holds under `refs/knives/edits/`: the edit a refused
/// or changed-fork rebase pushed and no event records.
fn published_edit(lab: &Lab) -> CommitId {
    let reference = git_output(
        &lab.temp_origin(),
        ["for-each-ref", "--format=%(refname)", "refs/knives/edits/"],
    );
    CommitId::new(
        reference
            .strip_prefix("refs/knives/edits/")
            .expect("the rebase's write was pushed"),
    )
}

#[test]
fn a_rebase_whose_release_another_writer_moves_during_its_push_moves_nothing_and_appends_nothing() {
    // Given: a recorded cut of alpha and beta, an advanced upstream, and a
    // hook that, before the publish remote takes the rebase's write, rewrites
    // the release's metadata alone, as another writer would: the release then
    // names a new commit of the same change, parents and tree, which every
    // check of the rebase reads as it read the old one.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.advance_upstream("upstream advance\n");
    let before = commit_at(&lab, RELEASE);
    let members = release_parents(&lab, RELEASE);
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

    // When: the rebase's push succeeds after the other writer moved the
    // release.
    let refused = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: it moves nothing and appends nothing: the release names the
    // other writer's commit, on the members as they were, the members'
    // bookmarks did not move, and the pushed write is no visible commit. It
    // names the release's move and says the same command can run again.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    let after = commit_at(&lab, RELEASE);
    assert_ne!(after, before, "{out}");
    assert_eq!(release_parents(&lab, RELEASE), members, "{out}");
    assert_eq!(
        [commit_at(&lab, "feat/alpha"), commit_at(&lab, "feat/beta")],
        [members[0].clone(), members[1].clone()],
        "{out}"
    );
    assert_eq!(entries(&home), events, "{out}");
    let written = published_edit(&lab);
    assert!(!lab::is_visible(&lab, &written), "{out}");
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

    // When: the hook is gone, the same rebase runs again.
    std::fs::remove_file(hook).expect("remove the hook");
    let rebased = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: it rebases the release and records a write other than the one
    // the refused run pushed.
    assert!(rebased.status.success(), "{}", text(&rebased));
    assert_ne!(
        newest_event(&home).evidence.first(),
        Some(&written.to_string())
    );
    assert!(
        knives::jj::Repo::open(lab.work_path())
            .expect("open the work checkout")
            .is_ancestor(&commit_at(&lab, "main@upstream"), &commit_at(&lab, RELEASE))
            .expect("read ancestry"),
        "{}",
        text(&rebased)
    );
}

#[test]
fn a_rebase_whose_release_another_writer_tags_during_its_push_moves_nothing_and_appends_nothing() {
    // Given: a recorded cut of alpha and beta, beta's changelog's one
    // `[Unreleased]` section holding `### Added` twice; an advanced upstream;
    // and a hook that, before the publish remote takes the rebase's write,
    // tags the release, as a publishing step would.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch(
        "feat/beta",
        "CHANGELOG.md",
        "# Changelog\n\n## [Unreleased]\n\n### Added\n\n- Beta's addition.\n\n### Added\n\n\
         - An earlier addition.\n",
    );
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.advance_upstream("upstream advance\n");
    let before = commit_at(&lab, RELEASE);
    let bookmarks = local_bookmarks(&lab);
    let events = entries(&home);
    let marker = lab.temp_path().join("hook-tagged-release");
    let hook = lab::take_knives_refs_after(
        &lab.temp_origin(),
        &lab::jj_once_from_hook(
            lab.work_path(),
            &marker,
            &format!("tag set planted-pin -r {RELEASE}"),
        ),
    );

    // When: the rebase's push succeeds after the release was tagged.
    let refused = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: the second pass finds the release published and refuses, so the
    // rebase moves nothing and appends nothing: every bookmark is where it
    // was, the tag still names the release, and the pushed write is no
    // visible commit. The report of the staged writes never prints.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert_eq!(local_bookmarks(&lab), bookmarks, "{out}");
    assert_eq!(commit_at(&lab, "planted-pin"), before, "{out}");
    assert_eq!(entries(&home), events, "{out}");
    let written = published_edit(&lab);
    assert!(!lab::is_visible(&lab, &written), "{out}");
    for expected in [
        format!(
            "{RELEASE} is published (tag planted-pin names {}); rebasing it would move a \
             published release",
            before.short()
        ),
        "a check gave another answer".to_owned(),
        "moved no bookmark and appended no event".to_owned(),
        "the same command can run again".to_owned(),
    ] {
        assert!(out.contains(&expected), "{expected}\n{out}");
    }
    assert!(!out.contains("rebased onto"), "{out}");

    // When: the tag and the hook are gone, the same rebase runs again.
    std::fs::remove_file(hook).expect("remove the hook");
    lab.jj_work(["tag", "delete", "planted-pin"]);
    let rebased = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: it rebases the release, and one line names the file and the
    // heading, for the release it wrote.
    let stdout = String::from_utf8_lossy(&rebased.stdout);
    assert!(rebased.status.success(), "{}", text(&rebased));
    assert!(stdout.contains("rebased onto main@upstream"), "{stdout}");
    assert_eq!(stdout.matches("[Unreleased] holds").count(), 1, "{stdout}");
    assert!(
        stdout.contains(
            "  CHANGELOG.md: [Unreleased] holds `### Added` twice; knives changed no line for \
             it; join them by hand before you push\n"
        ),
        "{stdout}"
    );
}

#[test]
fn a_rebase_whose_member_another_writer_tags_during_its_push_moves_nothing_and_appends_nothing() {
    // Given: a recorded cut of alpha and beta, an advanced upstream, a
    // checkout that states no rule of its own, so the move runs under jj's
    // own `immutable_heads()`, which holds every tag, and a hook that,
    // before the publish remote takes the rebase's write, tags alpha's
    // commit, which the move rewrites: alpha is immutable from then on.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.advance_upstream("upstream advance\n");
    let alpha = commit_at(&lab, "feat/alpha");
    let bookmarks = local_bookmarks(&lab);
    let events = entries(&home);
    let marker = lab.temp_path().join("hook-tagged-member");
    let _hook = lab::take_knives_refs_after(
        &lab.temp_origin(),
        &lab::jj_once_from_hook(
            lab.work_path(),
            &marker,
            &format!("tag set planted-member -r {alpha}"),
        ),
    );

    // When: the rebase's push succeeds after alpha's commit was tagged.
    let refused = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: the landing refuses, naming the root the rule holds now: every
    // bookmark is where it was, no event is appended, no change is
    // divergent, and the pushed write is no visible commit.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert_eq!(local_bookmarks(&lab), bookmarks, "{out}");
    assert_eq!(commit_at(&lab, "planted-member"), alpha, "{out}");
    assert_eq!(entries(&home), events, "{out}");
    let divergent = knives::jj::commits_matching(lab.work_path(), "divergent()")
        .expect("read divergent commits");
    assert!(divergent.is_empty(), "{divergent:?}\n{out}");
    let written = published_edit(&lab);
    assert!(!lab::is_visible(&lab, &written), "{out}");
    for expected in [
        format!(
            "{} is immutable now: the immutable_heads() the rebase runs under, the one this \
             checkout's jj config states, holds it",
            alpha.short()
        ),
        "moved no bookmark and appended no event".to_owned(),
        "the same command can run again".to_owned(),
    ] {
        assert!(out.contains(&expected), "{expected}\n{out}");
    }
}

#[test]
fn a_rebase_whose_copied_commit_is_tagged_during_its_push_moves_nothing_and_appends_nothing() {
    // Given: the rule `knives start` writes, whose rule for the rebase holds
    // no tag; an earlier release merge of alpha and beta that no bookmark
    // names and no tag holds, which rests on alpha, so the move copies it;
    // an advanced upstream; and a hook that, before the publish remote takes
    // the rebase's write, tags that earlier merge, as a publishing step
    // would. A rebase that reads it tagged abandons the copy its move makes.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/2026-08-03", "feat/alpha", "feat/beta");
    let earlier = commit_at(&lab, "release/2026-08-03");
    let change = lab.revision(lab.work_path(), earlier.as_str(), "change_id");
    lab.jj_work(["bookmark", "forget", "release/2026-08-03"]);
    extend_branch(&lab, "feat/beta", "beta.txt", "beta two\n");
    lab.octopus(RELEASE, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);
    let started = knives_start(&lab, &home, "feat/gamma");
    assert!(started.status.success(), "{}", text(&started));
    lab.advance_upstream("upstream advance\n");
    let bookmarks = local_bookmarks(&lab);
    let events = entries(&home);
    let marker = lab.temp_path().join("hook-tagged-earlier");
    let hook = lab::take_knives_refs_after(
        &lab.temp_origin(),
        &lab::jj_once_from_hook(
            lab.work_path(),
            &marker,
            &format!("tag set planted-earlier -r {earlier}"),
        ),
    );

    // When: the rebase's push succeeds after the earlier merge was tagged.
    let refused = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: the landing refuses, naming the tagged commit the move copied:
    // every bookmark is where it was, the tag still names the earlier
    // merge, no event is appended, and the pushed write is no visible
    // commit.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert_eq!(local_bookmarks(&lab), bookmarks, "{out}");
    assert_eq!(commit_at(&lab, "planted-earlier"), earlier, "{out}");
    assert_eq!(entries(&home), events, "{out}");
    let written = published_edit(&lab);
    assert!(!lab::is_visible(&lab, &written), "{out}");
    for expected in [
        format!("what keeps or hides {} changed", earlier.short()),
        "moved no bookmark and appended no event".to_owned(),
        "the same command can run again".to_owned(),
    ] {
        assert!(out.contains(&expected), "{expected}\n{out}");
    }

    // When: the hook is gone, the same rebase runs again.
    std::fs::remove_file(hook).expect("remove the hook");
    let rebased = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: it rebases the release and abandons the copy its move made of
    // the tagged merge: no visible commit but that merge carries its change.
    assert!(rebased.status.success(), "{}", text(&rebased));
    assert_eq!(
        lab.revision(
            lab.work_path(),
            &format!("change_id({change}) ~ {}", earlier.as_str()),
            "commit_id ++ \"\\n\"",
        ),
        "",
        "{}",
        text(&rebased)
    );
}

#[test]
fn a_rebase_during_whose_push_a_new_commit_is_tagged_lands_and_records_its_write() {
    // Given: a recorded cut of alpha and beta, an advanced upstream, and a
    // hook that, before the publish remote takes the rebase's write, makes a
    // commit in the work checkout and tags it, as another session's fetch
    // brings a tag with the commit it names: a commit that the stage the
    // rebase's move was made in never indexed, so the move never read it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.advance_upstream("upstream advance\n");
    let events = entries(&home).len();
    let made = lab.temp_path().join("hook-made-a-commit");
    let tagged = lab.temp_path().join("hook-tagged-it");
    let _hook = lab::take_knives_refs_after(
        &lab.temp_origin(),
        &format!(
            "{}\n{}",
            lab::jj_once_from_hook(
                lab.work_path(),
                &made,
                "new --no-edit -r 'root()' -m 'brought by a fetch'",
            ),
            lab::jj_once_from_hook(
                lab.work_path(),
                &tagged,
                "tag set fetched-pin -r 'description(substring:\"brought by a fetch\")'",
            ),
        ),
    );

    // When: the release is rebased onto the advanced upstream.
    let rebased = knives_release(&lab, &home, &["rebase", "main@upstream"]);

    // Then: the tag refuses nothing: the rebase lands, exits 0 and records
    // its write, published under its edit ref, and the tag still names the
    // commit it was set on.
    let out = text(&rebased);
    assert!(tagged.exists(), "the hook tagged no commit: {out}");
    assert_eq!(rebased.status.code(), Some(0), "{out}");
    let written = commit_at(&lab, RELEASE);
    let event = newest_event(&home);
    assert_eq!(entries(&home).len(), events + 1, "{out}");
    assert!(
        event
            .text
            .starts_with(&format!("edited {RELEASE} as {}", written.short()))
            && event.text.contains("rebased onto main@upstream"),
        "{event:?}"
    );
    let reference = format!("refs/knives/edits/{}", written.as_str());
    assert_eq!(
        git_output(&lab.temp_origin(), ["rev-parse", "--verify", &reference]),
        written.as_str()
    );
    assert_eq!(
        lab.revision(lab.work_path(), "fetched-pin", "description"),
        "brought by a fetch",
        "{out}"
    );
}
