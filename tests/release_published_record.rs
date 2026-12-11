//! `knives release cut` recording a fixed release branch's published commit:
//! which parent is a carrier, how each member's lines are read, and the
//! remedy past a published commit, each run to its end with the real binary.
//!
//! The record reads each member against the recorded write the published
//! commit follows, never against that commit itself. A parent is a carrier
//! only where it is an earlier write of the branch the ledger records; a
//! commit none of whose parents is one, while a parent holds one, is
//! refused, naming that parent, until the release it was made on is
//! recorded first with `cut --at`. Past a published commit the newest write
//! lacks, the remedy records that commit as it is, each drop named, then a
//! merge of it and a branch that carries what was dropped.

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

use knives::ids::CommitId;
use lab::{
    Lab, commit_at, cut_false_line, false_lines_named, knives_release, ledger_entries as entries,
    release_parents, release_test_home,
};

/// A home whose registry names `integration` the fixed release branch.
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

fn both(output: &std::process::Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Push `integration` and fetch it back; its published commit.
fn publish(lab: &Lab) -> CommitId {
    lab.push_branch("integration");
    lab.fetch_work();
    let published = commit_at(lab, "integration@origin");
    assert_eq!(commit_at(lab, "integration"), published, "fixture: publish");
    published
}

/// `integration` moved to a merge of `parents` made by hand, `edit` run on
/// its working copy first; the working copy off it. Its commit.
fn compose(lab: &Lab, parents: &[&str], edit: impl FnOnce(&std::path::Path)) -> CommitId {
    let mut args = vec!["new"];
    for parent in parents {
        args.extend(["-r", *parent]);
    }
    args.extend(["-m", "integration, composed by hand"]);
    lab::jj_in(lab.work_path(), &args);
    edit(lab.work_path());
    lab.jj_work([
        "bookmark",
        "set",
        "integration",
        "-r",
        "@",
        "--allow-backwards",
    ]);
    lab.jj_work(["new", "-r", "main@origin"]);
    commit_at(lab, "integration")
}

/// A bookmark `name` at one commit on `base` that adds `file`.
fn commit_on(lab: &Lab, name: &str, base: &str, file: &str) -> CommitId {
    lab.jj_work(["new", "-r", base, "-m", name]);
    std::fs::write(lab.work_path().join(file), format!("{name}\n")).expect("write file");
    lab.jj_work(["bookmark", "create", name, "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    commit_at(lab, name)
}

fn newest_event(home: &tempfile::TempDir) -> knives::ledger::Entry {
    entries(home)
        .into_iter()
        .rev()
        .find(|entry| entry.subject.as_deref() == Some("integration"))
        .expect("an event of integration")
}

fn records_carrier(event: &knives::ledger::Entry, commit: &CommitId) -> bool {
    event.parents.iter().any(|parent| {
        parent.commit == commit.as_str()
            && parent.branches == ["integration earlier write (carrier, not a member)"]
    })
}

fn records_member(event: &knives::ledger::Entry, commit: &CommitId) -> bool {
    event
        .evidence
        .iter()
        .skip(1)
        .any(|member| member == commit.as_str())
        && !records_carrier(event, commit)
}

/// Whether `revision`'s tree holds `file`: `jj file show` exits 0 with a
/// warning for a path it does not find, so the test is the bytes it prints.
fn has_file(lab: &Lab, revision: &str, file: &str) -> bool {
    let output = std::process::Command::new("jj")
        .args(["--ignore-working-copy", "file", "show", "-r", revision])
        .arg(format!("root:{file}"))
        .current_dir(lab.work_path())
        .output()
        .expect("run jj file show");
    output.status.success() && !output.stdout.is_empty()
}

/// Each value the `  name each drop: --allow-drop …` line of `out` gives,
/// as `--allow-drop VALUE` arguments.
fn named_drops(out: &str) -> Vec<String> {
    let line = out
        .lines()
        .find_map(|line| line.strip_prefix("  name each drop: "))
        .unwrap_or_else(|| panic!("no `name each drop:` line: {out}"));
    line.split("--allow-drop ")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .flat_map(|value| ["--allow-drop".to_owned(), value.to_owned()])
        .collect()
}

/// A cut of `integration` with `drops` ([`named_drops`]) stated.
fn cut_dropping(lab: &Lab, home: &tempfile::TempDir, drops: &[String]) -> std::process::Output {
    let mut args = vec!["cut"];
    args.extend(drops.iter().map(String::as_str));
    knives_release(lab, home, &args)
}

/// releases.md's fast-forward recipe for a fixed branch, as written: every
/// parent in order, then the published head; the tree put back; adopt with
/// its --why; push.
fn recipe_publish(lab: &Lab, home: &tempfile::TempDir) -> CommitId {
    lab.fetch_work();
    let old = commit_at(lab, "integration@origin");
    let pre = commit_at(lab, "integration");
    let mut args: Vec<String> = vec!["rebase".into(), "-r".into(), "integration".into()];
    for parent in release_parents(lab, "integration") {
        args.extend(["-d".into(), parent.as_str().to_owned()]);
    }
    args.extend(["-d".into(), old.as_str().to_owned()]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    lab::jj_in(lab.work_path(), &args);
    lab.jj_work(["restore", "--from", pre.as_str(), "--into", "integration"]);
    let why = format!(
        "fast-forward of {} onto the published head {}",
        pre.as_str(),
        old.as_str()
    );
    let adopted = knives_release(lab, home, &["adopt", "integration", "--why", why.as_str()]);
    assert!(
        adopted.status.success(),
        "fixture: recipe adopt: {}",
        both(&adopted)
    );
    let published = publish(lab);
    assert_eq!(
        release_parents(lab, "integration").last(),
        Some(&old),
        "fixture: the recipe puts the published head last"
    );
    published
}

#[test]
fn a_landing_placed_first_by_the_fast_forward_recipe_stays_a_member_through_two_edits() {
    // Given: W0, a cut of `feat/alpha`, pushed; a release composed by hand
    // of W0, then `feat/land` (a commit on W0, a member built on a recorded
    // write), then `feat/beta`, pushed and
    // recorded by the cut; `feat/gamma` included and published by
    // releases.md's fast-forward recipe, so `feat/land` is the published
    // commit's first parent; then `feat/delta` included (edit 1).
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    let w0 = publish(&lab);
    let land = commit_on(&lab, "feat/land", w0.as_str(), "land.txt");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    compose(&lab, &[w0.as_str(), "feat/land", "feat/beta"], |_| {});
    publish(&lab);
    let cut = knives_release(&lab, &home, &["cut"]);
    assert_ne!(cut.status.code(), Some(3), "fixture: {}", both(&cut));
    let event = newest_event(&home);
    assert!(
        records_carrier(&event, &w0) && records_member(&event, &land),
        "fixture: W0 a carrier, the landing a member: {event:?}"
    );
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let included = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(included.status.success(), "fixture: {}", both(&included));
    recipe_publish(&lab, &home);
    assert_eq!(
        release_parents(&lab, "integration").first(),
        Some(&land),
        "fixture: the landing is the published commit's first parent"
    );
    lab.branch("feat/delta", "delta.txt", "delta\n");
    let edit1 = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(edit1.status.success(), "fixture: {}", both(&edit1));

    // When: the release's members are read, and `feat/eps` is included
    // (edit 2), with no push since the recipe's.
    let members = knives_release(&lab, &home, &["members", "integration"]);
    lab.branch("feat/eps", "eps.txt", "eps\n");
    let edit2 = knives_release(&lab, &home, &["include", "feat/eps"]);

    // Then: the landing is a member, never an earlier write of the release:
    // `members` lists it as a member, edit 2 keeps it as a parent, and the
    // release keeps its file.
    let listed = both(&members);
    let line = listed
        .lines()
        .find(|line| line.contains(land.short()))
        .unwrap_or_else(|| panic!("members names no {}: {listed}", land.short()));
    assert!(!line.contains("carrier"), "{listed}");
    assert!(edit2.status.success(), "{}", both(&edit2));
    assert!(
        release_parents(&lab, "integration").contains(&land),
        "edit 2 left the landing out of the release's parents: {}",
        both(&edit2)
    );
    assert!(has_file(&lab, "integration", "land.txt"));
    assert!(has_file(&lab, "integration", "eps.txt"));
    assert!(!has_file(&lab, "integration", "no-such-file.txt"));
}

#[test]
fn a_landing_on_an_older_write_placed_first_stays_a_member_and_its_drop_is_refused() {
    // Given: W1, a cut of `feat/alpha`, pushed; `feat/beta` included (W2),
    // pushed; `feat/delta`, a landing built on W1, not the newest write;
    // the release published by hand as a merge of `feat/delta` (placed
    // first), W2 and `feat/eps`, and cut.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    let w1 = publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let included = knives_release(&lab, &home, &["include", "feat/beta"]);
    assert!(included.status.success(), "{}", both(&included));
    let w2 = publish(&lab);
    let delta = commit_on(&lab, "feat/delta", w1.as_str(), "delta.txt");
    lab.branch("feat/eps", "eps.txt", "eps\n");
    compose(&lab, &["feat/delta", w2.as_str(), "feat/eps"], |_| {});
    publish(&lab);
    let cut = knives_release(&lab, &home, &["cut"]);
    assert_ne!(cut.status.code(), Some(3), "{}", both(&cut));
    let event = newest_event(&home);

    // When: the release is published by hand again, as a merge of that one
    // and `feat/zeta` that leaves `delta.txt` out, and cut.
    lab.branch("feat/zeta", "zeta.txt", "zeta\n");
    compose(&lab, &["integration", "feat/zeta"], |work| {
        std::fs::remove_file(work.join("delta.txt")).expect("remove delta.txt");
    });
    publish(&lab);
    let before = entries(&home).len();
    let dropped = knives_release(&lab, &home, &["cut"]);

    // Then: `feat/delta` was recorded as a member, not as a carrier, so the
    // cut that leaves its file out is refused, names it, and writes nothing.
    assert!(
        records_member(&event, &delta) && !records_carrier(&event, &delta),
        "{event:?}"
    );
    let out = both(&dropped);
    assert_eq!(dropped.status.code(), Some(3), "{out}");
    assert!(
        out.contains(delta.short()) || out.contains("feat/delta"),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_landing_on_an_older_write_placed_first_with_no_bookmark_stays_a_member() {
    // Given: W1, a cut of `feat/alpha`, pushed; `feat/beta` included (W2),
    // pushed; a landing built on W1, its bookmark gone; the release
    // published by hand as a merge of that landing (placed first) and W2.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    let w1 = publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let included = knives_release(&lab, &home, &["include", "feat/beta"]);
    assert!(included.status.success(), "{}", both(&included));
    let w2 = publish(&lab);
    let landing = commit_on(&lab, "feat/delta", w1.as_str(), "delta.txt");
    compose(&lab, &[landing.as_str(), w2.as_str()], |_| {});
    lab.jj_work(["bookmark", "delete", "feat/delta"]);
    publish(&lab);

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: the landing descends only from W1, not from W2, the newest
    // write, so it is a member, and W2 the carrier.
    assert_ne!(cut.status.code(), Some(3), "{}", both(&cut));
    let event = newest_event(&home);
    assert!(
        records_member(&event, &landing) && records_carrier(&event, &w2),
        "{event:?}"
    );
}

#[test]
fn a_landing_with_no_recorded_write_beside_it_is_refused_whatever_its_bookmark() {
    // Given: W1, a cut of `feat/alpha`, pushed; `feat/land`, a landing on
    // W1, pushed with its bookmark; the release published by hand as a merge
    // of `feat/land` and `feat/beta`, W1 no parent of it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    let w1 = publish(&lab);
    let land = commit_on(&lab, "feat/land", w1.as_str(), "land.txt");
    lab.push_branch("feat/land");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    compose(&lab, &["feat/land", "feat/beta"], |_| {});
    let published = publish(&lab);
    let before = entries(&home).len();

    // When: a plain cut runs; then the forge deletes the merged branch and a
    // fetch removes every ref of it, as GitHub's "delete head branch" does,
    // and the cut runs again.
    let bookmarked = knives_release(&lab, &home, &["cut"]);
    let origin = lab.temp_path().join("origin.git");
    let deleted = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(&origin)
        .args(["update-ref", "-d", "refs/heads/feat/land"])
        .output()
        .expect("run git update-ref");
    assert!(deleted.status.success(), "fixture: {}", both(&deleted));
    lab.fetch_work();
    assert!(
        lab.jj_work_output(["bookmark", "list", "--all-remotes", "feat/land"])
            .trim()
            .is_empty(),
        "fixture: a ref of the landing is left"
    );
    let unbookmarked = knives_release(&lab, &home, &["cut"]);

    // Then: both are refused, name the landing as a parent that holds W1
    // and is no write, and write nothing: neither its bookmark nor its
    // place makes it a member or a release.
    for output in [&bookmarked, &unbookmarked] {
        let out = both(output);
        assert_eq!(output.status.code(), Some(3), "{out}");
        assert!(
            out.contains(&format!(
                "{}, a parent of {}, holds integration's earlier write {}",
                land.short(),
                published.short(),
                w1.short()
            )),
            "{out}"
        );
        assert!(
            out.contains("record it first (`knives release cut --at <commit>`)"),
            "{out}"
        );
    }
    assert_eq!(entries(&home).len(), before);
}

/// The first cut of `feat/alpha` (two lines), pushed; then `integration`
/// published by hand as a merge of that cut and `feat/gamma`, new, with
/// `edit` run on the merge. Returns the lab, its home, the published merge
/// and `feat/gamma`'s commit.
fn published_over_the_first_cut(
    edit: impl FnOnce(&std::path::Path),
) -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    publish(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma one\ngamma two\n");
    compose(&lab, &["integration", "feat/gamma"], edit);
    let published = publish(&lab);
    let gamma = commit_at(&lab, "feat/gamma");
    (lab, home, published, gamma)
}

#[test]
fn a_published_merge_that_drops_a_new_members_line_is_refused_until_allow_loss_records_it() {
    // Given: [`published_over_the_first_cut`], whose merge keeps `gamma
    // one` and drops `gamma two`.
    let (lab, home, published, gamma) = published_over_the_first_cut(|work| {
        std::fs::write(work.join("gamma.txt"), "gamma one\n").expect("write gamma.txt");
    });
    let before = entries(&home).len();

    // When: a plain cut runs.
    let refused = knives_release(&lab, &home, &["cut"]);

    // Then: `feat/gamma` is read against the cut the published merge
    // follows, which never recorded it, so the merge lost its line: the cut
    // is refused, names the line and `--allow-loss`, never the member's
    // `--allow-drop`, and writes nothing.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("gamma two"), "{out}");
    assert!(out.contains("--allow-loss"), "{out}");
    assert!(
        !out.contains(&format!("--allow-drop {}", gamma.short())),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");

    // When: the cut runs with `--allow-loss`.
    let reason = "review: gamma two left out";
    let recorded = knives_release(&lab, &home, &["cut", "--allow-loss", reason]);

    // Then: the published merge is recorded, and its event names the line
    // it lost, with the member, the release that lost it and the reason.
    let out = both(&recorded);
    assert_ne!(recorded.status.code(), Some(3), "{out}");
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&published.as_str().to_owned()));
    assert!(
        event.text.contains(&format!(
            "; lost: gamma.txt:2 (feat/gamma@{}: 1 line(s), lost in {}); why lost: {reason}",
            gamma.short(),
            published.short()
        )),
        "{event:?}"
    );
}

#[test]
fn a_published_merge_that_drops_a_recorded_members_line_is_refused() {
    // Given (control): [`published_over_the_first_cut`], whose merge drops
    // `alpha two`, a line of the cut's own member.
    let (lab, home, _, _) = published_over_the_first_cut(|work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("write alpha.txt");
    });
    let before = entries(&home).len();

    // When: a plain cut runs.
    let refused = knives_release(&lab, &home, &["cut"]);

    // Then: it is refused, and nothing is written.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("alpha two"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_published_merge_that_keeps_its_new_member_whole_is_recorded() {
    // Given (control): [`published_over_the_first_cut`], whose merge keeps
    // every line.
    let (lab, home, published, gamma) = published_over_the_first_cut(|_| {});

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: it records the merge with `feat/gamma` a member, and names no
    // divergence and no drop.
    let out = both(&cut);
    assert_ne!(cut.status.code(), Some(3), "{out}");
    assert!(!out.contains("diverges"), "{out}");
    assert!(!out.contains("--allow-drop"), "{out}");
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&published.as_str().to_owned()));
    assert!(records_member(&event, &gamma), "{event:?}");
}

/// The third review's P12 shape: a cut of `feat/alpha` pushed; `feat/beta`
/// included (W2) and pushed; `feat/gamma` included (W3) and not pushed, the
/// bookmark moved back to W2; then `integration` published by hand as a
/// merge of W2 and `feat/delta`. Returns the lab, its home, the published
/// merge and `feat/gamma`'s commit.
fn published_beside_the_newest_write() -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let included = knives_release(&lab, &home, &["include", "feat/beta"]);
    assert!(included.status.success(), "{}", both(&included));
    let w2 = publish(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma one\ngamma two\n");
    let included = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(included.status.success(), "{}", both(&included));
    lab.jj_work([
        "bookmark",
        "set",
        "integration",
        "-r",
        w2.as_str(),
        "--allow-backwards",
    ]);
    lab.branch("feat/delta", "delta.txt", "delta\n");
    compose(&lab, &[w2.as_str(), "feat/delta"], |_| {});
    let published = publish(&lab);
    let gamma = commit_at(&lab, "feat/gamma");
    (lab, home, published, gamma)
}

#[test]
fn a_fix_forward_that_drops_a_line_of_the_newest_writes_member_is_refused() {
    // Given: [`published_beside_the_newest_write`]; the plain cut refused
    // and run again with the drops it names, which records the published
    // merge; then the fix-forward made with `feat/gamma` as the refusal
    // prints it, except that its merge drops `gamma two`, and pushed.
    let (lab, home, published, _) = published_beside_the_newest_write();
    let refused = knives_release(&lab, &home, &["cut"]);
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "which records {} as it is and names each drop",
            published.short()
        )),
        "{out}"
    );
    let recorded = cut_dropping(&lab, &home, &named_drops(&out));
    assert_ne!(recorded.status.code(), Some(3), "{}", both(&recorded));
    let message = format!("integration, fixed forward on {}", published.short());
    lab.jj_work([
        "new",
        published.short(),
        "feat/gamma",
        "-m",
        message.as_str(),
    ]);
    std::fs::write(lab.work_path().join("gamma.txt"), "gamma one\n").expect("write gamma.txt");
    lab.jj_work(["bookmark", "set", "integration", "-r", "@"]);
    lab.jj_work(["new", "trunk()"]);
    publish(&lab);
    let before = entries(&home).len();

    // When: the cut runs again.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: `feat/gamma` is read against the published merge the
    // fix-forward follows, which never recorded it, so the line its merge
    // dropped is missing: the cut is refused, names it, and writes nothing.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("gamma two"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn the_remedy_on_a_fresh_published_composition_records_it_then_the_fix_forward_as_its_carrier() {
    // Given: W0, a cut of `feat/alpha`, pushed; `feat/beta` included, the
    // newest write, never pushed; then `integration` composed afresh by hand
    // of `feat/alpha` and `feat/gamma`, which holds no recorded write, and
    // pushed.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    let w0 = publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let included = knives_release(&lab, &home, &["include", "feat/beta"]);
    assert!(included.status.success(), "{}", both(&included));
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    compose(&lab, &["feat/alpha", "feat/gamma"], |_| {});
    let published = publish(&lab);
    let reaches_w0 = format!("{} & ::{}", w0.as_str(), published.as_str());
    assert!(
        lab.jj_work_output([
            "log",
            "--no-graph",
            "-r",
            reaches_w0.as_str(),
            "-T",
            "commit_id"
        ])
        .is_empty(),
        "fixture: the fresh composition holds no recorded write"
    );

    // When: the plain cut runs; then again with the drops it names.
    let refused = knives_release(&lab, &home, &["cut"]);
    let out = both(&refused);
    let recorded = cut_dropping(&lab, &home, &named_drops(&out));

    // Then: the refusal says to record the published composition first, and
    // the second run records it with its own parents as members.
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(!out.contains("--allow-backwards"), "{out}");
    assert!(
        out.contains(&format!(
            "which records {} as it is and names each drop",
            published.short()
        )),
        "{out}"
    );
    assert_ne!(recorded.status.code(), Some(3), "{}", both(&recorded));
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&published.as_str().to_owned()));
    assert!(
        records_member(&event, &commit_at(&lab, "feat/gamma")),
        "{event:?}"
    );

    // When: the fix-forward is made with `feat/beta` as the refusal prints
    // it, pushed, and cut.
    let message = format!("integration, fixed forward on {}", published.short());
    lab.jj_work([
        "new",
        published.short(),
        "feat/beta",
        "-m",
        message.as_str(),
    ]);
    lab.jj_work(["bookmark", "set", "integration", "-r", "@"]);
    lab.jj_work(["new", "trunk()"]);
    let forward = publish(&lab);
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: it records the merge with the published composition, now the
    // newest recorded write, as its carrier and `feat/beta` as a member.
    let out = both(&cut);
    assert_ne!(cut.status.code(), Some(3), "{out}");
    assert!(!out.contains("--allow-drop"), "{out}");
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&forward.as_str().to_owned()));
    assert!(records_carrier(&event, &published), "{event:?}");
    assert!(
        records_member(&event, &commit_at(&lab, "feat/beta")),
        "{event:?}"
    );
}

/// A commit on `base` that writes `files`, its bookmark `name` created there
/// or moved there; the working copy off it. Its commit.
fn commit_files(lab: &Lab, name: &str, base: &str, files: &[(&str, &str)]) -> CommitId {
    lab.jj_work(["new", "-r", base, "-m", name]);
    for (file, content) in files {
        std::fs::write(lab.work_path().join(file), content).expect("write file");
    }
    lab.jj_work(["bookmark", "set", name, "-r", "@", "--allow-backwards"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    commit_at(lab, name)
}

/// W0, a cut of `feat/alpha`, pushed; then P1, published by hand as a merge
/// of W0 and `feat/beta`, a release the ledger never records. Returns the
/// lab, its home and P1.
fn unrecorded_release_over_the_first_cut() -> (Lab, tempfile::TempDir, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    let w0 = publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta one\nbeta two\n");
    compose(&lab, &[w0.as_str(), "feat/beta"], |_| {});
    let p1 = publish(&lab);
    (lab, home, p1)
}

#[test]
fn an_unrecorded_release_under_the_published_commit_is_refused_until_it_is_recorded_first() {
    for release_last in [false, true] {
        // Given: [`unrecorded_release_over_the_first_cut`], a lane's base
        // branch at P1, and `feat/land`, a landing on W0 whose bookmark is
        // gone; then P2 published by hand as a merge of P1 and the landing,
        // P1 first (a compose script's order) or last (knives' fast-forward
        // recipe's).
        let (lab, home, p1) = unrecorded_release_over_the_first_cut();
        lab.jj_work(["bookmark", "create", "lane/base", "-r", p1.as_str()]);
        let w0 = release_parents(&lab, p1.as_str())[0].clone();
        let land = commit_files(&lab, "feat/land", w0.as_str(), &[("land.txt", "land\n")]);
        let parents = if release_last {
            [land.as_str(), p1.as_str()]
        } else {
            [p1.as_str(), land.as_str()]
        };
        compose(&lab, &parents, |_| {});
        let p2 = publish(&lab);
        lab.jj_work(["bookmark", "delete", "feat/land"]);
        let before = entries(&home).len();

        // When: a plain cut runs; then P1 is recorded with `--at`; then the
        // plain cut runs again.
        let plain = knives_release(&lab, &home, &["cut"]);
        let after_refusal = entries(&home).len();
        let older = knives_release(&lab, &home, &["cut", "--at", p1.as_str()]);
        let older_event = newest_event(&home);
        let cut = knives_release(&lab, &home, &["cut"]);

        // Then: the plain cut is refused, names P1 and the landing, each a
        // parent that holds W0 and is no write, whatever P1's place and its
        // bookmark, offers no `--allow-drop` for P1, and writes nothing.
        // `--at` records P1 with W0 its carrier; the cut then records P2
        // with P1 its carrier and the landing a member, never P1 a member.
        let out = both(&plain);
        assert_eq!(plain.status.code(), Some(3), "{release_last}: {out}");
        for parent in [&p1, &land] {
            assert!(
                out.contains(&format!(
                    "{}, a parent of {}, holds integration's earlier write {}",
                    parent.short(),
                    p2.short(),
                    w0.short()
                )),
                "{release_last}: {out}"
            );
        }
        assert!(
            !out.contains(&format!("--allow-drop {}", p1.short())),
            "{release_last}: {out}"
        );
        assert_eq!(after_refusal, before, "{release_last}: {out}");
        assert_ne!(older.status.code(), Some(3), "{}", both(&older));
        assert_eq!(older_event.evidence.first(), Some(&p1.as_str().to_owned()));
        assert!(records_carrier(&older_event, &w0), "{older_event:?}");
        let out = both(&cut);
        assert_ne!(cut.status.code(), Some(3), "{release_last}: {out}");
        let event = newest_event(&home);
        assert_eq!(event.evidence.first(), Some(&p2.as_str().to_owned()));
        assert!(records_carrier(&event, &p1), "{event:?}");
        assert!(records_member(&event, &land), "{event:?}");
        assert!(!records_member(&event, &p1), "{event:?}");
    }
}

#[test]
fn a_merge_landing_with_no_ref_placed_first_is_refused_never_read_as_a_carrier() {
    // Given: W1, a cut of `feat/alpha`, pushed; a landing, a merge of W1
    // (first) and `feat/x`'s line, with no ref of its
    // own; the release published by hand as a merge of that landing (placed
    // first) and `feat/beta`. A parent count cannot tell it from a release
    // made as a merge on W1.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    let w1 = publish(&lab);
    lab.branch("feat/x", "x.txt", "x one\nx two\n");
    lab::jj_in(
        lab.work_path(),
        &[
            "new",
            "-r",
            w1.as_str(),
            "-r",
            "feat/x",
            "-m",
            "x landing on W1",
        ],
    );
    let landing = lab.jj_work_output(["log", "--no-graph", "-r", "@", "-T", "commit_id"]);
    let landing = CommitId::new(landing.trim());
    lab.jj_work(["new", "-r", "main@origin"]);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    compose(&lab, &[landing.as_str(), "feat/beta"], |_| {});
    let published = publish(&lab);
    let before = entries(&home).len();

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: it is refused, names the landing as a parent that holds W1 and
    // is no write, and writes nothing: the landing is never recorded as an
    // earlier write, which no later gate would check.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "{}, a parent of {}, holds integration's earlier write {}",
            landing.short(),
            published.short(),
            w1.short()
        )),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");
}

/// [`unrecorded_release_over_the_first_cut`], P1 then recorded with
/// `--at`; `feat/land`, a landing on P1 that adds `land.txt`; then P2,
/// published by hand as a merge of P1 and `feat/land`, with `edit` run on
/// it. Returns the lab, its home and the landing.
fn landing_on_a_recorded_release(
    edit: impl FnOnce(&std::path::Path),
) -> (Lab, tempfile::TempDir, CommitId) {
    let (lab, home, p1) = unrecorded_release_over_the_first_cut();
    let older = knives_release(&lab, &home, &["cut", "--at", p1.as_str()]);
    assert_ne!(older.status.code(), Some(3), "fixture: {}", both(&older));
    let land = commit_files(
        &lab,
        "feat/land",
        p1.as_str(),
        &[("land.txt", "land one\nland two\n")],
    );
    compose(&lab, &[p1.as_str(), "feat/land"], edit);
    publish(&lab);
    (lab, home, land)
}

#[test]
fn a_landing_whose_own_line_the_published_commit_drops_is_refused() {
    // Given: [`landing_on_a_recorded_release`], whose merge P2 drops `land
    // two`, a line of the landing's own.
    let (lab, home, land) = landing_on_a_recorded_release(|work| {
        std::fs::write(work.join("land.txt"), "land one\n").expect("write land.txt");
    });
    let before = entries(&home).len();

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: it is refused, names that line and `--allow-loss`, never the
    // landing's `--allow-drop`, and writes nothing.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("land two"), "{out}");
    assert!(out.contains("--allow-loss"), "{out}");
    assert!(
        !out.contains(&format!("--allow-drop {}", land.short())),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_landing_on_the_carrier_never_answers_for_a_member_under_it() {
    // Given: [`landing_on_a_recorded_release`], whose merge P2 drops `beta
    // two`, a line of `feat/beta`, P1's member. `feat/land` descends from
    // `feat/beta` only through P1.
    let (lab, home, land) = landing_on_a_recorded_release(|work| {
        std::fs::write(work.join("beta.txt"), "beta one\n").expect("write beta.txt");
    });
    let before = entries(&home).len();

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: the lost line is still read: the cut is refused naming it with
    // `feat/beta` and `--allow-loss`, never blaming the landing, and writes
    // nothing.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("beta two"), "{out}");
    let beta = commit_at(&lab, "feat/beta");
    assert!(
        out.contains("--allow-loss") && out.contains(beta.short()),
        "{out}"
    );
    assert!(
        !out.contains(&format!("--allow-drop {}", beta.short())),
        "{out}"
    );
    // The landing is named only in the plan's rows: no missing row, lost
    // member or drop flag names it.
    assert!(
        !out.contains("!! feat/land")
            && !out.contains(&format!("feat/land@{}", land.short()))
            && !out.contains(&format!("--allow-drop {}", land.short())),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_fresh_composition_is_refused_until_pushed_then_its_record_refuses_a_new_members_lost_line() {
    // Given: W1, a cut of `feat/alpha`, pushed; then `integration` composed
    // afresh by hand of `feat/alpha` and `feat/gamma` (five lines), its third
    // line left out, and not pushed: a composition that does not descend
    // from the published W1.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    publish(&lab);
    lab.branch("feat/gamma", "gamma.txt", "g1\ng2\ng3\ng4\ng5\n");
    let composition = compose(&lab, &["feat/alpha", "feat/gamma"], |work| {
        std::fs::write(work.join("gamma.txt"), "g1\ng2\ng4\ng5\n").expect("write gamma.txt");
    });
    let before = entries(&home).len();

    // When: a plain cut runs; then the composition is pushed and cut again.
    let unpushed = knives_release(&lab, &home, &["cut"]);
    let bookmark = commit_at(&lab, "integration");
    publish(&lab);
    let pushed = knives_release(&lab, &home, &["cut"]);

    // Then: the first is refused with the push and makes no commit; the
    // second reads `feat/gamma` against W1, the newest recorded write, which
    // never recorded it, so the lost line is missing: refused, named, and
    // nothing is written by either.
    let out = both(&unpushed);
    assert_eq!(unpushed.status.code(), Some(3), "{out}");
    assert!(
        out.contains("push integration, then `knives release cut`"),
        "{out}"
    );
    assert_eq!(bookmark, composition, "{out}");
    let out = both(&pushed);
    assert_eq!(pushed.status.code(), Some(3), "{out}");
    assert!(out.contains("‹g3›"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_composition_on_a_rewrite_of_the_published_release_is_refused_until_pushed() {
    // Given: W1, a cut of `feat/alpha`, pushed; P1, published by hand as a
    // merge of W1 and `feat/gamma`, and recorded; then P1 reworded here, the
    // remote still at P1, and a composition of the rewrite and `feat/zeta`,
    // not pushed.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    let w1 = publish(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    compose(&lab, &[w1.as_str(), "feat/gamma"], |_| {});
    publish(&lab);
    let recorded = knives_release(&lab, &home, &["cut"]);
    assert_ne!(
        recorded.status.code(),
        Some(3),
        "fixture: {}",
        both(&recorded)
    );
    lab.jj_work(["describe", "-r", "integration", "-m", "P1, reworded"]);
    let rewrite = commit_at(&lab, "integration");
    lab.branch("feat/zeta", "zeta.txt", "zeta\n");
    let composition = compose(&lab, &[rewrite.as_str(), "feat/zeta"], |_| {});
    let before = entries(&home).len();

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: it is refused with the push, makes no commit, and writes
    // nothing.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(
        out.contains("push integration, then `knives release cut`"),
        "{out}"
    );
    assert_eq!(commit_at(&lab, "integration"), composition, "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_hand_composition_before_the_first_push_is_refused() {
    // Given: W1, a cut of `feat/alpha`, never pushed, so the publish remote
    // names no commit of `integration`; then `integration` composed by hand
    // of W1 and `feat/gamma`.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    let w1 = commit_at(&lab, "integration");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let composition = compose(&lab, &[w1.as_str(), "feat/gamma"], |_| {});
    let before = entries(&home).len();

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: refused with the push, no commit made, nothing written.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("which names no commit"), "{out}");
    assert!(
        out.contains("push integration, then `knives release cut`"),
        "{out}"
    );
    assert_eq!(commit_at(&lab, "integration"), composition, "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn an_include_then_a_cut_before_the_push_keeps_a_member_the_record_kept() {
    // Given: W1, a cut of `feat/alpha` (two lines), pushed; P1, published by
    // hand as a merge of W1 and `feat/gamma`, and recorded, which keeps
    // `feat/alpha` through W1; then `include feat/zeta`, whose edit leaves W1
    // out, and a cut of that write before it is pushed.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    let w1 = publish(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    compose(&lab, &[w1.as_str(), "feat/gamma"], |_| {});
    publish(&lab);
    let recorded = knives_release(&lab, &home, &["cut"]);
    assert_ne!(
        recorded.status.code(),
        Some(3),
        "fixture: {}",
        both(&recorded)
    );
    lab.branch("feat/zeta", "zeta.txt", "zeta\n");
    let included = knives_release(&lab, &home, &["include", "feat/zeta"]);
    assert_ne!(
        included.status.code(),
        Some(3),
        "fixture: {}",
        both(&included)
    );

    // When: the write is cut before it is pushed.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: the cut goes ahead, and its event keeps `feat/alpha`, which it
    // carries but does not merge.
    assert_ne!(cut.status.code(), Some(3), "{}", both(&cut));
    let event = newest_event(&home);
    assert!(event.text.starts_with("cut integration as"), "{event:?}");
    assert!(
        records_member(&event, &commit_at(&lab, "feat/alpha")),
        "{event:?}"
    );
}

#[test]
fn a_fixed_branch_composition_on_the_published_release_refuses_until_pushed() {
    // Given: W1, a cut of `feat/alpha`, pushed; then an unpushed
    // composition on W1 with a whole new `feat/gamma`. Its own parent set
    // does not contain the published release's carrier after a candidate
    // rebuild, so building another cut would lose W1's recorded members from
    // the event.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    let w1 = publish(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let composition = compose(&lab, &[w1.as_str(), "feat/gamma"], |_| {});
    let before = entries(&home).len();

    // When: a plain cut runs before the composition is pushed.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: it refuses and writes nothing, because fixed-branch recording
    // takes the exact published commit. The remedy names the push before the
    // next cut.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(
        out.contains("push integration, then `knives release cut`"),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");
    assert_eq!(commit_at(&lab, "integration"), composition, "{out}");
}

#[test]
fn a_member_the_published_commit_holds_through_its_carrier_stays_recorded() {
    // Given: W1, a cut of `feat/alpha` (two lines), pushed; P1, published by
    // hand as a merge of W1 and `feat/gamma`, and recorded; then P2,
    // published by hand as a merge of P1 and `feat/zeta`, without `alpha
    // two`, a line of W1's member that P1 holds only through W1.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    let w1 = publish(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    compose(&lab, &[w1.as_str(), "feat/gamma"], |_| {});
    let p1 = publish(&lab);
    let recorded = knives_release(&lab, &home, &["cut"]);
    assert_ne!(
        recorded.status.code(),
        Some(3),
        "fixture: {}",
        both(&recorded)
    );
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&p1.as_str().to_owned()));
    lab.branch("feat/zeta", "zeta.txt", "zeta\n");
    compose(&lab, &[p1.as_str(), "feat/zeta"], |work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("write alpha.txt");
    });
    publish(&lab);
    let before = entries(&home).len();

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: P1's record kept `feat/alpha` a recorded member through its
    // carrier, so P2's cut is refused, names `alpha two`, and writes
    // nothing.
    assert!(
        records_member(&event, &commit_at(&lab, "feat/alpha")),
        "{event:?}"
    );
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("alpha two"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_member_whose_line_a_record_waives_stays_recorded() {
    // Given: W1, a cut of `feat/alpha` (`alpha one`, `alpha two`), pushed;
    // P1, published by hand as a merge of W1 and `feat/gamma` without `alpha
    // two`, recorded with `--allow-loss`; then P2, published as a merge of
    // P1 and `feat/zeta` that also drops `alpha one`, which P1 held.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    let w1 = publish(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let p1 = compose(&lab, &[w1.as_str(), "feat/gamma"], |work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("write alpha.txt");
    });
    publish(&lab);
    let recorded = knives_release(
        &lab,
        &home,
        &["cut", "--allow-loss", "review: P1 dropped alpha two"],
    );
    assert_ne!(
        recorded.status.code(),
        Some(3),
        "fixture: {}",
        both(&recorded)
    );
    let event = newest_event(&home);
    lab.branch("feat/zeta", "zeta.txt", "zeta\n");
    compose(&lab, &[p1.as_str(), "feat/zeta"], |work| {
        std::fs::write(work.join("alpha.txt"), "").expect("write alpha.txt");
    });
    publish(&lab);
    let before = entries(&home).len();

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: P1's record kept `feat/alpha`, whose line it waived, so P2's cut
    // is refused, names `alpha one`, and writes nothing.
    assert_eq!(event.evidence.first(), Some(&p1.as_str().to_owned()));
    assert!(
        records_member(&event, &commit_at(&lab, "feat/alpha")),
        "{event:?}"
    );
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("alpha one"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_member_another_member_descends_from_stays_recorded() {
    // Given: W1, a cut of `feat/alpha`, pushed; `feat/alpha2`, a commit on
    // `feat/alpha`; then P1, published by hand as a merge of W1 and
    // `feat/alpha2`, which reaches `feat/alpha` by ancestry.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    let w1 = publish(&lab);
    let alpha = commit_at(&lab, "feat/alpha");
    commit_files(
        &lab,
        "feat/alpha2",
        alpha.as_str(),
        &[("alpha2.txt", "alpha2\n")],
    );
    let p1 = compose(&lab, &[w1.as_str(), "feat/alpha2"], |_| {});
    publish(&lab);

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: P1 is recorded, and its event keeps `feat/alpha`, which it does
    // not merge.
    assert_ne!(cut.status.code(), Some(3), "{}", both(&cut));
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&p1.as_str().to_owned()));
    assert!(records_member(&event, &alpha), "{event:?}");
}

#[test]
fn a_member_rewritten_in_place_stays_recorded_by_its_recorded_commit() {
    // Given: W1, a cut of `feat/alpha`, pushed; `feat/alpha` then reworded,
    // which hides the recorded commit; then P1, published by hand as a merge
    // of W1, the rewrite and `feat/gamma`.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    let w1 = publish(&lab);
    let alpha = commit_at(&lab, "feat/alpha");
    lab.jj_work(["describe", "-r", "feat/alpha", "-m", "feat/alpha, reworded"]);
    let rewrite = commit_at(&lab, "feat/alpha");
    assert_ne!(rewrite, alpha, "fixture: the describe rewrote feat/alpha");
    // The describe rebased the local `integration` onto the rewrite; the
    // publish remote still holds W1, the commit P1 merges.
    let rebased = commit_at(&lab, "integration");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let p1 = compose(&lab, &[w1.as_str(), rewrite.as_str(), "feat/gamma"], |_| {});
    if rebased != w1 {
        lab.jj_work(["abandon", rebased.as_str()]);
    }
    publish(&lab);

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: P1 is recorded, and its event keeps the recorded `feat/alpha`,
    // which P1 carries through its rewrite.
    assert_ne!(cut.status.code(), Some(3), "{}", both(&cut));
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&p1.as_str().to_owned()));
    assert!(records_member(&event, &alpha), "{event:?}");
}

#[test]
fn a_member_kept_by_a_record_stays_recorded_past_an_edit_and_the_next_record() {
    // Given: W1, a cut of `feat/alpha` (two lines), pushed; P1, published by
    // hand as a merge of W1 and `feat/gamma`, and recorded, which keeps
    // `feat/alpha` a recorded member through W1; then `include feat/zeta`,
    // whose edit event lists only its parents, pushed and recorded.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    let w1 = publish(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    compose(&lab, &[w1.as_str(), "feat/gamma"], |_| {});
    publish(&lab);
    let recorded = knives_release(&lab, &home, &["cut"]);
    assert_ne!(
        recorded.status.code(),
        Some(3),
        "fixture: {}",
        both(&recorded)
    );
    lab.branch("feat/zeta", "zeta.txt", "zeta\n");
    let included = knives_release(&lab, &home, &["include", "feat/zeta"]);
    assert_ne!(
        included.status.code(),
        Some(3),
        "fixture: {}",
        both(&included)
    );
    let edit = publish(&lab);
    let after_edit = knives_release(&lab, &home, &["cut"]);
    let event = newest_event(&home);

    // When: P3, published by hand as a merge of that edit and `feat/eta`
    // without `alpha two`, is cut.
    lab.branch("feat/eta", "eta.txt", "eta\n");
    compose(&lab, &[edit.as_str(), "feat/eta"], |work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("write alpha.txt");
    });
    publish(&lab);
    let before = entries(&home).len();
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: the edit's record kept `feat/alpha`, which it carries but does
    // not merge, so P3's cut is refused, names `alpha two`, and writes
    // nothing.
    assert_ne!(after_edit.status.code(), Some(3), "{}", both(&after_edit));
    assert_eq!(event.evidence.first(), Some(&edit.as_str().to_owned()));
    assert!(
        records_member(&event, &commit_at(&lab, "feat/alpha")),
        "{event:?}"
    );
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("alpha two"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_record_on_the_newest_write_is_not_held_to_a_line_that_write_already_lacked() {
    // Given: W1, a cut of `feat/alpha` (two lines), pushed; P1, published by
    // hand as a merge of W1 and `feat/gamma` without `alpha two`, recorded
    // with `--allow-loss`; then P2, published by hand as a merge of P1 and
    // `feat/zeta`, a branch on the trunk, that keeps P1's tree: the shape of
    // the next release with a member off the trunk.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    let w1 = publish(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let p1 = compose(&lab, &[w1.as_str(), "feat/gamma"], |work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("write alpha.txt");
    });
    publish(&lab);
    let recorded = knives_release(
        &lab,
        &home,
        &["cut", "--allow-loss", "review: P1 dropped alpha two"],
    );
    assert_ne!(
        recorded.status.code(),
        Some(3),
        "fixture: {}",
        both(&recorded)
    );
    assert_eq!(
        newest_event(&home).evidence.first(),
        Some(&p1.as_str().to_owned())
    );
    lab.branch("feat/zeta", "zeta.txt", "zeta\n");
    let p2 = compose(&lab, &[p1.as_str(), "feat/zeta"], |_| {});
    publish(&lab);

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: `alpha two`, which P1 already lacked, is carried forward from
    // P1: P2 is recorded with P1 its carrier and no drop named.
    let out = both(&cut);
    assert_ne!(cut.status.code(), Some(3), "{out}");
    assert!(!out.contains("--allow-drop"), "{out}");
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&p2.as_str().to_owned()));
    assert!(records_carrier(&event, &p1), "{event:?}");
}

#[test]
fn a_change_by_hand_no_member_explains_refuses_the_record_of_a_published_commit() {
    // Given: [`published_over_the_first_cut`], whose merge also rewrites
    // the trunk's `README.md` and adds `stray.txt`, which no member adds.
    let (lab, home, _, _) = published_over_the_first_cut(|work| {
        std::fs::write(work.join("README.md"), "changed by hand\n").expect("write README.md");
        std::fs::write(work.join("stray.txt"), "stray\n").expect("write stray.txt");
    });
    let before = entries(&home).len();

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: the drift is measured from the cut the commit was made on, so
    // both files are named and nothing is written.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(
        out.contains("README.md") && out.contains("stray.txt"),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");
}

/// [`unrecorded_release_over_the_first_cut`] (P1 = W0 + `feat/beta`), P1
/// then recorded with `--at`; then P2 published by hand as a merge of P1 and
/// `feat/gamma`, `edit` run on it. Returns the lab, its home, P2 and
/// `feat/beta`.
fn over_a_release_recorded_with_at(
    edit: impl FnOnce(&std::path::Path),
) -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let (lab, home, p1) = unrecorded_release_over_the_first_cut();
    let older = knives_release(&lab, &home, &["cut", "--at", p1.as_str()]);
    assert_ne!(older.status.code(), Some(3), "fixture: {}", both(&older));
    let beta = commit_at(&lab, "feat/beta");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    compose(&lab, &[p1.as_str(), "feat/gamma"], edit);
    let p2 = publish(&lab);
    (lab, home, p2, beta)
}

#[test]
fn a_member_of_a_release_recorded_with_at_is_kept_by_the_next_record() {
    // Given: [`over_a_release_recorded_with_at`], P2 keeping every line.
    let (lab, home, p2, beta) = over_a_release_recorded_with_at(|_| {});

    // When: the cut runs; then P3 is published by hand as a merge of P2 and
    // `feat/zeta` that drops `beta two`, and cut.
    let recorded = knives_release(&lab, &home, &["cut"]);
    let event = newest_event(&home);
    lab.branch("feat/zeta", "zeta.txt", "zeta\n");
    compose(&lab, &[p2.as_str(), "feat/zeta"], |work| {
        std::fs::write(work.join("beta.txt"), "beta one\n").expect("write beta.txt");
    });
    publish(&lab);
    let before = entries(&home).len();
    let dropped = knives_release(&lab, &home, &["cut"]);

    // Then: P2's record keeps `feat/beta`, P1's member, through its carrier,
    // so P3's cut is refused naming `beta two`, and writes nothing.
    assert_ne!(recorded.status.code(), Some(3), "{}", both(&recorded));
    assert!(records_member(&event, &beta), "{event:?}");
    let out = both(&dropped);
    assert_eq!(dropped.status.code(), Some(3), "{out}");
    assert!(out.contains("beta two"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_line_of_a_member_of_the_release_it_follows_the_record_lacks_is_refused() {
    // Given: [`over_a_release_recorded_with_at`], P2 dropping `beta two`, a
    // line of `feat/beta`, P1's member, that no member of P2 rewrites.
    let (lab, home, _, beta) = over_a_release_recorded_with_at(|work| {
        std::fs::write(work.join("beta.txt"), "beta one\n").expect("write beta.txt");
    });
    let before = entries(&home).len();

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: refused, naming the line, the member and `--allow-loss`, never
    // the member's `--allow-drop`, and nothing is written.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("beta two"), "{out}");
    assert!(
        out.contains("--allow-loss") && out.contains(beta.short()),
        "{out}"
    );
    assert!(
        !out.contains(&format!("--allow-drop {}", beta.short())),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_line_a_later_member_kept_of_a_member_it_rewrites_is_still_audited() {
    // Given: [`unrecorded_release_over_the_first_cut`], P1 recorded with
    // `--at`; `feat/rewrite` (a commit on `feat/beta`, P1's member, that
    // rewrites `beta one`); and P2 published by hand as a merge of P1 and
    // `feat/rewrite` that also drops `beta two`, which `feat/rewrite` kept.
    let (lab, home, p1) = unrecorded_release_over_the_first_cut();
    let older = knives_release(&lab, &home, &["cut", "--at", p1.as_str()]);
    assert_ne!(older.status.code(), Some(3), "fixture: {}", both(&older));
    let _rewrite = commit_files(
        &lab,
        "feat/rewrite",
        "feat/beta",
        &[("beta.txt", "beta ONE\nbeta two\n")],
    );
    compose(&lab, &[p1.as_str(), "feat/rewrite"], |work| {
        std::fs::write(work.join("beta.txt"), "beta ONE\n").expect("write beta.txt");
    });
    publish(&lab);
    let before = entries(&home).len();

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: the composition gate reads `feat/beta` by its own lines. A
    // later member's ancestry does not excuse a line P2 drops.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("beta two"), "{out}");
    let beta = commit_at(&lab, "feat/beta");
    assert!(
        out.contains("--allow-loss") && out.contains(beta.short()),
        "{out}"
    );
    assert!(
        !out.contains(&format!("--allow-drop {}", beta.short())),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");
}

/// Two releases published one on the other and never recorded:
/// [`unrecorded_release_over_the_first_cut`] (P0 = W0 + `feat/beta`), a
/// lane's base branch at P0, and `feat/land`, a landing on W0 whose bookmark
/// is gone; P1 published as a merge of P0 and the landing; then P2 published
/// as a merge of P1 and `feat/gamma`, `edit` run on it. Returns the lab, its
/// home, P0, P1, P2, the landing and `feat/beta`.
fn two_unrecorded_releases(
    edit: impl FnOnce(&std::path::Path),
) -> (Lab, tempfile::TempDir, [CommitId; 3], CommitId, CommitId) {
    let (lab, home, p0) = unrecorded_release_over_the_first_cut();
    lab.jj_work(["bookmark", "create", "lane/base", "-r", p0.as_str()]);
    let w0 = release_parents(&lab, p0.as_str())[0].clone();
    let land = commit_files(&lab, "feat/land", w0.as_str(), &[("land.txt", "land\n")]);
    compose(&lab, &[p0.as_str(), "feat/land"], |_| {});
    let p1 = publish(&lab);
    lab.jj_work(["bookmark", "delete", "feat/land"]);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    compose(&lab, &[p1.as_str(), "feat/gamma"], edit);
    let p2 = publish(&lab);
    let beta = commit_at(&lab, "feat/beta");
    (lab, home, [p0, p1, p2], land, beta)
}

/// Each run of the walk shape of [`two_unrecorded_releases`] that must be
/// refused before P0 and P1 are recorded in order: a plain cut, which names
/// P1, then `--at P1`, which names P0 and the landing, each writing nothing.
fn refused_until_recorded_in_order(
    (lab, home): (&Lab, &tempfile::TempDir),
    [p0, p1, p2]: &[CommitId; 3],
    land: &CommitId,
) {
    let before = entries(home).len();
    let plain = knives_release(lab, home, &["cut"]);
    let newer_first = knives_release(lab, home, &["cut", "--at", p1.as_str()]);
    for (output, published, unknown) in [(&plain, p2, vec![p1]), (&newer_first, p1, vec![p0, land])]
    {
        let out = both(output);
        assert_eq!(output.status.code(), Some(3), "{out}");
        for parent in unknown {
            assert!(
                out.contains(&format!(
                    "{}, a parent of {}, holds integration's earlier write",
                    parent.short(),
                    published.short()
                )),
                "{out}"
            );
        }
    }
    assert_eq!(entries(home).len(), before);
    for older in [p0, p1] {
        let recorded = knives_release(lab, home, &["cut", "--at", older.as_str()]);
        assert_ne!(recorded.status.code(), Some(3), "{}", both(&recorded));
        assert_eq!(
            newest_event(home).evidence.first(),
            Some(&older.as_str().to_owned())
        );
    }
}

#[test]
fn releases_recorded_in_order_refuse_a_line_lost_below_them() {
    // Given: [`two_unrecorded_releases`], P2 dropping `beta two`, a line of
    // P0's member, as round 7's walk recorded it with only a note.
    let (lab, home, releases, land, beta) = two_unrecorded_releases(|work| {
        std::fs::write(work.join("beta.txt"), "beta one\n").expect("write beta.txt");
    });

    // When: P2 is cut, refused until P0 and P1 are recorded in order; then
    // cut again.
    refused_until_recorded_in_order((&lab, &home), &releases, &land);
    let before = entries(&home).len();
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: the record of P1 kept `feat/beta` through its carrier, so P2's
    // cut is refused, names `beta two`, `feat/beta` and `--allow-loss`, and
    // writes nothing.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("beta two"), "{out}");
    assert!(
        out.contains("--allow-loss") && out.contains(beta.short()),
        "{out}"
    );
    assert!(
        !out.contains(&format!("--allow-drop {}", beta.short())),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn releases_recorded_in_order_then_record_the_newest_that_keeps_every_line() {
    // Given (control): [`two_unrecorded_releases`], P2 keeping every line.
    let (lab, home, releases, land, beta) = two_unrecorded_releases(|_| {});

    // When: P2 is cut, refused until P0 and P1 are recorded in order; then
    // cut again.
    refused_until_recorded_in_order((&lab, &home), &releases, &land);
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: P2 is recorded with P1 its carrier, and its event keeps
    // `feat/beta` and the landing, the members of the releases under it.
    let out = both(&cut);
    assert_ne!(cut.status.code(), Some(3), "{out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&releases[2].as_str().to_owned())
    );
    assert!(records_carrier(&event, &releases[1]), "{event:?}");
    assert!(records_member(&event, &beta), "{event:?}");
    assert!(records_member(&event, &land), "{event:?}");
}

#[test]
fn a_landing_under_a_published_release_is_never_taken_for_the_release_it_was_made_on() {
    // Given: [`unrecorded_release_over_the_first_cut`] (P0), recorded with
    // `--at`; `feat/land`, a commit on P0 that adds `land one` and `land
    // two`, its bookmark gone; P1 published by hand as a merge of the landing
    // (first) and `feat/delta`; then P2 as a merge of P1 and `feat/gamma`
    // that drops `land two`. P0 is no parent of P1.
    let (lab, home, p0) = unrecorded_release_over_the_first_cut();
    let older = knives_release(&lab, &home, &["cut", "--at", p0.as_str()]);
    assert_ne!(older.status.code(), Some(3), "fixture: {}", both(&older));
    let land = commit_files(
        &lab,
        "feat/land",
        p0.as_str(),
        &[("land.txt", "land one\nland two\n")],
    );
    lab.jj_work(["bookmark", "delete", "feat/land"]);
    lab.branch("feat/delta", "delta.txt", "delta\n");
    compose(&lab, &[land.as_str(), "feat/delta"], |_| {});
    let p1 = publish(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    compose(&lab, &[p1.as_str(), "feat/gamma"], |work| {
        std::fs::write(work.join("land.txt"), "land one\n").expect("write land.txt");
    });
    let p2 = publish(&lab);
    let before = entries(&home).len();

    // When: a plain cut runs; then `--at P1`.
    let plain = knives_release(&lab, &home, &["cut"]);
    let at_p1 = knives_release(&lab, &home, &["cut", "--at", p1.as_str()]);

    // Then: each is refused and writes nothing: the plain cut names P1, and
    // `--at P1` names the landing, each a parent that holds P0 and is no
    // write. The landing is never read as P1's release, so its lines are
    // never left unread.
    for (output, published, unknown) in [(&plain, &p2, &p1), (&at_p1, &p1, &land)] {
        let out = both(output);
        assert_eq!(output.status.code(), Some(3), "{out}");
        assert!(
            out.contains(&format!(
                "{}, a parent of {}, holds integration's earlier write {}",
                unknown.short(),
                published.short(),
                p0.short()
            )),
            "{out}"
        );
    }
    assert_eq!(entries(&home).len(), before);
}

#[test]
fn at_records_only_a_commit_the_publish_remote_holds_newer_than_the_newest_write() {
    // Given: [`unrecorded_release_over_the_first_cut`] (P1 = W0 +
    // `feat/beta`), P1 recorded by a plain cut; then `feat/gamma`, which the
    // publish remote does not hold.
    let (lab, home, p1) = unrecorded_release_over_the_first_cut();
    let recorded = knives_release(&lab, &home, &["cut"]);
    assert_ne!(
        recorded.status.code(),
        Some(3),
        "fixture: {}",
        both(&recorded)
    );
    let w0 = release_parents(&lab, p1.as_str())[0].clone();
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let gamma = commit_at(&lab, "feat/gamma");
    let before = entries(&home).len();

    // When: `--at` names `feat/gamma`, W0 and P1.
    let unheld = knives_release(&lab, &home, &["cut", "--at", gamma.as_str()]);
    let older = knives_release(&lab, &home, &["cut", "--at", w0.as_str()]);
    let same = knives_release(&lab, &home, &["cut", "--at", p1.as_str()]);

    // Then: each is refused and writes nothing: the publish remote does not
    // hold `feat/gamma`, W0 is in the history of the newest recorded write,
    // and P1 is that write.
    let expected = [
        (
            &unheld,
            format!(
                "integration@origin ({}) does not hold {}",
                p1.short(),
                gamma.short()
            ),
        ),
        (
            &older,
            format!(
                "it is integration's newest recorded write ({}) or in its history",
                p1.short()
            ),
        ),
        (&same, "nothing to cut".to_owned()),
    ];
    for (output, says) in expected {
        let out = both(output);
        assert_eq!(output.status.code(), Some(3), "{out}");
        assert!(out.contains(&says), "{says}: {out}");
    }
    assert_eq!(entries(&home).len(), before);
}

/// Record a published commit whose lost line a refusal names, using whichever
/// waiver flag the refusal offers: `--allow-loss`, or else the named
/// `--allow-drop` that a `src/` with no `--allow-loss` offers. The fallback
/// lets these tests run over `main`'s `src/` as a negative control: the
/// fixtures that precede each test's subject still build there.
fn cut_allowing_loss_fixture(lab: &Lab, home: &tempfile::TempDir, reason: &str) -> CommitId {
    let refused = knives_release(lab, home, &["cut"]);
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "fixture refused: {out}");
    let recorded = if out.contains("--allow-loss") {
        knives_release(lab, home, &["cut", "--allow-loss", reason])
    } else {
        cut_dropping(lab, home, &named_drops(&out))
    };
    assert_ne!(
        recorded.status.code(),
        Some(3),
        "fixture recorded: {}",
        both(&recorded)
    );
    let event = newest_event(home);
    CommitId::new(
        event
            .evidence
            .first()
            .expect("recorded cut names its commit")
            .as_str(),
    )
}

/// A cut of `feat/alpha` (`alpha one`, `alpha two`) and `feat/delta`, a
/// branch on `feat/alpha`, W1, pushed; P1 published by hand as a merge of
/// `feat/alpha`, `feat/delta` and `feat/gamma`, its member parents with no
/// carrier, without `alpha two`, and recorded; and `drop feat/alpha`, whose
/// edit leaves `feat/alpha` out as a parent and keeps `feat/delta` and
/// `feat/gamma`, no drop since `feat/delta` holds `feat/alpha` in its
/// history, and lacks `alpha two` as P1 does, pushed. Returns the lab, home,
/// P1, the edit's commit and `feat/alpha`.
fn p1_recorded_then_alpha_dropped() -> (Lab, tempfile::TempDir, CommitId, CommitId, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let alpha = commit_at(&lab, "feat/alpha");
    let delta = commit_on(&lab, "feat/delta", "feat/alpha", "delta.txt");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w1_parents = release_parents(&lab, "integration");
    assert!(
        w1_parents.contains(&alpha) && w1_parents.contains(&delta),
        "fixture: W1 lists `feat/alpha` and `feat/delta`: {w1_parents:?}"
    );
    publish(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let gamma = commit_at(&lab, "feat/gamma");
    let members = ["feat/alpha", "feat/delta", "feat/gamma"];
    let p1 = compose(&lab, &members, |work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("write alpha.txt");
    });
    publish(&lab);
    let recorded_p1 = cut_allowing_loss_fixture(&lab, &home, "fixture: P1 dropped alpha two");
    assert_eq!(recorded_p1, p1, "fixture: P1 recorded");
    let dropped = knives_release(&lab, &home, &["drop", "feat/alpha", "--why", "withdrawn"]);
    assert_ne!(
        dropped.status.code(),
        Some(3),
        "fixture: {}",
        both(&dropped)
    );
    assert_eq!(
        release_parents(&lab, "integration"),
        [delta, gamma],
        "fixture: the drop's edit keeps `feat/delta` and `feat/gamma` alone"
    );
    assert_eq!(
        lab::file_at_revision(&lab, "integration", "alpha.txt"),
        "alpha one\n",
        "fixture: the drop's edit lacks `alpha two`, as P1 does"
    );
    let edit_commit = publish(&lab);
    (lab, home, p1, edit_commit, alpha)
}

/// [`p1_recorded_then_alpha_dropped`], then P2 published by hand as a merge of
/// that edit and `feat/eta` with `edit` run on it. Returns the lab, home,
/// P1, P2 and `feat/alpha`.
fn member_absent_in_previous_cut_then_edit(
    edit: impl FnOnce(&std::path::Path),
) -> (Lab, tempfile::TempDir, CommitId, CommitId, CommitId) {
    let (lab, home, p1, edit_commit, alpha) = p1_recorded_then_alpha_dropped();
    lab.branch("feat/eta", "eta.txt", "eta\n");
    let p2 = compose(&lab, &[edit_commit.as_str(), "feat/eta"], edit);
    publish(&lab);
    (lab, home, p1, p2, alpha)
}

/// `knives --json audit demo --no-github`, parsed, against the lab's own
/// origin with the same ledger; the registry is put back afterwards.
fn audit_report(lab: &Lab, home: &tempfile::TempDir) -> serde_json::Value {
    let registry = home.path().join("repos.toml");
    let configured = std::fs::read_to_string(&registry).expect("read registry");
    std::fs::write(
        &registry,
        configured.replace(
            "origin = \"https://forge.invalid/acme/work.git\"",
            &format!("origin = \"{}\"", lab.temp_origin().display()),
        ),
    )
    .expect("point the registry at the lab's origin");
    let output = lab::knives(lab, home, &["--json", "audit", "demo", "--no-github"]);
    std::fs::write(&registry, configured).expect("restore the registry");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("audit emits JSON ({error}): {}", both(&output)));
    assert_eq!(
        report["problems"],
        serde_json::json!(["open pull-head reconciliation was skipped (--no-github)"]),
        "the audit must have read everything but pull heads: {report}"
    );
    report
}

/// Run `knives --text release --repo demo <args>` from `dir`.
fn release_in(
    lab: &Lab,
    home: &tempfile::TempDir,
    dir: &std::path::Path,
    args: &[&str],
) -> std::process::Output {
    lab::release_command(lab, home, lab::ReleaseOutput::Text, args)
        .current_dir(dir)
        .output()
        .expect("run knives release in clone")
}

/// A fresh jj clone of the lab's origin at `name` under `lab.temp_path()`,
/// with `upstream` added and fetched.
fn fresh_clone(lab: &Lab, name: &str) -> std::path::PathBuf {
    let clone = lab::clone_publish_remote(lab, name);
    lab.jj_at(
        &clone,
        ["config", "set", "--repo", "user.name", "Knives Lab"],
    );
    lab.jj_at(
        &clone,
        [
            "config",
            "set",
            "--repo",
            "user.email",
            "knives-lab@example.test",
        ],
    );
    let upstream = lab.upstream.display().to_string();
    lab.jj_at(
        &clone,
        ["git", "remote", "add", "upstream", upstream.as_str()],
    );
    lab.jj_at(&clone, ["git", "fetch", "--all-remotes"]);
    clone
}

/// Record an adopt event of `commit` on `integration` in `home`'s ledger
/// with knives' own `Scribe` and `Draft`, in the shape `adopt` writes it:
/// `replaced` (its kind, `cut` or `edit`, and its commit) is the recorded
/// write it replaces, `members` its member parents (an empty branch names a
/// parent with no bookmark) and `carrier` its fast-forward parent. A fixture
/// writes it where knives refuses to adopt over an unrecorded published
/// carrier.
fn append_adopt_event(
    lab: &Lab,
    home: &tempfile::TempDir,
    (commit, replaced): (&CommitId, (&str, &CommitId)),
    (members, carrier): (&[(&str, CommitId)], &CommitId),
) {
    let opened = knives::jj::Repo::open(lab.work_path()).expect("open work checkout");
    let change = opened
        .change_id_of(commit.as_str())
        .expect("change id of adopted commit");
    let carrier_label = knives::release_model::carrier_label("integration");
    let mut evidence = vec![commit.as_str().to_owned()];
    let mut parents = Vec::new();
    let mut provenance = Vec::new();
    for (branch, member) in members {
        evidence.push(member.as_str().to_owned());
        let label = if branch.is_empty() {
            member.short().to_owned()
        } else {
            (*branch).to_owned()
        };
        let branches = if branch.is_empty() {
            Vec::new()
        } else {
            vec![(*branch).to_owned()]
        };
        parents.push(knives::ledger::RecordedParent {
            commit: member.as_str().to_owned(),
            branches,
        });
        provenance.push((label, member.clone()));
    }
    evidence.push(carrier.as_str().to_owned());
    parents.push(knives::ledger::RecordedParent {
        commit: carrier.as_str().to_owned(),
        branches: vec![carrier_label.clone()],
    });
    provenance.push((carrier_label, carrier.clone()));
    let parents_text = knives::release_model::members_event_text(&provenance);
    let text = format!(
        "edited integration as {} (change {}) with {} parent(s): adopted: replaces the recorded \
         {} {}; measured against an automerge of its {} member parent(s) with the release-log \
         union; why: fast-forward onto the published head {}; carriers: {}; parents: {parents_text}",
        commit.short(),
        change.short(),
        provenance.len(),
        replaced.0,
        replaced.1.short(),
        members.len(),
        carrier.short(),
        carrier.short()
    );
    knives::ledger::Scribe::new(
        knives::ledger::Ledger::at(home.path().join("ledger").join("demo")),
        knives::ids::UpstreamName::new("demo"),
        lab.work_path().to_owned(),
        "fixture".to_owned(),
    )
    .record(&knives::ledger::Draft {
        evidence,
        parents,
        ..knives::ledger::Draft::event(Some("integration"), text, None)
    })
    .expect("append adopt event");
}

/// W0 cut of `feat/alpha` and pushed; P1 (W0 + `feat/beta`) and P2 (P1 +
/// `feat/gamma`) published by hand, each tagged, and not recorded; then A3
/// descending from P2 (`P1`, `feat/gamma`, `feat/delta` with P2 as carrier)
/// recorded as an adopt event over the unrecorded carrier P2 and published.
/// Returns the lab, home, [W0, P1, P2, A3] and [beta, gamma, delta].
fn missed_releases_under_adopt() -> (Lab, tempfile::TempDir, [CommitId; 4], [CommitId; 3]) {
    missed_releases_under_adopt_tagging(true)
}

/// [`missed_releases_under_adopt`], with P1 tagged only where `tag_p1`: an
/// untagged P1 is a release-shaped merge in A3's history that no tag and no
/// `record: published` note names.
fn missed_releases_under_adopt_tagging(
    tag_p1: bool,
) -> (Lab, tempfile::TempDir, [CommitId; 4], [CommitId; 3]) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w0 = publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta one\nbeta two\n");
    let beta = commit_at(&lab, "feat/beta");
    let p1 = compose(&lab, &[w0.as_str(), "feat/beta"], |_| {});
    publish(&lab);
    if tag_p1 {
        lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", p1.as_str()]);
    }
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let gamma = commit_at(&lab, "feat/gamma");
    let p2 = compose(&lab, &[p1.as_str(), "feat/gamma"], |_| {});
    publish(&lab);
    lab.jj_work(["tag", "set", "v1.0.0-int.2", "-r", p2.as_str()]);
    lab.branch("feat/delta", "delta.txt", "delta\n");
    let delta = commit_at(&lab, "feat/delta");
    let a3 = compose(
        &lab,
        &[p1.as_str(), "feat/gamma", "feat/delta", p2.as_str()],
        |_| {},
    );
    append_adopt_event(
        &lab,
        &home,
        (&a3, ("cut", &w0)),
        (
            &[
                ("", p1.clone()),
                ("feat/gamma", gamma.clone()),
                ("feat/delta", delta.clone()),
            ],
            &p2,
        ),
    );
    publish(&lab);
    (lab, home, [w0, p1, p2, a3], [beta, gamma, delta])
}

/// Assert a refusal for lost lines of a merged member offers `--allow-loss`,
/// never `--allow-drop`, and names no `dropped` member.
fn assert_refuses_offering_allow_loss(output: &std::process::Output, context: &str) -> String {
    let out = both(output);
    assert!(
        out.contains("--allow-loss") && !out.contains("--allow-drop") && !out.contains("dropped"),
        "{context}: refusal must offer --allow-loss, never --allow-drop or `dropped`: {out}"
    );
    assert_eq!(output.status.code(), Some(3), "{context}: {out}");
    out
}

// ---------------------------------------------------------------------------
// The reference of a member
// ---------------------------------------------------------------------------

#[test]
fn a_cut_reads_a_previous_cut_member_against_the_newest_write_that_lists_it() {
    // Given: W1 cut of `feat/alpha` (`alpha one`, `alpha two`) and
    // `feat/delta`, a branch on `feat/alpha`, pushed; P1 published by hand
    // as a merge of `feat/alpha`, `feat/delta` and `feat/gamma` without
    // `alpha two`, recorded; `drop feat/alpha` (its edit keeps `feat/delta`
    // and `feat/gamma`; no drop, since `feat/delta` holds `feat/alpha`),
    // pushed, so P1 is the newest write that lists `feat/alpha`; P2
    // published by hand as that edit + `feat/eta` keeping its tree, which
    // lacks `alpha two`.
    let (lab, home, _p1, p2, alpha) = member_absent_in_previous_cut_then_edit(|_| {});

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: not refused for `alpha two` (which P1 already lacked); recorded
    // with no `--allow-drop`, no `--allow-loss`, and `feat/alpha` kept as a
    // member.
    assert!(
        !(out.contains("refusing to cut") && out.contains("alpha two")),
        "refused for `alpha two`, which P1 (the newest write listing feat/alpha) already lacked: {out}"
    );
    assert_ne!(cut.status.code(), Some(3), "{out}");
    assert!(!out.contains("--allow-drop"), "{out}");
    assert!(!out.contains("--allow-loss"), "{out}");
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&p2.as_str().to_owned()));
    assert!(records_member(&event, &alpha), "{event:?}");
}

#[test]
fn a_cut_reads_a_member_held_through_a_stacked_release_against_the_write_that_lists_it() {
    // Given: W1 cut of `feat/alpha` (`alpha one`,
    // `alpha two`) and `feat/beta`, pushed; an edit after W1 (an adopted
    // hand edit that drops `alpha two` while still listing `feat/alpha`),
    // pushed; then a stacked release `feat/stack` descending from `feat/alpha`
    // advanced into `integration` so the newest write lists `feat/stack` and
    // does not list `feat/alpha`, pushed; then P published by hand as a merge
    // of that newest write and `feat/eta`, keeping its tree.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let alpha = commit_at(&lab, "feat/alpha");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    publish(&lab);
    lab::edit_by_hand(&lab, "integration", &[("alpha.txt", "alpha one\n")]);
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "retire alpha two"],
    );
    assert!(
        matches!(adopted.status.code(), Some(0 | 1)),
        "fixture: {}",
        both(&adopted)
    );
    publish(&lab);
    commit_files(
        &lab,
        "feat/stack",
        alpha.as_str(),
        &[("stack.txt", "stacked on alpha\n")],
    );
    let advanced = knives_release(
        &lab,
        &home,
        &[
            "advance",
            "feat/stack",
            "--from",
            alpha.as_str(),
            "--allow-loss",
            "fixture: alpha two retired in adopted write",
        ],
    );
    assert_ne!(
        advanced.status.code(),
        Some(3),
        "fixture: {}",
        both(&advanced)
    );
    let newest = publish(&lab);
    assert!(
        !records_member(&newest_event(&home), &alpha),
        "fixture: newest write must not list feat/alpha directly"
    );
    lab.branch("feat/eta", "eta.txt", "eta\n");
    let p = compose(&lab, &[newest.as_str(), "feat/eta"], |_| {});
    publish(&lab);

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: `feat/alpha` is read against the adopted edit (which listed it
    // and already lacked `alpha two`), so the cut is not refused for
    // `alpha two`, and records P with no drop and no loss named.
    assert!(
        !(out.contains("refusing to cut") && out.contains("alpha two")),
        "refused for `alpha two`, which the newest write listing feat/alpha already lacked: {out}"
    );
    assert_ne!(cut.status.code(), Some(3), "{out}");
    assert!(!out.contains("--allow-drop"), "{out}");
    assert!(!out.contains("--allow-loss"), "{out}");
    assert!(!out.contains("dropped"), "{out}");
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&p.as_str().to_owned()));
}

#[test]
fn a_cut_still_refuses_a_line_the_write_that_lists_the_member_held() {
    // Given: as the first row, but P2 also loses `alpha one`, which P1 held.
    let (lab, home, _p1, _p2, _alpha) = member_absent_in_previous_cut_then_edit(|work| {
        std::fs::write(work.join("alpha.txt"), "").expect("write alpha.txt");
    });
    let before = entries(&home).len();

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: refused, names `alpha one`, and writes nothing.
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("alpha one"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_member_reached_only_through_its_carrier_is_still_read_line_by_line() {
    // Given: W1 cut of `feat/alpha` (`alpha one`, `alpha two`), pushed; P1
    // published by hand as a merge of W1 (carrier) and `feat/gamma` that
    // loses `alpha two`, while reaching `feat/alpha` through W1.
    let (lab, home, _published, _gamma) = published_over_the_first_cut(|work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("write alpha.txt");
    });
    let alpha = commit_at(&lab, "feat/alpha");
    let before = entries(&home).len();

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: ancestry through the carrier alone carries nothing: refused,
    // names `alpha two` and `feat/alpha`, and writes nothing.
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("alpha two"), "{out}");
    assert!(
        out.contains(alpha.short()) || out.contains("feat/alpha"),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_cut_whose_members_listing_write_this_clone_lacks_is_refused_naming_its_fetch() {
    // Given: as the first row, with `feat/alpha` pushed so a second clone
    // holds the newest write overall (the drop's edit) and P2, and
    // `feat/alpha`, while lacking P1's commit (P1 was never an ancestor of
    // the pushed edit or P2).
    let (lab, home, p1, _p2, _alpha) = member_absent_in_previous_cut_then_edit(|_| {});
    lab.push_branch("feat/alpha");
    // P1 was recorded before knives published its writes: origin keeps no ref of it.
    lab::unpublish(&lab, &p1);
    let clone = fresh_clone(&lab, "without-p1");
    let clone_repo = knives::jj::Repo::open(&clone).expect("open second clone");
    assert!(
        clone_repo.resolve_commit(p1.as_str()).is_err(),
        "fixture: second clone must not hold P1"
    );
    let before = entries(&home).len();

    // When: a plain cut runs in the second clone.
    let cut = release_in(&lab, &home, &clone, &["cut"]);
    let out = both(&cut);

    // Then: refused naming P1 (the missing write that lists `feat/alpha`) and
    // its fetch, not for the line `alpha two`; writes nothing.
    assert!(
        out.contains(p1.short()) && out.contains("fetch"),
        "must be refused for missing listing write P1 ({}) and its fetch, not for the line: {out}",
        p1.short()
    );
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_cut_reads_a_members_listing_write_that_knives_fetch_took_as_held() {
    // Given: as the row above, but P1, the cut that lists `feat/alpha`, is
    // published as its recording published it, `refs/knives/cuts/<P1>` on
    // origin, and so is the drop's edit after it; and a second clone made
    // now with its own object store, which lacks P1 and fetches only
    // through knives.
    let (lab, home, p1, p2, alpha) = member_absent_in_previous_cut_then_edit(|_| {});
    lab.push_branch("feat/alpha");
    let clone = lab::own_store_clone(&lab, "knives-fetched");
    assert!(
        knives::jj::Repo::open(&clone)
            .expect("open second clone")
            .resolve_commit(p1.as_str())
            .is_err(),
        "fixture: second clone must not hold P1 before knives fetches"
    );
    let seen = lab::visible_commits_and_bookmarks(&clone);
    let before = entries(&home).len();

    // When: knives' own fetch runs in the second clone, then a plain cut.
    let sync = lab::knives_sync(&lab, &home, &clone);
    let fetched = lab::visible_commits_and_bookmarks(&clone);
    let cut = release_in(&lab, &home, &clone, &["cut"]);
    let out = both(&cut);

    // Then: the cut reads `feat/alpha` against P1, held, so nothing is
    // unread and the cut is not held against a write this clone lacks; it
    // goes ahead as in the first clone, with `feat/alpha` kept as a member.
    // The fetch kept P1 under its local root and made it readable, with no
    // new visible commit and no new bookmark.
    assert!(sync.status.success(), "{}", both(&sync));
    assert!(
        !out.contains("this repository does not hold")
            && !out.contains("unread")
            && !out.contains(&format!("fetch {}", p1.short())),
        "{out}"
    );
    assert_ne!(cut.status.code(), Some(3), "{out}");
    assert_eq!(entries(&home).len(), before + 1, "{out}");
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&p2.as_str().to_owned()));
    assert!(records_member(&event, &alpha), "{event:?}");
    let root = format!("refs/knives/cuts/{}", p1.as_str());
    assert_eq!(
        lab::git_output(&clone, ["rev-parse", root.as_str()]),
        p1.as_str()
    );
    let opened = knives::jj::Repo::open(&clone).expect("open second clone");
    assert!(opened.resolve_commit(p1.as_str()).is_ok(), "P1 is unread");
    assert!(!opened.is_visible(&p1).expect("read P1's visibility"));
    assert_eq!(
        fetched, seen,
        "knives' fetch made a commit visible or a bookmark"
    );
}

#[test]
fn a_published_parent_read_against_a_listing_write_this_clone_lacks_is_refused_naming_it() {
    // Given: W1 cut of `feat/alpha` (`alpha one`, `alpha two`) and
    // `feat/delta`, a branch on `feat/alpha`, pushed; P1 published by hand
    // as a merge of `feat/alpha`, `feat/delta` and `feat/gamma` without
    // `alpha two`, recorded: the newest write that lists `feat/alpha`;
    // `drop feat/alpha` (its edit keeps `feat/delta` and `feat/gamma`; no
    // drop, since `feat/delta` holds `feat/alpha`), pushed: the newest
    // write; P2 published by hand as a merge of that edit and `feat/alpha`
    // itself without `alpha two`, so a member parent of P2 lacks a line;
    // and a second clone that holds P2, the edit and `feat/alpha`, but not
    // P1.
    let (lab, home, p1, edit_commit, alpha) = p1_recorded_then_alpha_dropped();
    compose(&lab, &[edit_commit.as_str(), "feat/alpha"], |work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("write alpha.txt");
    });
    publish(&lab);
    lab.push_branch("feat/alpha");
    // P1 was recorded before knives published its writes: origin keeps no ref of it.
    lab::unpublish(&lab, &p1);
    let clone = fresh_clone(&lab, "parent-without-p1");
    let clone_repo = knives::jj::Repo::open(&clone).expect("open second clone");
    assert!(
        clone_repo.resolve_commit(p1.as_str()).is_err(),
        "fixture: second clone must not hold P1"
    );
    let before = entries(&home).len();
    let row = |line: &str| {
        line.starts_with("  !! ")
            && line.contains(&format!(
                "the newest recorded write that lists it, {}, is a commit this repository does \
                 not hold",
                p1.short()
            ))
            && line.contains(&format!(
                "fetch {} with `knives sync`, then cut again",
                p1.short()
            ))
    };

    // When: a plain cut runs in the second clone, then the same cut with
    // `--allow-loss`, then with `--allow-drop` naming `feat/alpha`.
    for args in [
        vec!["cut"],
        vec!["cut", "--allow-loss", "review: alpha two left out"],
        vec!["cut", "--allow-drop", alpha.short()],
    ] {
        let cut = release_in(&lab, &home, &clone, &args);
        let out = both(&cut);

        // Then: the audit refuses each, naming P1, the write it reads
        // `feat/alpha` against, and its fetch; nothing is written.
        assert!(out.lines().any(row), "{args:?}: {out}");
        assert_eq!(cut.status.code(), Some(3), "{args:?}: {out}");
        assert_eq!(entries(&home).len(), before, "{args:?}: {out}");
    }
}

/// Dated releases used by the absent-cut evidence fixtures.
const EVIDENCE_RELEASE: &str = "release/2026-08-04";
/// The cut whose commit the second clone must never hold.
const ABSENT_RELEASE: &str = "release/2026-08-05";
/// The name the second clone tries to cut.
const EVIDENCE_NEXT: &str = "release/2026-08-06";

/// Push a dated release and record its publication, so a new dated name
/// may duplicate it rather than editing an already published composition.
fn publish_dated(lab: &Lab, home: &tempfile::TempDir, release: &str) -> CommitId {
    lab.push_branch(release);
    let commit = commit_at(lab, release);
    record_publication(lab, home, (release, &commit));
    commit
}

/// Record the published commit, which can precede an unpublished edit of
/// the same name, as the second clone's ledger knows it.
fn record_publication(lab: &Lab, home: &tempfile::TempDir, (release, commit): (&str, &CommitId)) {
    let noted = lab::knives(
        lab,
        home,
        &[
            "notch",
            release,
            "-m",
            "record: published as a fixture release",
            "--evidence",
            commit.as_str(),
            "--repo",
            "demo",
        ],
    );
    assert!(noted.status.success(), "fixture: {}", both(&noted));
}

/// Replace one event in this fixture's private ledger. Knives commands
/// cannot write legacy or deliberately ambiguous evidence, so tests that
/// need it change the event file by hand through the ledger's own encoder.
fn change_evidence_event(
    home: &tempfile::TempDir,
    commit: &CommitId,
    change: impl FnOnce(&mut knives::ledger::Entry),
) {
    let ledger = knives::ledger::Ledger::at(home.path().join("ledger").join("demo"));
    let (path, mut event) = ledger
        .entry_reads()
        .expect("read fixture event files")
        .into_iter()
        .map(|(path, event)| (path, event.expect("parse fixture event")))
        .find(|(_, event)| {
            event
                .evidence
                .first()
                .is_some_and(|id| id == commit.as_str())
        })
        .expect("find fixture write");
    change(&mut event);
    std::fs::remove_file(path).expect("remove original fixture event");
    ledger
        .append(&event)
        .expect("write replacement fixture event");
}

/// Restore only the replaced-tip loss fields of this fixture's advance to
/// the shape an older knives wrote, preserving its other fields and text.
fn legacy_advance_event(home: &tempfile::TempDir, advance: &CommitId) {
    change_evidence_event(home, advance, |event| {
        event.loss_references.clear();
        let (delta, parents) = event.text.split_once("; parents: ").expect("edit parents");
        let delta = delta
            .split_once("; lost: ")
            .map_or(delta, |(delta, _)| delta);
        event.text = format!("{delta}; parents: {parents}");
    });
}

/// A published adopt H, its unpublished duplicate cut W, then a published
/// advance that rewrites a member's old lines. The advance's event is
/// written in the legacy shape, before `loss_references` existed: this is
/// precisely the historical record for which a stand-in is needed.
struct AbsentCutLab {
    lab: Lab,
    home: tempfile::TempDir,
    clone: std::path::PathBuf,
    listing: CommitId,
    held: CommitId,
    old: CommitId,
}

/// Build [`AbsentCutLab`] using real cuts, an adopt and an advance. Only
/// the advance's legacy event needs a hand-written fixture. `without_fix`
/// cuts W from the edit behind H and states the missing fix with --allow-drop.
fn absent_cut_lab(without_fix: bool) -> AbsentCutLab {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", EVIDENCE_RELEASE]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let old = commit_at(&lab, "feat/alpha");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let edit = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(edit.status.success(), "fixture: {}", both(&edit));
    let replaced = commit_at(&lab, EVIDENCE_RELEASE);
    lab.push_branch("feat/beta");
    lab.push_branch("feat/gamma");
    lab::edit_by_hand(&lab, EVIDENCE_RELEASE, &[("fix.txt", "fixed by hand\n")]);
    let adopt = knives_release(
        &lab,
        &home,
        &["adopt", EVIDENCE_RELEASE, "--why", "preserve the hand fix"],
    );
    assert!(adopt.status.success(), "fixture: {}", both(&adopt));
    let held = publish_dated(&lab, &home, EVIDENCE_RELEASE);
    if without_fix {
        lab.jj_work([
            "bookmark",
            "set",
            EVIDENCE_RELEASE,
            "-r",
            replaced.as_str(),
            "--allow-backwards",
        ]);
    }
    // Moving the branch before W leaves its old parent unbookmarked:
    // condition 7 can distinguish W from a first cut's fresh merge.
    lab::extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha one\nalpha TWO\n");
    let mut cut_args = vec!["cut", ABSENT_RELEASE];
    if without_fix {
        cut_args.extend(["--allow-drop", "fix.txt"]);
    }
    let cut = knives_release(&lab, &home, &cut_args);
    // An advanced branch is a finding after this cut, not a refusal.
    // Check the event as well as the command's exit.
    assert!(
        matches!(cut.status.code(), Some(0 | 1)),
        "fixture: {}",
        both(&cut)
    );
    let event = entries(&home).pop().expect("fixture cut event");
    assert!(
        event.text.starts_with(&format!("cut {ABSENT_RELEASE} as ")),
        "{event:?}"
    );
    if without_fix {
        assert!(
            event.text.contains(&format!(
                "; without the fix by hand of {EVIDENCE_RELEASE}'s adopt {}",
                held.short()
            )),
            "{event:?}"
        );
    }
    let listing = commit_at(&lab, ABSENT_RELEASE);
    let advanced = knives_release(
        &lab,
        &home,
        &[
            "advance",
            "feat/alpha",
            "--allow-loss",
            "alpha two rewritten",
        ],
    );
    assert!(advanced.status.success(), "fixture: {}", both(&advanced));
    let advance = commit_at(&lab, ABSENT_RELEASE);
    // Remove only the loss-reference field and the replaced-tip loss text
    // of the advance's event.
    legacy_advance_event(&home, &advance);
    publish_dated(&lab, &home, ABSENT_RELEASE);
    lab.push_branch("feat/alpha");
    // W was recorded before knives published its writes: origin keeps no ref of it.
    lab::unpublish(&lab, &listing);
    let clone = fresh_clone(&lab, "absent-cut-evidence");
    let repo = knives::jj::Repo::open(&clone).expect("open evidence clone");
    assert!(
        repo.resolve_commit(listing.as_str()).is_err(),
        "fixture: W is absent"
    );
    assert!(
        repo.resolve_commit(held.as_str()).is_ok(),
        "fixture: H is held"
    );
    AbsentCutLab {
        lab,
        home,
        clone,
        listing,
        held,
        old,
    }
}

/// The stand-in line names the member, W, H, ordered parents and the fix
/// check together, rather than accepting a newer descendant-only listing.
fn asserts_stand_in(out: &str, fixture: &AbsentCutLab) {
    assert!(
        out.lines().any(|line| {
            line.contains(fixture.old.short())
                && line.contains(fixture.listing.short())
                && line.contains(fixture.held.short())
                && line.contains("parents in order")
                && line.contains("fix checked")
        }),
        "{out}"
    );
}

#[test]
fn a_dated_cut_reads_an_absent_cut_against_its_proven_adopt_and_records_losses() {
    // Given: a cut whose listing cut is absent but whose stand-in is held,
    // in a second clone that never held W. Without the stand-in, the
    // allowed cut is refused, naming the absent cut's fetch.
    let fixture = absent_cut_lab(false);
    let AbsentCutLab {
        lab,
        home,
        clone,
        old,
        ..
    } = &fixture;
    let before = entries(home).len();
    let mut parents = release_parents(lab, ABSENT_RELEASE);

    // When: a cut with no loss reason is tried first.
    let refused = release_in(lab, home, clone, &["cut", EVIDENCE_NEXT]);
    let refusal = both(&refused);

    assert_eq!(entries(home).len(), before, "{refusal}");

    // When: the cut is given a reason, then the member advances again with
    // another reason. No --allow-drop states either loss.
    let cut = release_in(
        lab,
        home,
        clone,
        &[
            "cut",
            EVIDENCE_NEXT,
            "--allow-loss",
            "the old advance rewrote alpha two",
        ],
    );
    let out = both(&cut);
    assert!(cut.status.success(), "{out}");
    // The allowed cut is asserted first: without a stand-in it is this cut that fails.
    assert_eq!(refused.status.code(), Some(3), "{refusal}");
    asserts_stand_in(&refusal, &fixture);
    assert!(
        refusal.contains("alpha two") && refusal.contains("--allow-loss"),
        "{refusal}"
    );
    assert!(
        !refusal.contains("fetch ") && !refusal.contains("unread"),
        "{refusal}"
    );
    asserts_stand_in(&out, &fixture);
    assert_eq!(
        knives::jj::Repo::open(clone)
            .expect("open after cut")
            .parent_commits(EVIDENCE_NEXT)
            .expect("cut parents"),
        parents,
        "{out}"
    );
    let cut_event = entries(home).pop().expect("second clone cut event");
    assert!(
        cut_event.text.contains("; lost: ") && cut_event.text.contains("; why lost: "),
        "{cut_event:?}"
    );
    assert!(!cut_event.text.contains("dropped"), "{cut_event:?}");
    assert_eq!(cut_event.loss_references, [old.as_str()], "{cut_event:?}");
    let middle = commit_at(lab, "feat/alpha");
    lab::extend_branch(lab, "feat/alpha", "alpha.txt", "alpha ONE\nalpha TWO\n");
    let newest = commit_at(lab, "feat/alpha");
    for parent in &mut parents {
        if *parent == middle {
            parent.clone_from(&newest);
        }
    }
    lab.push_branch("feat/alpha");
    lab.jj_at(clone, ["bookmark", "track", "feat/alpha@origin"]);
    lab.jj_at(clone, ["git", "fetch", "--all-remotes"]);
    let advance = release_in(
        lab,
        home,
        clone,
        &[
            "advance",
            "feat/alpha",
            "--allow-loss",
            "the next advance rewrote alpha one",
        ],
    );
    let out = both(&advance);
    assert!(advance.status.success(), "{out}");
    assert!(!out.contains("unread"), "{out}");
    assert_eq!(
        knives::jj::Repo::open(clone)
            .expect("open after advance")
            .parent_commits(EVIDENCE_NEXT)
            .expect("advance parents"),
        parents,
        "{out}"
    );
    let event = entries(home).pop().expect("second clone advance event");
    assert!(
        event.text.contains("; lost: ") && event.text.contains("; why lost: "),
        "{event:?}"
    );
    assert!(!event.text.contains("dropped"), "{event:?}");
    assert_eq!(event.loss_references, [middle.as_str()], "{event:?}");
    let next = release_in(lab, home, clone, &["cut", "release/2026-08-07"]);
    assert!(next.status.success(), "{}", both(&next));
    assert!(!both(&next).contains("--allow-loss"), "{}", both(&next));
    let event = entries(home).pop().expect("cut after advance");
    assert!(!event.text.contains("; lost:"), "{event:?}");
}

/// Every deliberately uncovered event stays unread, even with a reason for
/// every lost line, and the newer held write lists only a descendant.
fn assert_uncovered_cut(fixture: &AbsentCutLab) {
    let before = entries(&fixture.home).len();
    let cut = release_in(
        &fixture.lab,
        &fixture.home,
        &fixture.clone,
        &[
            "cut",
            EVIDENCE_NEXT,
            "--allow-loss",
            "a reason is not evidence",
        ],
    );
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(
        out.contains(fixture.listing.short()) && out.contains("fetch"),
        "{out}"
    );
    assert_eq!(entries(&fixture.home).len(), before, "{out}");
}

#[test]
fn a_dated_cut_refuses_a_lost_line_against_an_evidence_covered_reference() {
    // Given: W is absent but its held stand-in H proves its tree.
    let fixture = absent_cut_lab(false);
    let before = entries(&fixture.home).len();
    // When: no --allow-loss reason states the line lost after H.
    let cut = release_in(
        &fixture.lab,
        &fixture.home,
        &fixture.clone,
        &["cut", EVIDENCE_NEXT],
    );
    let out = both(&cut);
    // Then: the member is read, and its lost line still refuses the cut.
    assert_eq!(cut.status.code(), Some(3), "{out}");
    asserts_stand_in(&out, &fixture);
    assert!(
        out.contains("alpha two") && out.contains("--allow-loss"),
        "{out}"
    );
    assert!(!out.contains("fetch ") && !out.contains("unread"), "{out}");
    assert_eq!(entries(&fixture.home).len(), before);
}

#[test]
fn a_dated_cut_still_refuses_a_lost_line_against_a_held_listing_write() {
    // Given: the same legacy record but W is available through
    // an explicitly pushed fixture bookmark in a new independent clone.
    let fixture = absent_cut_lab(false);
    fixture.lab.jj_work([
        "bookmark",
        "create",
        "keep/listing",
        "-r",
        fixture.listing.as_str(),
    ]);
    fixture.lab.push_branch("keep/listing");
    let clone = fresh_clone(&fixture.lab, "held-listing");
    assert!(
        knives::jj::Repo::open(&clone)
            .expect("open clone")
            .resolve_commit(fixture.listing.as_str())
            .is_ok()
    );
    let before = entries(&fixture.home).len();
    // When: no reason records the line lost after W.
    let cut = release_in(&fixture.lab, &fixture.home, &clone, &["cut", EVIDENCE_NEXT]);
    let out = both(&cut);
    // Then: held evidence is no waiver either.
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(
        out.contains("alpha two") && out.contains("--allow-loss"),
        "{out}"
    );
    assert!(!out.contains("fetch "), "{out}");
    assert_eq!(entries(&fixture.home).len(), before);
}

#[test]
fn a_dated_cut_against_an_absent_newest_write_is_refused() {
    // Given: a published cut, then an unpublished include:
    // the second clone holds the subject but not the newest ledger write.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", EVIDENCE_RELEASE]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    lab.push_branch(EVIDENCE_RELEASE);
    let published = commit_at(&lab, EVIDENCE_RELEASE);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let include = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(include.status.success(), "fixture: {}", both(&include));
    let newest = commit_at(&lab, EVIDENCE_RELEASE);
    // The publication note arrives after the edit, naming the older commit
    // that the remote holds, not the unpublished newest write.
    record_publication(&lab, &home, (EVIDENCE_RELEASE, &published));
    // The newest write predates knives publishing writes: origin keeps no ref of it.
    lab::unpublish(&lab, &newest);
    let clone = fresh_clone(&lab, "absent-newest");
    assert!(
        knives::jj::Repo::open(&clone)
            .expect("open clone")
            .resolve_commit(newest.as_str())
            .is_err(),
        "fixture: newest is absent"
    );
    let before = entries(&home).len();
    // When: a cut tries to follow the held older subject.
    let cut = release_in(&lab, &home, &clone, &["cut", ABSENT_RELEASE]);
    let out = both(&cut);
    // Then: absent_write refuses it and nothing is recorded.
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(
        out.contains(newest.short()) && out.contains("run `knives sync`"),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before);
}

#[test]
fn an_absent_cut_of_a_fixed_release_branch_stays_unread() {
    // Given: an unpublished cut W of a fixed branch, then a published
    // advance in the legacy shape. The second clone holds only the advance,
    // which lists a descendant, not the old tip W listed.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let listing = commit_at(&lab, "integration");
    lab::extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha one\nalpha TWO\n");
    let advance = knives_release(
        &lab,
        &home,
        &[
            "advance",
            "feat/alpha",
            "--allow-loss",
            "alpha two rewritten",
        ],
    );
    assert!(advance.status.success(), "fixture: {}", both(&advance));
    legacy_advance_event(&home, &commit_at(&lab, "integration"));
    publish(&lab);
    lab.push_branch("feat/alpha");
    // W was recorded before knives published its writes: origin keeps no ref of it.
    lab::unpublish(&lab, &listing);
    let clone = fresh_clone(&lab, "fixed-absent-listing");
    assert!(
        knives::jj::Repo::open(&clone)
            .expect("open fixed clone")
            .resolve_commit(listing.as_str())
            .is_err(),
        "fixture: W is absent"
    );
    let before = entries(&home).len();

    // When: the published advance is recorded with a loss reason.
    let cut = release_in(
        &lab,
        &home,
        &clone,
        &["cut", "--allow-loss", "a reason is not evidence"],
    );
    let out = both(&cut);

    // Then: condition 1 refuses the absent listing, with no stand-in.
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(
        out.contains(listing.short()) && out.contains("fetch"),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before);
}

/// A fixed branch with no Historical record, in the shape of the v6.1.24
/// control: its first cut merged `feat/alpha`, which adds `alpha.txt`, and
/// `feat/beta`; the advance of `feat/alpha`, L, keeps the old tip as a loss
/// reference; an include after it, N, does not; and the subject is a
/// published plain commit on N. The old tip reads inconclusive against the
/// subject, which holds another version of `alpha.txt`, the file it adds.
/// With `same_lines` the advance itself grows `alpha.txt` and the subject
/// adds an unrelated file, so L holds the subject's lines of `alpha.txt`;
/// otherwise the advance adds its own file and the subject grows `alpha.txt`.
struct InconclusiveTipLab {
    lab: Lab,
    home: tempfile::TempDir,
    old: CommitId,
    listing: CommitId,
    subject: CommitId,
}

/// Build [`InconclusiveTipLab`] with real cuts, an advance and an include.
fn inconclusive_tip_lab(same_lines: bool) -> InconclusiveTipLab {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let old = commit_at(&lab, "feat/alpha");
    let (file, content) = if same_lines {
        ("alpha.txt", "alpha one\nalpha two\nalpha three\n")
    } else {
        ("next.txt", "alpha next\n")
    };
    lab::extend_branch(&lab, "feat/alpha", file, content);
    let advance = knives_release(&lab, &home, &["advance", "feat/alpha"]);
    assert!(advance.status.success(), "fixture: {}", both(&advance));
    let listing = commit_at(&lab, "integration");
    let keeps_old = |write: &CommitId| {
        entries(&home).iter().any(|event| {
            event.evidence.first().map(String::as_str) == Some(write.as_str())
                && event.loss_references.iter().any(|tip| tip == old.as_str())
        })
    };
    assert!(keeps_old(&listing), "fixture: L keeps the old tip");
    lab.branch("feat/after", "after.txt", "after\n");
    let include = knives_release(&lab, &home, &["include", "feat/after"]);
    assert!(include.status.success(), "fixture: {}", both(&include));
    let newest = commit_at(&lab, "integration");
    assert!(!keeps_old(&newest), "fixture: N keeps no old tip");
    let subject = compose(&lab, &[newest.as_str()], |work| {
        let (path, change) = if same_lines {
            ("reviewed.txt", "reviewed addition\n")
        } else {
            ("alpha.txt", "alpha one\nalpha two\nreviewed addition\n")
        };
        std::fs::write(work.join(path), change).expect("write the subject's change");
    });
    publish(&lab);
    record_publication(&lab, &home, ("integration", &subject));
    InconclusiveTipLab {
        lab,
        home,
        old,
        listing,
        subject,
    }
}

/// Record `fixture`'s subject with `cut --at` in `clone`: the cut exits 1,
/// names the old tip as inconclusive and adds one event to the ledger, which
/// keeps the old tip in its evidence, so the next gate reads it again. The
/// cut's output.
fn assert_recorded_inconclusive(
    fixture: &InconclusiveTipLab,
    clone: &std::path::Path,
) -> std::process::Output {
    let before = entries(&fixture.home);
    let cut = release_in(
        &fixture.lab,
        &fixture.home,
        clone,
        &["cut", "--at", fixture.subject.as_str()],
    );
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(1), "{out}");
    assert!(lab::reports_inconclusive(&cut, &fixture.old), "{out}");
    assert!(
        !out.contains("refusing") && !out.contains("fetch "),
        "a recorded inconclusive member refuses nothing: {out}"
    );
    let recorded: Vec<knives::ledger::Entry> = entries(&fixture.home)
        .into_iter()
        .filter(|event| !before.contains(event))
        .collect();
    let [event] = recorded.as_slice() else {
        panic!("the cut must add one event: {recorded:?}\n{out}");
    };
    assert!(
        event.text.starts_with("cut ")
            && event.evidence.first().map(String::as_str) == Some(fixture.subject.as_str()),
        "{event:?}"
    );
    assert!(event.text.contains("unverified: "), "{event:?}");
    assert!(
        records_member(event, &fixture.old),
        "the inconclusive old tip fell out of the baseline: {event:?}"
    );
    cut
}

#[test]
fn an_absent_listing_write_leaves_an_inconclusive_old_tip_recorded() {
    // Given: the old tip's listing write L is absent from a second clone
    // that knives' own fetch filled; the subject, N and the old tip are held.
    let fixture = inconclusive_tip_lab(false);
    let InconclusiveTipLab {
        lab,
        home,
        old,
        listing,
        ..
    } = &fixture;
    lab::unpublish(lab, listing);
    let clone = lab::own_store_clone(lab, "inconclusive-absent-listing");
    let sync = lab::knives_sync(lab, home, &clone);
    assert!(sync.status.success(), "fixture: {}", both(&sync));
    let repo = knives::jj::Repo::open(&clone).expect("open second clone");
    assert!(
        repo.resolve_commit(listing.as_str()).is_err(),
        "fixture: L is absent"
    );
    assert!(
        repo.resolve_commit(old.as_str()).is_ok(),
        "fixture: the old tip is held"
    );

    // When: the published subject is recorded there.
    // Then: as v6.1.24 records it, an inconclusive reading asks nothing of
    // L: the old tip is recorded as inconclusive with exit 1, not refused as
    // unread.
    let cut = assert_recorded_inconclusive(&fixture, &clone);
    let out = both(&cut);
    assert!(
        !out.contains(knives::commands::release::UNREAD_REFERENCE),
        "{out}"
    );
}

#[test]
fn a_held_listing_write_with_the_subjects_lines_leaves_an_old_tip_inconclusive() {
    // Given: L grew `alpha.txt` itself and holds the subject's non-blank
    // lines of it; knives' own fetch brings L to a second clone.
    let fixture = inconclusive_tip_lab(true);
    let InconclusiveTipLab {
        lab,
        home,
        listing,
        subject,
        ..
    } = &fixture;
    assert_eq!(
        lab::file_at_revision(lab, listing.as_str(), "alpha.txt"),
        lab::file_at_revision(lab, subject.as_str(), "alpha.txt"),
        "fixture: L holds the subject's lines of `alpha.txt`"
    );
    let clone = lab::own_store_clone(lab, "inconclusive-held-listing");
    let sync = lab::knives_sync(lab, home, &clone);
    assert!(sync.status.success(), "fixture: {}", both(&sync));
    assert!(
        knives::jj::Repo::open(&clone)
            .expect("open second clone")
            .resolve_commit(listing.as_str())
            .is_ok(),
        "fixture: L is held"
    );

    // When: the published subject is recorded there.
    // Then: as v6.1.24 records it, the old tip is not carried forward from
    // L: the file it adds, which the subject holds another version of, stays
    // a person's to read, with exit 1, and the old tip stays in evidence.
    assert_recorded_inconclusive(&fixture, &clone);
}

#[test]
fn a_dated_cut_with_uncovered_absent_listing_is_refused_despite_a_descendant_only_write() {
    // Given: an uncovered absent listing cut, with an explicit unchecked mark.
    let fixture = absent_cut_lab(false);
    change_evidence_event(&fixture.home, &fixture.listing, |event| {
        event.text.push_str("; unchecked: no match");
    });
    // When/Then: the newer descendant does not stand in; W stays unread.
    assert_uncovered_cut(&fixture);
}

#[test]
fn an_absent_cut_that_went_without_the_adopts_fix_stays_unread() {
    // Given: W is cut from the bookmark set behind H, with --allow-drop
    // naming the missing fix. Knives itself records the waived fix.
    let fixture = absent_cut_lab(true);
    // When/Then: condition 5 fails, even with --allow-loss.
    assert_uncovered_cut(&fixture);
}

#[test]
fn an_absent_cut_with_an_adopt_measured_against_an_automerge_stays_unread() {
    // Given: a historical automerge baseline, written by hand since the
    // fixture's actual held write measures against its recorded cut.
    let fixture = absent_cut_lab(false);
    change_evidence_event(&fixture.home, &fixture.held, |event| {
        let (before, measured) = event
            .text
            .split_once("; measured against ")
            .expect("adopt baseline");
        let (_, after) = measured.split_once("; ").expect("adopt fix");
        event.text = format!("{before}; measured against an automerge of the parents; {after}");
    });
    // When/Then: condition 4 fails.
    assert_uncovered_cut(&fixture);
}

/// Copy W's event to an older release without changing its recorded parents.
/// The absent-cut tests add ambiguity that real commands cannot record.
fn older_listing_event(fixture: &AbsentCutLab) -> knives::ledger::Entry {
    let mut other = entries(&fixture.home)
        .into_iter()
        .find(|entry| {
            entry
                .evidence
                .first()
                .is_some_and(|id| id == fixture.listing.as_str())
        })
        .expect("W's event");
    other.subject = Some("release/2026-08-03".to_owned());
    other.text = "cut release/2026-08-03 as ffffffffffff".to_owned();
    other.evidence[0] = "f".repeat(40);
    other
}

#[test]
fn an_absent_cut_with_an_unreplaced_exact_parent_write_stays_unread() {
    // Given: another older write with W's exact parents, which H does not
    // replace. An intentionally ambiguous history is written by hand.
    let fixture = absent_cut_lab(false);
    let other = older_listing_event(&fixture);
    knives::ledger::Ledger::at(fixture.home.path().join("ledger").join("demo"))
        .append(&other)
        .expect("write older exact-parent event");
    // When/Then: condition 4 of releases.md, "An absent listing cut", fails.
    assert_uncovered_cut(&fixture);
}

#[test]
fn an_absent_cut_with_an_older_reordered_rebased_parent_write_stays_unread() {
    // Given: an older release's write with the same member change ids in
    // reverse order. The ledger-only ambiguity is written by hand.
    let fixture = absent_cut_lab(false);
    let mut other = older_listing_event(&fixture);
    other.parents.reverse();
    knives::ledger::Ledger::at(fixture.home.path().join("ledger").join("demo"))
        .append(&other)
        .expect("write older reordered event");
    // When/Then: condition 6 of releases.md, "An absent listing cut", fails.
    assert_uncovered_cut(&fixture);
}

/// [`absent_cut_lab`] with H the series' first cut, with no edit or adopt
/// before W: no other write of the series has H's members, so condition 6
/// has no write to rule out, and only condition 3 compares W's recorded
/// parents with H's.
fn absent_duplicate_of_a_first_cut_lab() -> AbsentCutLab {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", EVIDENCE_RELEASE]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let old = commit_at(&lab, "feat/alpha");
    lab.push_branch("feat/beta");
    let held = publish_dated(&lab, &home, EVIDENCE_RELEASE);
    lab::extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha one\nalpha TWO\n");
    let cut = knives_release(&lab, &home, &["cut", ABSENT_RELEASE]);
    assert!(
        matches!(cut.status.code(), Some(0 | 1)),
        "fixture: {}",
        both(&cut)
    );
    let listing = commit_at(&lab, ABSENT_RELEASE);
    let advanced = knives_release(
        &lab,
        &home,
        &[
            "advance",
            "feat/alpha",
            "--allow-loss",
            "alpha two rewritten",
        ],
    );
    assert!(advanced.status.success(), "fixture: {}", both(&advanced));
    legacy_advance_event(&home, &commit_at(&lab, ABSENT_RELEASE));
    publish_dated(&lab, &home, ABSENT_RELEASE);
    lab.push_branch("feat/alpha");
    lab::unpublish(&lab, &listing);
    let clone = fresh_clone(&lab, "absent-duplicate-of-a-first-cut");
    let repo = knives::jj::Repo::open(&clone).expect("open evidence clone");
    assert!(
        repo.resolve_commit(listing.as_str()).is_err(),
        "fixture: W is absent"
    );
    assert!(
        repo.resolve_commit(held.as_str()).is_ok(),
        "fixture: H is held"
    );
    AbsentCutLab {
        lab,
        home,
        clone,
        listing,
        held,
        old,
    }
}

#[test]
fn an_absent_cut_whose_recorded_parents_are_not_the_held_writes_in_order_stays_unread() {
    // Given: W, a cut that duplicated the first cut H, absent from the
    // second clone, whose member the gate reads against W.
    let fixture = absent_duplicate_of_a_first_cut_lab();
    let stand_in = format!(
        "{} read against {} for absent listing cut {}",
        fixture.old.short(),
        fixture.held.short(),
        fixture.listing.short()
    );
    // When: the cut runs against W's record as knives wrote it.
    let as_recorded = release_in(
        &fixture.lab,
        &fixture.home,
        &fixture.clone,
        &["cut", EVIDENCE_NEXT],
    );
    // Then: H stands in for W, and the lost line still needs a reason.
    let out = both(&as_recorded);
    assert_eq!(as_recorded.status.code(), Some(3), "{out}");
    assert!(out.contains(&stand_in), "{out}");
    // When: W's record names the same parents in another order, a tree
    // that H's parents do not prove, written by hand.
    change_evidence_event(&fixture.home, &fixture.listing, |event| {
        event.parents.reverse();
    });
    // Then: condition 3 fails; W stays unread even with a loss reason.
    assert_uncovered_cut(&fixture);
}

#[test]
fn an_absent_first_cut_with_a_bookmark_on_every_parent_stays_unread() {
    // Given: W's event in the shape of a first cut, whose parents all
    // come from bookmarks. Written by hand so all other evidence stays
    // identical to the positive case.
    let fixture = absent_cut_lab(false);
    change_evidence_event(&fixture.home, &fixture.listing, |event| {
        for (index, parent) in event.parents.iter_mut().enumerate() {
            parent.branches = vec![format!("feat/first-cut-parent-{index}")];
        }
    });
    // When/Then: condition 7 excludes a fresh merge.
    assert_uncovered_cut(&fixture);
}

#[test]
fn a_first_dated_cut_records_the_carried_branch_of_each_parent() {
    // Given: two carried branches, both at their own tips.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    // When: the first cut records its parents through recorded_parents.
    let cut = knives_release(&lab, &home, &["cut", EVIDENCE_RELEASE]);
    assert!(cut.status.success(), "{}", both(&cut));
    // Then: each parent records its carried bookmark, never empty branches.
    let event = entries(&home).pop().expect("first cut event");
    assert_eq!(event.parents.len(), 2, "{event:?}");
    for branch in ["feat/alpha", "feat/beta"] {
        let tip = commit_at(&lab, branch);
        assert!(
            event.parents.iter().any(|parent| {
                parent.commit == tip.as_str() && parent.branches.iter().any(|name| name == branch)
            }),
            "{event:?}"
        );
    }
}

#[test]
fn an_advance_recording_old_tip_lines_spares_the_next_cut_and_the_gate_refuses_a_later_loss() {
    // Given: W0, a cut of `feat/alpha` (`alpha one`, `alpha two`) and
    // `feat/beta`, pushed; then a commit on `feat/alpha` that rewrites
    // `alpha two`.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let old = commit_at(&lab, "feat/alpha");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    publish(&lab);
    let rewrite = [("alpha.txt", "alpha one\nalpha TWO\n")];
    commit_files(&lab, "feat/alpha", old.as_str(), &rewrite);
    let before = entries(&home).len();

    // When: `feat/alpha` is advanced with no `--allow-loss`.
    let refused = knives_release(&lab, &home, &["advance", "feat/alpha"]);

    // Then: refused, naming `alpha two` and `--allow-loss`; nothing is
    // written.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("alpha two"), "{out}");
    assert!(out.contains("--allow-loss"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");

    // When: advanced with `--allow-loss <reason>` and pushed, then cut.
    let reason = "review: feat/alpha rewrote alpha two";
    let advanced = knives_release(
        &lab,
        &home,
        &["advance", "feat/alpha", "--allow-loss", reason],
    );
    assert_eq!(advanced.status.code(), Some(0), "{}", both(&advanced));
    let edit = newest_event(&home);
    let written = publish(&lab);
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: the advance's event records `alpha.txt` lost for the old tip and
    // keeps it as a loss reference, never as a member; the cut records the
    // published advance with no flag, and charges no line of the old tip
    // again.
    let lost = format!("; lost: alpha.txt (feat/alpha@{}: 1 line(s))", old.short());
    assert!(edit.text.contains(&lost), "{edit:?}");
    assert_eq!(edit.loss_references, [old.as_str()], "{edit:?}");
    assert!(!records_member(&edit, &old), "{edit:?}");
    assert!(went_ahead(&cut), "{out}");
    assert!(!out.contains("alpha two"), "{out}");
    let recorded = newest_event(&home);
    assert_eq!(
        recorded.evidence.first(),
        Some(&written.as_str().to_owned()),
        "{out}"
    );
    assert!(!recorded.text.contains("; lost: "), "{recorded:?}");

    // When: `integration` published by hand as a merge of that write and
    // `feat/gamma` that loses `alpha one`, a line of the old tip that its new
    // tip still holds; then a plain cut.
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    compose(&lab, &[written.as_str(), "feat/gamma"], |work| {
        std::fs::write(work.join("alpha.txt"), "alpha TWO\n").expect("write alpha.txt");
    });
    publish(&lab);
    let before = entries(&home).len();
    let later = knives_release(&lab, &home, &["cut"]);

    // Then: the gate refuses it, naming `alpha one`, never `alpha two`, which
    // the advance recorded; nothing is written.
    let out = both(&later);
    assert_eq!(later.status.code(), Some(3), "{out}");
    assert!(out.contains("alpha one"), "{out}");
    assert!(!out.contains("alpha two"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

// ---------------------------------------------------------------------------
// Lost lines
// ---------------------------------------------------------------------------

#[test]
fn a_member_the_commit_merges_records_its_lost_lines_with_their_release_and_reason() {
    // Given: W0 cut of M (`m one`, `m two`), pushed; S stacked on M
    // (`s.txt`), merged with W0 and recorded as P0 so the newest write lists
    // both M (kept) and S (direct member); M2, a rewrite of M on M's base
    // with another change id that replaces `m two`; P published as a merge of
    // P0 and M2 whose `m.txt` keeps M2's replacement (`m one`, `m TWO`).
    let lab = Lab::new();
    lab.branch("feat/m", "m.txt", "m one\nm two\n");
    let m = commit_at(&lab, "feat/m");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w0 = publish(&lab);
    let s = commit_files(&lab, "feat/s", m.as_str(), &[("s.txt", "stacked\n")]);
    let p0 = compose(&lab, &[w0.as_str(), "feat/s"], |_| {});
    publish(&lab);
    let cut_p0 = knives_release(&lab, &home, &["cut"]);
    assert_ne!(cut_p0.status.code(), Some(3), "fixture: {}", both(&cut_p0));
    let p0_event = newest_event(&home);
    assert!(
        records_member(&p0_event, &m) && records_member(&p0_event, &s),
        "fixture: newest write must list both M and S: {p0_event:?}"
    );
    lab.branch("feat/m2", "m.txt", "m one\nm TWO\n");
    let p = compose(&lab, &[p0.as_str(), "feat/m2"], |work| {
        std::fs::write(work.join("m.txt"), "m one\nm TWO\n").expect("write m.txt");
    });
    publish(&lab);
    let before = entries(&home).len();

    // When: a plain cut runs.
    let refused = knives_release(&lab, &home, &["cut"]);

    // Then: refused, offers `--allow-loss` (never `--allow-drop` or
    // `dropped`), names `m two` under both M and S and the release P, and
    // writes nothing.
    let out = assert_refuses_offering_allow_loss(&refused, "plain cut of P");
    assert!(out.contains("m two"), "{out}");
    assert!(out.contains(m.short()) || out.contains("feat/m"), "{out}");
    assert!(out.contains(s.short()) || out.contains("feat/s"), "{out}");
    assert!(out.contains(p.short()), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");

    // When: cut with `--allow-loss 'review: the loss is intended'`.
    let reason = "review: the loss is intended";
    let recorded = knives_release(&lab, &home, &["cut", "--allow-loss", reason]);
    let out = both(&recorded);

    // Then: recorded; event names `m.txt:2` as lost for M and S with P and
    // `; why lost: <reason>`, holds no `dropped`, and keeps M and S.
    assert_ne!(recorded.status.code(), Some(3), "{out}");
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&p.as_str().to_owned()));
    assert!(!event.text.contains("dropped"), "{event:?}");
    assert!(event.text.contains("m.txt:2"), "{event:?}");
    assert!(
        event.text.contains(m.short()) || event.text.contains("feat/m"),
        "{event:?}"
    );
    assert!(
        event.text.contains(s.short()) || event.text.contains("feat/s"),
        "{event:?}"
    );
    assert!(event.text.contains(p.short()), "{event:?}");
    assert!(
        event.text.contains(&format!("; why lost: {reason}")),
        "{event:?}"
    );
    assert!(records_member(&event, &m), "{event:?}");
    assert!(records_member(&event, &s), "{event:?}");
}

#[test]
fn a_new_members_own_lost_line_is_recorded_as_lost_not_waived() {
    // Given: the shape of
    // `a_published_merge_that_drops_a_new_members_line_is_refused_until_allow_loss_records_it`:
    // a published merge that keeps `gamma one` and loses `gamma two` of its
    // new member `feat/gamma`.
    let (lab, home, published, gamma) = published_over_the_first_cut(|work| {
        std::fs::write(work.join("gamma.txt"), "gamma one\n").expect("write gamma.txt");
    });
    let before = entries(&home).len();

    // When: a plain cut runs.
    let refused = knives_release(&lab, &home, &["cut"]);

    // Then: refused offering `--allow-loss`, never `--allow-drop`, naming
    // `gamma two` and the release.
    let out = assert_refuses_offering_allow_loss(&refused, "new member lost line");
    assert!(out.contains("gamma two"), "{out}");
    assert!(
        out.contains(gamma.short()) || out.contains("feat/gamma"),
        "{out}"
    );
    assert!(out.contains(published.short()), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");

    // When: cut with `--allow-loss <reason>` and no `--allow-drop`.
    let reason = "review: gamma two intentionally omitted";
    let recorded = knives_release(&lab, &home, &["cut", "--allow-loss", reason]);
    let out = both(&recorded);

    // Then: recorded as lost with line, member, release and reason, with no
    // `dropped` and no `--allow-drop`.
    assert_ne!(recorded.status.code(), Some(3), "{out}");
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&published.as_str().to_owned()));
    assert!(!event.text.contains("dropped"), "{event:?}");
    assert!(!event.text.contains("without the lines of"), "{event:?}");
    assert!(event.text.contains("gamma.txt:2"), "{event:?}");
    assert!(
        event.text.contains(gamma.short()) || event.text.contains("feat/gamma"),
        "{event:?}"
    );
    assert!(event.text.contains(published.short()), "{event:?}");
    assert!(
        event.text.contains(&format!("; why lost: {reason}")),
        "{event:?}"
    );
    assert!(records_member(&event, &gamma), "{event:?}");
}

#[test]
fn a_refusal_names_every_lost_line_of_the_parents_and_the_recorded_members_at_once() {
    // Given: [`published_over_the_first_cut`], whose merge loses `gamma
    // two`, a line of its new member parent `feat/gamma` (the audit's
    // finding), and `alpha two`, a line of the cut's member `feat/alpha`,
    // which it holds through its carrier (the gate's finding).
    let (lab, home, published, gamma) = published_over_the_first_cut(|work| {
        std::fs::write(work.join("gamma.txt"), "gamma one\n").expect("write gamma.txt");
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("write alpha.txt");
    });
    let alpha = commit_at(&lab, "feat/alpha");
    let before = entries(&home).len();

    // When: a plain cut runs, with no `--allow-loss`.
    let refused = knives_release(&lab, &home, &["cut"]);

    // Then: one refusal offers `--allow-loss` once, never `--allow-drop`,
    // names both lines, each under its member with the release that lost
    // it, and writes nothing.
    let out = assert_refuses_offering_allow_loss(&refused, "lost lines of a parent and a member");
    assert_eq!(out.matches("--allow-loss").count(), 1, "{out}");
    assert_eq!(out.matches("lines each member lacks:").count(), 1, "{out}");
    let lacks: Vec<&str> = out
        .lines()
        .skip_while(|line| *line != "  lines each member lacks:")
        .collect();
    let named = |member: &CommitId, line: &str| {
        lacks.windows(2).any(|pair| {
            let [heading, lost] = pair else {
                return false;
            };
            heading.starts_with("    ")
                && heading.ends_with(&format!("{}:", member.short()))
                && lost.contains(line)
                && lost.ends_with(&format!(" (lost in {})", published.short()))
        })
    };
    for (member, line) in [(&gamma, "gamma two"), (&alpha, "alpha two")] {
        assert!(
            named(member, line),
            "{line} under {}: {out}",
            member.short()
        );
    }
    assert_eq!(entries(&home).len(), before, "{out}");

    // When: the cut runs with `--allow-loss <reason>`.
    let reason = "review: gamma two and alpha two left out";
    let recorded = knives_release(&lab, &home, &["cut", "--allow-loss", reason]);
    let out = both(&recorded);

    // Then: the published merge is recorded, and its event names both
    // lines as lost, each with its member and the release, then the reason.
    assert_ne!(recorded.status.code(), Some(3), "{out}");
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&published.as_str().to_owned()));
    assert!(!event.text.contains("dropped"), "{event:?}");
    for (path, member, commit) in [
        ("gamma.txt", "feat/gamma", &gamma),
        ("alpha.txt", "feat/alpha", &alpha),
    ] {
        assert!(
            event.text.contains(&format!(
                "; lost: {path}:2 ({member}@{}: 1 line(s), lost in {})",
                commit.short(),
                published.short()
            )),
            "{event:?}"
        );
    }
    assert!(
        event.text.contains(&format!("; why lost: {reason}")),
        "{event:?}"
    );
    assert!(records_member(&event, &gamma), "{event:?}");
    assert!(records_member(&event, &alpha), "{event:?}");
}

#[test]
fn a_cut_event_names_members_that_lost_the_same_lines_in_one_group() {
    // Given: W0 cut of `feat/m` (`m one`, `m two`), pushed; `feat/s`
    // stacked on `feat/m`, merged with W0 and recorded as P0, which lists
    // both; then P published by hand as a merge of P0 and `feat/zeta` that
    // loses `m two`, a line `feat/m` added, which `feat/s`'s history holds.
    let lab = Lab::new();
    lab.branch("feat/m", "m.txt", "m one\nm two\n");
    let m = commit_at(&lab, "feat/m");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w0 = publish(&lab);
    let s = commit_files(&lab, "feat/s", m.as_str(), &[("s.txt", "stacked\n")]);
    let p0 = compose(&lab, &[w0.as_str(), "feat/s"], |_| {});
    publish(&lab);
    let cut_p0 = knives_release(&lab, &home, &["cut"]);
    assert_ne!(cut_p0.status.code(), Some(3), "fixture: {}", both(&cut_p0));
    let p0_event = newest_event(&home);
    assert!(
        records_member(&p0_event, &m) && records_member(&p0_event, &s),
        "fixture: P0 must list both M and S: {p0_event:?}"
    );
    lab.branch("feat/zeta", "zeta.txt", "zeta\n");
    let p = compose(&lab, &[p0.as_str(), "feat/zeta"], |work| {
        std::fs::write(work.join("m.txt"), "m one\n").expect("write m.txt");
    });
    publish(&lab);

    // When: a plain cut runs.
    let refused = knives_release(&lab, &home, &["cut"]);

    // Then: refused, offering `--allow-loss`.
    let out = assert_refuses_offering_allow_loss(&refused, "stacked members' lost line");
    assert!(out.contains("m two"), "{out}");

    // When: the cut runs with `--allow-loss <reason>`.
    let reason = "review: m two left out";
    let recorded = knives_release(&lab, &home, &["cut", "--allow-loss", reason]);
    let out = both(&recorded);

    // Then: recorded; its event names `m.txt:2` once, in one group that
    // names both members and P, the release that lost it, then the reason.
    assert_ne!(recorded.status.code(), Some(3), "{out}");
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&p.as_str().to_owned()));
    assert_eq!(event.text.matches("m.txt:2").count(), 1, "{event:?}");
    assert_eq!(event.text.matches("; lost: ").count(), 1, "{event:?}");
    let (_, rest) = event
        .text
        .split_once("; lost: m.txt:2 (")
        .unwrap_or_else(|| panic!("no group of m.txt:2: {event:?}"));
    let (group, _) = rest
        .split_once("; ")
        .unwrap_or_else(|| panic!("nothing after the group: {event:?}"));
    assert!(group.contains(m.short()), "{group}: {event:?}");
    assert!(group.contains(s.short()), "{group}: {event:?}");
    assert!(
        group.ends_with(&format!(": 1 line(s), lost in {})", p.short())),
        "{group}: {event:?}"
    );
    assert!(
        event.text.contains(&format!("; why lost: {reason}")),
        "{event:?}"
    );
    assert!(records_member(&event, &m), "{event:?}");
    assert!(records_member(&event, &s), "{event:?}");
}

#[test]
fn a_line_lost_below_the_listing_write_names_the_release_that_lost_it() {
    // Given: W0 cut of M (`m one`, `m two`), pushed; R1 published by hand as
    // W0 + `feat/b1` keeping `m two`, tagged (unrecorded); R2 published by
    // hand as R1 + `feat/b2` losing `m two`, tagged (unrecorded); then P
    // published as a merge of W0 (its carrier, the write that lists M), R2
    // and `feat/b3`, so R1 and R2 are the published releases in P's history
    // after W0.
    let lab = Lab::new();
    lab.branch("feat/m", "m.txt", "m one\nm two\n");
    let m = commit_at(&lab, "feat/m");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w0 = publish(&lab);
    lab.branch("feat/b1", "b1.txt", "b1\n");
    let r1 = compose(&lab, &[w0.as_str(), "feat/b1"], |_| {});
    publish(&lab);
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", r1.as_str()]);
    lab.branch("feat/b2", "b2.txt", "b2\n");
    let r2 = compose(&lab, &[r1.as_str(), "feat/b2"], |work| {
        std::fs::write(work.join("m.txt"), "m one\n").expect("write m.txt");
    });
    publish(&lab);
    lab.jj_work(["tag", "set", "v1.0.0-int.2", "-r", r2.as_str()]);
    // P is cut against W0, its carrier, with R1 and R2 both tagged between
    // W0 and P.
    lab.branch("feat/b3", "b3.txt", "b3\n");
    let p = compose(&lab, &[w0.as_str(), r2.as_str(), "feat/b3"], |work| {
        std::fs::write(work.join("m.txt"), "m one\n").expect("write m.txt");
    });
    publish(&lab);

    // When: a plain cut runs, then with `--allow-loss`.
    let refused = knives_release(&lab, &home, &["cut"]);

    // Then: refused offering `--allow-loss`, naming R2 (not R1 and not P) as
    // the release that lost `m two`.
    let out = assert_refuses_offering_allow_loss(&refused, "lost below listing write");
    assert!(out.contains("m two"), "{out}");
    assert!(
        out.contains(r2.short()),
        "refusal must name R2 ({}) as the release that lost m two: {out}",
        r2.short()
    );
    let reason = "review: lost in R2";
    let recorded = knives_release(&lab, &home, &["cut", "--allow-loss", reason]);
    let rec_out = both(&recorded);
    assert_ne!(recorded.status.code(), Some(3), "{rec_out}");
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&p.as_str().to_owned()));
    assert!(event.text.contains("m.txt:2"), "{event:?}");
    assert!(
        event.text.contains(m.short()) || event.text.contains("feat/m"),
        "{event:?}"
    );
    assert!(
        event.text.contains(r2.short()),
        "event must name R2 ({}) as the release that lost m two: {event:?}",
        r2.short()
    );
    assert!(
        !event.text.contains(r1.short()),
        "R1 kept m two and must not be blamed: {event:?}"
    );
    assert!(
        event.text.contains(&format!("; why lost: {reason}")),
        "{event:?}"
    );
}

#[test]
fn a_line_lost_in_an_unpublished_edit_names_the_next_published_release() {
    // Given: W0 cut of M (`m one`, `m two`), pushed; an unpublished commit E
    // (no tag, no `record: published` note) on W0 + `feat/b1` that loses
    // `m two`, recorded as an edit event; then R published as a merge of W0
    // (carrier), E and `feat/b2`, tagged, keeping E's `m.txt` without `m two`.
    let lab = Lab::new();
    lab.branch("feat/m", "m.txt", "m one\nm two\n");
    let m = commit_at(&lab, "feat/m");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w0 = publish(&lab);
    lab.branch("feat/b1", "b1.txt", "b1\n");
    let b1 = commit_at(&lab, "feat/b1");
    let e = compose(&lab, &[w0.as_str(), "feat/b1"], |work| {
        std::fs::write(work.join("m.txt"), "m one\n").expect("write m.txt");
    });
    // Record E as an unpublished adopt (it lists `feat/b1`, not M, with W0 as
    // carrier; never pushed, never tagged, no `record: published` note).
    append_adopt_event(&lab, &home, (&e, ("cut", &w0)), (&[("feat/b1", b1)], &w0));
    lab.branch("feat/b2", "b2.txt", "b2\n");
    let r = compose(&lab, &[e.as_str(), "feat/b2"], |work| {
        std::fs::write(work.join("m.txt"), "m one\n").expect("write m.txt");
    });
    publish(&lab);
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", r.as_str()]);

    // When: a plain cut runs, then with `--allow-loss`.
    let refused = knives_release(&lab, &home, &["cut"]);

    // Then: refused offering `--allow-loss`, naming R (not unpublished edit E)
    // as the release that lost `m two`; recorded event names R, not E.
    let out = assert_refuses_offering_allow_loss(&refused, "lost in unpublished edit");
    assert!(out.contains("m two"), "{out}");
    assert!(
        out.contains(r.short()),
        "refusal must name published R ({}): {out}",
        r.short()
    );
    let reason = "review: published in R";
    let recorded = knives_release(&lab, &home, &["cut", "--allow-loss", reason]);
    let rec_out = both(&recorded);
    assert_ne!(recorded.status.code(), Some(3), "{rec_out}");
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&r.as_str().to_owned()));
    assert!(event.text.contains("m.txt:2"), "{event:?}");
    assert!(
        event.text.contains(m.short()) || event.text.contains("feat/m"),
        "{event:?}"
    );
    assert!(
        event.text.contains(r.short()),
        "event must name R ({}) as the release that lost m two: {event:?}",
        r.short()
    );
    let lost_section = event
        .text
        .split_once("; why lost:")
        .map_or(event.text.as_str(), |(before, _)| before);
    assert!(
        !lost_section.contains(&format!("in {}", e.short()))
            && !lost_section.contains(&format!("by {}", e.short())),
        "unpublished edit E ({}) must not be blamed as the release that lost m two: {event:?}",
        e.short()
    );
    assert!(
        event.text.contains(&format!("; why lost: {reason}")),
        "{event:?}"
    );
}

#[test]
fn a_member_recorded_with_lost_lines_is_still_held_at_the_next_cut() {
    // Given: W1 cut of M (`m one`, `m two`), pushed; P1 published as W1 +
    // `feat/gamma` without `m two`, recorded with `--allow-loss`; then P2
    // published as P1 + `feat/zeta` that also loses `m one`.
    let lab = Lab::new();
    lab.branch("feat/m", "m.txt", "m one\nm two\n");
    let m = commit_at(&lab, "feat/m");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w1 = publish(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let p1 = compose(&lab, &[w1.as_str(), "feat/gamma"], |work| {
        std::fs::write(work.join("m.txt"), "m one\n").expect("write m.txt");
    });
    publish(&lab);
    let recorded = knives_release(&lab, &home, &["cut", "--allow-loss", "review: m two"]);
    assert!(
        recorded.status.code() != Some(3) && recorded.status.success(),
        "P1 cut with --allow-loss: {}",
        both(&recorded)
    );
    let p1_event = newest_event(&home);
    assert!(records_member(&p1_event, &m));
    // The record of a commit composed by hand carries knives' own mark: its
    // members match no recorded write. It is still the record the next cut
    // is held against.
    assert_eq!(
        knives::release_model::unchecked_mark(&p1_event),
        Some(knives::release_model::UNCHECKED_NO_MATCH),
        "{p1_event:?}"
    );
    lab.branch("feat/zeta", "zeta.txt", "zeta\n");
    compose(&lab, &[p1.as_str(), "feat/zeta"], |work| {
        std::fs::write(work.join("m.txt"), "").expect("write m.txt");
    });
    publish(&lab);
    let before = entries(&home).len();

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: refused, names `m one`, and writes nothing.
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("m one"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_lost_line_with_no_reason_refuses() {
    // Given: W1 cut of `feat/alpha` (`alpha one`, `alpha two`), pushed; P1
    // published as a merge of W1 and `feat/gamma` without `alpha two`.
    let (lab, home, published, _gamma) = published_over_the_first_cut(|work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("write alpha.txt");
    });
    let alpha = commit_at(&lab, "feat/alpha");
    let before = entries(&home).len();

    // When: a plain cut runs with no `--allow-loss`.
    let refused = knives_release(&lab, &home, &["cut"]);

    // Then: refused offering `--allow-loss` (never `--allow-drop`), naming
    // `alpha two`, `feat/alpha`, and the release that lost it, writing nothing.
    let out = assert_refuses_offering_allow_loss(&refused, "lost line with no reason");
    assert!(out.contains("alpha two"), "{out}");
    assert!(
        out.contains(alpha.short()) || out.contains("feat/alpha"),
        "{out}"
    );
    assert!(out.contains(published.short()), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_cut_loss_reason_that_ends_like_a_mark_or_holds_parents_reads_as_neither() {
    // Given: W1 cut of `feat/alpha` (`alpha one`, `alpha two`), pushed; P1
    // published as a merge of W1 and `feat/gamma` without `alpha two`.
    let (lab, home, p1, gamma) = published_over_the_first_cut(|work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("write alpha.txt");
    });
    let w1 = release_parents(&lab, p1.as_str())[0].clone();

    // When: a plain cut runs first.
    let refused = knives_release(&lab, &home, &["cut"]);

    // Then: refused offering `--allow-loss`, never `--allow-drop`.
    let _ = assert_refuses_offering_allow_loss(&refused, "hostile reason pre-check");

    // When: cut with a reason that contains `; parents: x` and ends with
    // `; unchecked: no record`.
    let hostile = "see review; parents: x; unchecked: no record";
    let recorded = knives_release(&lab, &home, &["cut", "--allow-loss", hostile]);
    let out = both(&recorded);

    // Then: recorded; the event's unchecked mark is knives' own, `no match`
    // (P1's members match no recorded write), never the reason's `no
    // record`; its structured `parents` are P1's parents (carrier W1 +
    // member `feat/gamma`), and a next plain cut on P1 keeping its tree takes
    // it as the newest write and is not refused for `alpha two`.
    assert_ne!(recorded.status.code(), Some(3), "{out}");
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&p1.as_str().to_owned()));
    assert_eq!(
        knives::release_model::unchecked_mark(&event),
        Some(knives::release_model::UNCHECKED_NO_MATCH),
        "loss reason must not read as an unchecked mark: {event:?}"
    );
    let parent_commits: Vec<&str> = event
        .parents
        .iter()
        .map(|parent| parent.commit.as_str())
        .collect();
    assert!(
        parent_commits.contains(&gamma.as_str()) && parent_commits.contains(&w1.as_str()),
        "structured parents must be P1's parents (gamma and carrier W1): {event:?}"
    );
    assert!(
        event.text.contains(&format!("; why lost: {hostile}")),
        "{event:?}"
    );
    // And: the reason sits before the restated record, so no reason, however
    // it ends, is the end of the text a reader takes the mark from.
    let why = event.text.find("; why lost: ").expect("the loss reason");
    let restated = event
        .text
        .find("; previous cut ")
        .expect("the restated previous cut");
    assert!(
        why < restated,
        "the loss reason must come before the restated record: {event:?}"
    );
    lab.branch("feat/zeta", "zeta.txt", "zeta\n");
    let p2 = compose(&lab, &[p1.as_str(), "feat/zeta"], |_| {});
    publish(&lab);
    let next = knives_release(&lab, &home, &["cut"]);
    let next_out = both(&next);
    assert_ne!(next.status.code(), Some(3), "{next_out}");
    let next_event = newest_event(&home);
    assert_eq!(next_event.evidence.first(), Some(&p2.as_str().to_owned()));
    assert!(records_carrier(&next_event, &p1), "{next_event:?}");

    // And: the marked record still does a record's job. The next cut read
    // `feat/alpha` against it, the newest recorded write that lists it (so
    // `alpha two`, which P1 already lacked, was not charged again), and
    // keeps `feat/alpha` as a recorded member; a later release that loses
    // `alpha one`, which P1 held, is refused for it.
    let alpha = commit_at(&lab, "feat/alpha");
    assert!(records_member(&next_event, &alpha), "{next_event:?}");
    lab.branch("feat/eta", "eta.txt", "eta\n");
    compose(&lab, &[p2.as_str(), "feat/eta"], |work| {
        std::fs::write(work.join("alpha.txt"), "").expect("write alpha.txt");
    });
    publish(&lab);
    let before = entries(&home).len();
    let lost = knives_release(&lab, &home, &["cut"]);
    let lost_out = both(&lost);
    assert_eq!(lost.status.code(), Some(3), "{lost_out}");
    assert!(lost_out.contains("alpha one"), "{lost_out}");
    assert_eq!(entries(&home).len(), before, "{lost_out}");
}

#[test]
fn a_member_only_an_unpushed_edit_holds_is_still_recorded_as_dropped() {
    // Given: the shape of
    // `a_fixed_record_without_a_member_only_an_unpushed_edit_holds_says_to_move_the_release_to_it`:
    // W0 cut of `feat/alpha`, pushed; `feat/beta` included and pushed;
    // `feat/gamma` included and NOT pushed; bookmark moved back to the pushed
    // edit, whose history does not hold `feat/gamma`.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let inc_beta = knives_release(&lab, &home, &["include", "feat/beta"]);
    assert!(inc_beta.status.success(), "fixture: {}", both(&inc_beta));
    let published = publish(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let inc_gamma = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(inc_gamma.status.success(), "fixture: {}", both(&inc_gamma));
    let gamma = commit_at(&lab, "feat/gamma");
    lab.jj_work([
        "bookmark",
        "set",
        "integration",
        "-r",
        published.as_str(),
        "--allow-backwards",
    ]);
    let before = entries(&home).len();

    // When: a plain cut runs, then with `--allow-drop <gamma>`.
    let refused = knives_release(&lab, &home, &["cut"]);
    let out = both(&refused);

    // Then: `feat/gamma` is not in the published commit's history, so it is
    // still a drop named by `--allow-drop`, never `--allow-loss`; stating it
    // records the published commit naming `feat/gamma` as dropped.
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!("--allow-drop {}", gamma.short())),
        "{out}"
    );
    assert!(!out.contains("--allow-loss"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
    let recorded = knives_release(&lab, &home, &["cut", "--allow-drop", gamma.short()]);
    let rec_out = both(&recorded);
    assert_ne!(recorded.status.code(), Some(3), "{rec_out}");
    let event = newest_event(&home);
    assert_eq!(event.evidence.first(), Some(&published.as_str().to_owned()));
    assert!(
        event.text.contains("dropped") && event.text.contains(gamma.short()),
        "{event:?}"
    );
}

// ---------------------------------------------------------------------------
// Missed releases
// ---------------------------------------------------------------------------

#[test]
fn at_records_unrecorded_published_releases_under_a_newer_adopt_in_order() {
    // Given: W0 cut; P1 (W0 + `feat/beta`) and P2 (P1 + `feat/gamma`)
    // published by hand, each tagged, unrecorded; then A3 descending from P2
    // recorded as an adopt event over the unrecorded carrier P2 and published.
    let (lab, home, [w0, p1, p2, a3], [beta, gamma, delta]) = missed_releases_under_adopt();
    let tags_before = lab.jj_work_output(["tag", "list"]);
    let before = entries(&home).len();

    // When: `cut --at P1` runs.
    let at_p1 = knives_release(&lab, &home, &["cut", "--at", p1.as_str()]);
    let out = both(&at_p1);

    // Then: not refused as in the newest recorded write's history; P1 is
    // recorded against W0 (one event); read-only: local `integration` is still
    // A3, and `knives audit` names no `release-drift` for `integration`.
    assert!(
        !out.contains("or in its history"),
        "cut --at P1 refused as in the newest recorded write's history: {out}"
    );
    assert_ne!(at_p1.status.code(), Some(3), "{out}");
    assert_eq!(entries(&home).len(), before + 1, "{out}");
    let p1_event = newest_event(&home);
    assert_eq!(p1_event.evidence.first(), Some(&p1.as_str().to_owned()));
    assert!(records_carrier(&p1_event, &w0), "{p1_event:?}");
    assert_eq!(
        commit_at(&lab, "integration"),
        a3,
        "local integration must still be A3"
    );
    let report = audit_report(&lab, &home);
    assert!(
        !report["findings"]
            .as_array()
            .expect("findings")
            .iter()
            .any(|finding| {
                finding["kind"] == "release-drift" && finding.to_string().contains("integration")
            }),
        "audit must name no release-drift for integration when P1 was recorded historically: {report}"
    );

    // When: `cut --at P2` runs, then a plain `cut` for A3.
    let at_p2 = knives_release(&lab, &home, &["cut", "--at", p2.as_str()]);
    let out = both(&at_p2);
    assert_ne!(at_p2.status.code(), Some(3), "{out}");
    assert_eq!(entries(&home).len(), before + 2, "{out}");
    let p2_event = newest_event(&home);
    assert_eq!(p2_event.evidence.first(), Some(&p2.as_str().to_owned()));
    assert!(records_carrier(&p2_event, &p1), "{p2_event:?}");

    let plain_a3 = knives_release(&lab, &home, &["cut"]);
    let out = both(&plain_a3);
    assert_ne!(plain_a3.status.code(), Some(3), "{out}");
    assert_eq!(entries(&home).len(), before + 3, "{out}");
    let a3_event = newest_event(&home);
    assert_eq!(a3_event.evidence.first(), Some(&a3.as_str().to_owned()));
    assert!(records_carrier(&a3_event, &p2), "{a3_event:?}");
    for member in [&beta, &gamma, &delta] {
        assert!(records_member(&a3_event, member), "{a3_event:?}");
    }
    assert_eq!(commit_at(&lab, "integration"), a3);
    assert_eq!(commit_at(&lab, "integration@origin"), a3);
    assert_eq!(lab.jj_work_output(["tag", "list"]), tags_before);
}

#[test]
fn at_refuses_the_newer_of_two_unrecorded_releases_first() {
    // Given: W0 cut, P1 and P2 published by hand and tagged, unrecorded, with
    // P2 descending from P1 (`two_unrecorded_releases` shape, P2 at head).
    let (lab, home, [p0, p1, _p2], _land, _beta) = two_unrecorded_releases(|_| {});
    let before = entries(&home).len();

    // When: `cut --at P1` runs before P0 is recorded.
    let refused = knives_release(&lab, &home, &["cut", "--at", p1.as_str()]);
    let out = both(&refused);

    // Then: refused, names P0, writes nothing.
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains(p0.short()), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn at_refuses_an_unpublished_ancestor_of_the_newest_write() {
    // Given: [`missed_releases_under_adopt_tagging`] with P1 untagged: P1 is
    // a release-shaped merge of W0 and `feat/beta` in A3's history that no
    // tag and no `record: published` note names, and that would otherwise be
    // recorded as `at_records_unrecorded_published_releases_under_a_newer_adopt_in_order`
    // records the tagged P1.
    let (lab, home, [_w0, p1, _p2, a3], _members) = missed_releases_under_adopt_tagging(false);
    let before = entries(&home).len();

    // When: `cut --at P1` runs.
    let refused = knives_release(&lab, &home, &["cut", "--at", p1.as_str()]);
    let out = both(&refused);

    // Then: refused and writes nothing, because P1 is not published. Main
    // refuses it as in A3's history (`or in its history`), which this row
    // also accepts so that it passes there; the change prints no such words
    // for P1 and says it `is not published`.
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
    assert!(
        out.contains(&format!(
            "refusing to cut integration --at {}: it is in the history of integration's \
             recorded write {}, and it is not published",
            p1.short(),
            a3.short()
        )) || out.contains("or in its history"),
        "{out}"
    );
}

#[test]
fn at_says_already_recorded_for_a_release_a_cut_records() {
    // Given: [`missed_releases_under_adopt`], P1 recorded once with `--at`.
    let (lab, home, [_w0, p1, _p2, _a3], _members) = missed_releases_under_adopt();
    let first = knives_release(&lab, &home, &["cut", "--at", p1.as_str()]);
    assert_ne!(
        first.status.code(),
        Some(3),
        "first cut --at P1: {}",
        both(&first)
    );
    let before = entries(&home).len();

    // When: `cut --at P1` runs a second time.
    let again = knives_release(&lab, &home, &["cut", "--at", p1.as_str()]);
    let out = both(&again);

    // Then: says `is already recorded` and writes nothing.
    assert!(out.contains("is already recorded"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn at_records_a_missed_release_while_a_newer_unpublished_write_stands() {
    // Given: [`missed_releases_under_adopt`], plus a later unpublished
    // `include` of another session that this clone does not hold (the newest
    // write by ledger time), simulated by a second clone that does not hold
    // that unpushed edit while holding W0, P1, P2 and A3.
    let (lab, home, [w0, p1, _p2, _a3], _members) = missed_releases_under_adopt();
    // Push tags so the second clone sees P1 and P2 as tagged published
    // releases.
    let work_git = {
        let colocated = lab.work_path().join(".git");
        if colocated.exists() {
            colocated
        } else {
            lab.work_path().join(".jj/repo/store/git")
        }
    };
    for tag in ["refs/tags/v1.0.0-int.1", "refs/tags/v1.0.0-int.2"] {
        let pushed = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(&work_git)
            .args(["push", "origin", tag])
            .output()
            .expect("push tag to origin");
        assert!(
            pushed.status.success(),
            "fixture: push tag {tag}: {}",
            both(&pushed)
        );
    }
    let clone = fresh_clone(&lab, "other-session");
    // Another session (the work checkout) writes an unpushed `include` on top
    // of A3, recording the newest write by ledger time, which `clone` never
    // fetches.
    lab.branch("feat/eps", "eps.txt", "eps\n");
    let unpushed = knives_release(&lab, &home, &["include", "feat/eps"]);
    assert_ne!(
        unpushed.status.code(),
        Some(3),
        "fixture: {}",
        both(&unpushed)
    );
    let newest_unheld = commit_at(&lab, "integration");
    assert!(
        knives::jj::Repo::open(&clone)
            .expect("open other clone")
            .resolve_commit(newest_unheld.as_str())
            .is_err(),
        "fixture: other clone must not hold the unpushed edit"
    );
    let before = entries(&home).len();

    // When: `cut --at P1` runs in `clone`.
    let at_p1 = release_in(&lab, &home, &clone, &["cut", "--at", p1.as_str()]);
    let out = both(&at_p1);

    // Then: not refused to fetch the unheld newest write; P1 is recorded
    // against W0, which `clone` holds; a plain cut of the publish head in
    // `clone` is still refused naming the unheld write.
    assert!(
        !(out.contains("does not hold") && out.contains(newest_unheld.short())),
        "cut --at P1 refused for unheld newest write {}: {out}",
        newest_unheld.short()
    );
    assert_ne!(at_p1.status.code(), Some(3), "{out}");
    assert_eq!(entries(&home).len(), before + 1, "{out}");
    let p1_event = newest_event(&home);
    assert_eq!(p1_event.evidence.first(), Some(&p1.as_str().to_owned()));
    assert!(records_carrier(&p1_event, &w0), "{p1_event:?}");

    let before_plain = entries(&home).len();
    let plain = release_in(&lab, &home, &clone, &["cut"]);
    let plain_out = both(&plain);
    assert_eq!(plain.status.code(), Some(3), "{plain_out}");
    assert!(plain_out.contains(newest_unheld.short()), "{plain_out}");
    assert_eq!(entries(&home).len(), before_plain, "{plain_out}");
}

// ---------------------------------------------------------------------------
// No write over an unrecorded release
// ---------------------------------------------------------------------------

/// W0 cut of `feat/alpha` and pushed; P1 published by hand as a merge of
/// `feat/alpha`, `feat/beta` and W0, not recorded. Returns the lab, home, W0
/// and P1.
fn published_unrecorded_release_for_guard() -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w0 = publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let p1 = compose(&lab, &["feat/alpha", "feat/beta", w0.as_str()], |_| {});
    publish(&lab);
    (lab, home, w0, p1)
}

/// One verb's run over a published release that no event records: its
/// output, the ledger's entry count before and after it, and that release.
struct GuardRun {
    verb: &'static str,
    output: std::process::Output,
    entries: (usize, usize),
    published: CommitId,
}

impl GuardRun {
    fn of(
        verb: &'static str,
        home: &tempfile::TempDir,
        published: CommitId,
        run: impl FnOnce() -> std::process::Output,
    ) -> Self {
        let before = entries(home).len();
        let output = run();
        let after = entries(home).len();
        Self {
            verb,
            output,
            entries: (before, after),
            published,
        }
    }
}

#[test]
fn no_edit_or_adopt_writes_over_a_published_release_no_event_records() {
    // Given/When/Then: for each verb (`include`, `drop`, `advance`, `rebase`,
    // and `adopt` after the fast-forward recipe onto P1), over a published
    // release P1 that no ledger event records, the command writes nothing,
    // exits 3, and names P1 and `knives release cut --at <P1>`. Every verb
    // runs before the first assertion, so a failure names each verb that
    // wrote its event.
    let mut runs = Vec::new();

    let (lab, home, _w0, p1) = published_unrecorded_release_for_guard();
    lab.branch("feat/x", "x.txt", "x\n");
    runs.push(GuardRun::of("include", &home, p1, || {
        knives_release(&lab, &home, &["include", "feat/x"])
    }));

    let (lab, home, _w0, p1) = published_unrecorded_release_for_guard();
    runs.push(GuardRun::of("drop", &home, p1, || {
        knives_release(&lab, &home, &["drop", "feat/alpha", "--why", "x"])
    }));

    let (lab, home, _w0, p1) = published_unrecorded_release_for_guard();
    lab::extend_branch(&lab, "feat/beta", "beta.txt", "beta\nbeta grown\n");
    runs.push(GuardRun::of("advance", &home, p1, || {
        knives_release(&lab, &home, &["advance"])
    }));

    let (lab, home, _w0, p1) = published_unrecorded_release_for_guard();
    lab.advance_upstream("upstream moved\n");
    let trunk = commit_at(&lab, "main@upstream");
    runs.push(GuardRun::of("rebase", &home, p1, || {
        knives_release(&lab, &home, &["rebase", trunk.as_str()])
    }));

    // `adopt`: an unpushed `include` over W0, then P1 published by hand over
    // W0, then releases.md's fast-forward of the include onto P1.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w0 = publish(&lab);
    lab.branch("feat/x", "x.txt", "x\n");
    let included = knives_release(&lab, &home, &["include", "feat/x"]);
    assert!(included.status.success(), "fixture: {}", both(&included));
    let pre = commit_at(&lab, "integration");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let p1 = compose(&lab, &[w0.as_str(), "feat/beta"], |_| {});
    publish(&lab);
    lab.jj_work([
        "bookmark",
        "set",
        "integration",
        "-r",
        pre.as_str(),
        "--allow-backwards",
    ]);
    lab::fast_forward(&lab, "integration");
    let why = format!("fast-forward of {} onto {}", pre.short(), p1.short());
    runs.push(GuardRun::of("adopt", &home, p1, || {
        knives_release(
            &lab,
            &home,
            &["adopt", "integration", "--why", why.as_str()],
        )
    }));

    let wrote: Vec<String> = runs
        .iter()
        .filter(|run| run.entries.0 != run.entries.1)
        .map(|run| format!("{}: {}", run.verb, both(&run.output)))
        .collect();
    assert!(
        wrote.is_empty(),
        "wrote a ledger event over a published release no event records:\n{}",
        wrote.join("\n")
    );
    for run in &runs {
        let (verb, out, published) = (run.verb, both(&run.output), run.published.short());
        assert_eq!(run.output.status.code(), Some(3), "{verb}: {out}");
        assert!(
            out.contains(published),
            "{verb} must name {published}: {out}"
        );
        assert!(
            out.contains(&format!("knives release cut --at {published}")),
            "{verb} must name `knives release cut --at {published}`: {out}"
        );
    }
}

/// An id no commit of a lab has, in full and lower case.
const NO_COMMIT: &str = "1111111111111111111111111111111111111111";

/// [`published_over_the_first_cut`] keeping every line, with the published
/// merge's message given a parent block whose one line names no parent when
/// `false_line` holds; else its message is the one `compose` writes, with
/// no block. Returns the lab, its home and the published merge.
fn published_with_a_false_line(false_line: bool) -> (Lab, tempfile::TempDir, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    publish(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma one\ngamma two\n");
    compose(&lab, &["integration", "feat/gamma"], |_| {});
    if false_line {
        let message = format!(
            "release: integration\n\nparent {NO_COMMIT} from feat/gone\n\nintegration, composed \
             by hand"
        );
        lab.jj_work(["describe", "-r", "integration", "-m", message.as_str()]);
    }
    let published = publish(&lab);
    (lab, home, published)
}

/// The stderr line a cut that records `commit` writes for its false line
/// `parent <NO_COMMIT> from feat/gone`.
fn recorded_false_line(commit: &CommitId) -> String {
    cut_false_line(commit, &format!("parent {NO_COMMIT} from feat/gone"))
}

#[test]
fn a_fixed_branchs_cut_records_its_published_commit_as_it_is_and_names_its_false_line() {
    for args in [&["cut"][..], &["cut", "--at", "integration@origin"][..]] {
        // Given: a published merge whose message's one parent line names no
        // parent, and (control) the same merge with no block.
        let (lab, home, published) = published_with_a_false_line(true);
        let (control_lab, control_home, control_published) = published_with_a_false_line(false);

        // When: the fixed branch's cut records it, plain or with `--at`.
        let recorded = knives_release(&lab, &home, args);
        let control = knives_release(&control_lab, &control_home, args);

        // Then: the false line is named on stderr once, and the commit is
        // recorded as it is: the exit is the control's, no commit is made,
        // and the event names the published commit and not the line.
        let out = both(&recorded);
        assert_eq!(
            false_lines_named(&recorded),
            [recorded_false_line(&published)],
            "{args:?}: {out}"
        );
        assert_eq!(
            false_lines_named(&control),
            Vec::<String>::new(),
            "{args:?}: {}",
            both(&control)
        );
        assert_ne!(recorded.status.code(), Some(3), "{args:?}: {out}");
        assert_eq!(
            recorded.status.code(),
            control.status.code(),
            "{args:?}: {out}\n{}",
            both(&control)
        );
        assert_eq!(commit_at(&lab, "integration"), published, "{args:?}: {out}");
        let event = newest_event(&home);
        assert_eq!(
            event.evidence.first(),
            Some(&published.as_str().to_owned()),
            "{args:?}: {event:?}"
        );
        assert!(!event.text.contains(NO_COMMIT), "{args:?}: {event:?}");
        assert_eq!(
            newest_event(&control_home).evidence.first(),
            Some(&control_published.as_str().to_owned())
        );
    }
}

// ---------------------------------------------------------------------------
// A missed release made of plain commits
// ---------------------------------------------------------------------------

/// W0, a cut of `feat/alpha`, pushed and recorded; then P, published by hand
/// as two commits of one parent each on W0 (`fix-one.txt`, then
/// `fix-two.txt`), the head of the branch `fix/two`, and tagged: no merge,
/// so it merges no member.
/// Returns the lab, its home, W0 and P.
fn plain_commit_release_on_the_first_cut() -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w0 = publish(&lab);
    commit_files(&lab, "fix/one", w0.as_str(), &[("fix-one.txt", "one\n")]);
    let p = commit_files(&lab, "fix/two", "fix/one", &[("fix-two.txt", "two\n")]);
    lab.jj_work(["bookmark", "delete", "fix/one"]);
    lab.jj_work(["bookmark", "set", "integration", "-r", p.as_str()]);
    assert_eq!(publish(&lab), p, "fixture: P is the published commit");
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", p.as_str()]);
    (lab, home, w0, p)
}

#[test]
fn at_records_a_published_release_of_plain_commits_on_the_recorded_cut() {
    // Given: [`plain_commit_release_on_the_first_cut`].
    let (lab, home, w0, p) = plain_commit_release_on_the_first_cut();
    let before = entries(&home).len();

    // When: `cut --at P` runs.
    let at_p = knives_release(&lab, &home, &["cut", "--at", p.as_str()]);
    let out = both(&at_p);

    // Then: P is recorded as one cut event at P, with W0, the recorded write
    // its history reaches, as its carrier; it is not refused for merging no
    // release it was made on.
    assert!(
        !out.contains("does not merge the release it was made on"),
        "cut --at P refused for its shape: {out}"
    );
    assert_ne!(at_p.status.code(), Some(3), "{out}");
    assert_eq!(entries(&home).len(), before + 1, "{out}");
    let event = newest_event(&home);
    assert!(event.text.starts_with("cut integration as "), "{event:?}");
    assert_eq!(
        event.evidence.first(),
        Some(&p.as_str().to_owned()),
        "{event:?}"
    );
    assert!(records_carrier(&event, &w0), "{event:?}");
}

#[test]
fn a_later_cut_holds_the_plain_commits_of_a_release_recorded_with_at() {
    // Given: [`plain_commit_release_on_the_first_cut`], P recorded with
    // `cut --at P`; then Q published by hand as a merge of P and `feat/beta`
    // that deletes `fix-one.txt`, which P's first commit added.
    let (lab, home, _, p) = plain_commit_release_on_the_first_cut();
    let at_p = knives_release(&lab, &home, &["cut", "--at", p.as_str()]);
    assert_ne!(at_p.status.code(), Some(3), "fixture: {}", both(&at_p));
    lab.branch("feat/beta", "beta.txt", "beta\n");
    compose(&lab, &[p.as_str(), "feat/beta"], |work| {
        std::fs::remove_file(work.join("fix-one.txt")).expect("remove fix-one.txt");
    });
    publish(&lab);
    let before = entries(&home).len();

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: the change of P's commits is held file by file, as an adopt's fix
    // by hand is: the cut is refused, names `fix-one.txt`, and writes nothing.
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("fix-one.txt"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn an_edit_over_an_unrecorded_release_of_plain_commits_names_its_record() {
    // Given: [`plain_commit_release_on_the_first_cut`], P not recorded.
    let (lab, home, _, p) = plain_commit_release_on_the_first_cut();
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let before = entries(&home).len();

    // When: `include feat/beta` runs over the published P.
    let include = knives_release(&lab, &home, &["include", "feat/beta"]);
    let out = both(&include);

    // Then: it is refused, names the `cut --at` that records P first, and
    // writes nothing.
    assert_eq!(include.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!("knives release cut --at {}", p.short())),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");
}

/// [`plain_commit_release_on_the_first_cut`], P recorded with `cut --at P`.
/// Returns the lab, its home, P and `c1`, P's first plain commit, the commit
/// `fix/one` named.
fn recorded_plain_commit_release() -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let (lab, home, _, p) = plain_commit_release_on_the_first_cut();
    let at_p = knives_release(&lab, &home, &["cut", "--at", p.as_str()]);
    assert_ne!(at_p.status.code(), Some(3), "fixture: {}", both(&at_p));
    let c1 = release_parents(&lab, p.as_str())[0].clone();
    (lab, home, p, c1)
}

#[test]
fn an_include_over_a_recorded_release_of_plain_commits_composes_on_it() {
    // Given: [`recorded_plain_commit_release`]; then `feat/beta`.
    let (lab, home, p, c1) = recorded_plain_commit_release();
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (alpha, beta) = (commit_at(&lab, "feat/alpha"), commit_at(&lab, "feat/beta"));

    // When: `include feat/beta` runs over P.
    let include = knives_release(&lab, &home, &["include", "feat/beta"]);
    let out = both(&include);

    // Then: it is written on P, read as the carrier, and `feat/beta`; no
    // line names `c1`; the new commit holds every plain commit's change and
    // W0's member.
    assert!(include.status.success(), "{out}");
    assert_eq!(
        release_parents(&lab, "integration"),
        [p.clone(), beta.clone()],
        "{out}"
    );
    assert!(!out.contains(c1.short()), "{out}");
    for file in ["fix-one.txt", "fix-two.txt", "alpha.txt", "beta.txt"] {
        assert!(has_file(&lab, "integration", file), "{file}: {out}");
    }
    let edit = newest_event(&home);
    assert!(records_carrier(&edit, &p), "{edit:?}");
    let written = commit_at(&lab, "integration");

    // When: it is published, and a plain cut runs.
    assert_eq!(publish(&lab), written, "fixture: the include is published");
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: it is recorded as one cut event at the new commit, with P as its
    // carrier and `feat/beta` and `feat/alpha` among its members.
    assert_ne!(cut.status.code(), Some(3), "{out}");
    let cuts: Vec<knives::ledger::Entry> = entries(&home)
        .into_iter()
        .filter(|entry| {
            entry.text.starts_with("cut integration as ")
                && entry.evidence.first() == Some(&written.as_str().to_owned())
        })
        .collect();
    assert_eq!(cuts.len(), 1, "{out}");
    let event = &cuts[0];
    assert!(records_carrier(event, &p), "{event:?}");
    assert!(records_member(event, &beta), "{event:?}");
    assert!(records_member(event, &alpha), "{event:?}");
}

#[test]
fn a_drop_over_a_recorded_release_of_plain_commits_names_no_plain_commit() {
    // Given: [`recorded_plain_commit_release`], whose `fix/two` bookmark is
    // at P, the last of its plain commits.
    let (lab, home, p, c1) = recorded_plain_commit_release();
    let before = entries(&home).len();

    // When: `drop fix/two` runs over P.
    let dropped = knives_release(&lab, &home, &["drop", "fix/two", "--why", "a wrong fix"]);
    let out = both(&dropped);

    // Then: it is refused, since P merges no member for `fix/two` to be:
    // it names no plain commit as the parent it drops, writes nothing, and
    // leaves `integration` at P.
    assert_eq!(dropped.status.code(), Some(3), "{out}");
    assert!(
        out.contains("integration carries no parent of fix/two"),
        "{out}"
    );
    assert!(!out.contains(c1.short()), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
    assert_eq!(commit_at(&lab, "integration"), p, "{out}");
}

#[test]
fn an_advance_over_a_recorded_release_of_plain_commits_names_no_plain_commit() {
    // Given: [`recorded_plain_commit_release`]; then `fix/one` set again at
    // a commit on `c1`, P's first plain commit, that grows `fix-one.txt`.
    let (lab, home, p, c1) = recorded_plain_commit_release();
    commit_files(
        &lab,
        "fix/one",
        c1.as_str(),
        &[("fix-one.txt", "one\nmore\n")],
    );
    let before = entries(&home).len();

    // When: a bare `advance`, then `advance fix/one`, runs over P.
    let bare = knives_release(&lab, &home, &["advance"]);
    let named = knives_release(&lab, &home, &["advance", "fix/one"]);

    // Then: neither moves `c1` as a stale member: each names no plain
    // commit, writes nothing, and leaves `integration` at P; the named one
    // is refused.
    for (run, output) in [("advance", &bare), ("advance fix/one", &named)] {
        let out = both(output);
        assert!(!out.contains(c1.short()), "{run}: {out}");
        assert_eq!(entries(&home).len(), before, "{run}: {out}");
        assert_eq!(commit_at(&lab, "integration"), p, "{run}: {out}");
    }
    assert_eq!(named.status.code(), Some(3), "{}", both(&named));
}

#[test]
fn the_plan_of_a_recorded_release_of_plain_commits_reads_it_as_the_carrier() {
    // Given: [`recorded_plain_commit_release`].
    let (lab, home, p, c1) = recorded_plain_commit_release();

    // When: the plan is read.
    let plan = knives_release(&lab, &home, &[]);
    let out = both(&plan);

    // Then: it lists P, labelled as the carrier, as the one parent of the
    // composition, and names no plain commit.
    assert!(
        out.contains(&format!(
            "{}  integration earlier write (carrier, not a member)",
            p.short()
        )),
        "{out}"
    );
    assert!(!out.contains(c1.short()), "{out}");
}

/// W0, a cut of `feat/alpha` (`alpha one`, `alpha two`), pushed; then P,
/// published by hand as two commits of one parent each on W0 and tagged:
/// `c1` adds `fix-one.txt`, and `p` adds `fix-two.txt` and removes
/// `alpha two` from `alpha.txt` without touching `fix-one.txt`. Returns the
/// lab, its home, W0, `feat/alpha`, `c1` and P.
fn plain_commits_with_member_loss() -> (
    Lab,
    tempfile::TempDir,
    CommitId,
    CommitId,
    CommitId,
    CommitId,
) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let alpha = commit_at(&lab, "feat/alpha");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w0 = publish(&lab);
    let c1 = commit_files(&lab, "fix/one", w0.as_str(), &[("fix-one.txt", "one\n")]);
    let p = commit_files(
        &lab,
        "fix/two",
        c1.as_str(),
        &[("fix-two.txt", "two\n"), ("alpha.txt", "alpha one\n")],
    );
    lab.jj_work(["bookmark", "delete", "fix/one"]);
    lab.jj_work(["bookmark", "delete", "fix/two"]);
    lab.jj_work(["bookmark", "set", "integration", "-r", p.as_str()]);
    assert_eq!(publish(&lab), p, "fixture: P is the published commit");
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", p.as_str()]);
    (lab, home, w0, alpha, c1, p)
}

/// A second fixture for
/// [`a_published_release_of_plain_commits_on_the_newest_cut_is_recorded_and_its_change_is_held`]:
/// W0, a cut of `feat/alpha`, pushed; P, published by hand as two commits of
/// one parent each on W0 and tagged, unrecorded; then Q, published by hand
/// as a merge of P and `feat/beta` and recorded as a cut; then `cut --at P`
/// records P after Q. Asserts that Q stays the newest cut.
fn plain_commits_recorded_after_a_descendant_cut_keeps_descendant_newest() {
    let (lab, home, w0, p) = plain_commit_release_on_the_first_cut();
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let beta = commit_at(&lab, "feat/beta");
    let q = compose(&lab, &[p.as_str(), "feat/beta"], |_| {});
    assert_eq!(publish(&lab), q, "fixture: Q is the published commit");
    lab.jj_work(["tag", "set", "v1.0.0-int.2", "-r", q.as_str()]);
    // Record Q as a cut directly in the ledger, with Q's own parents: P,
    // the release it was made on, as its carrier, and `feat/beta` as its
    // member. A cut that already stands above a missed release is written
    // this way, so `cut --at P` records P after Q in ledger time.
    let change = knives::jj::Repo::open(lab.work_path())
        .expect("open work repo")
        .change_id_of(q.as_str())
        .expect("change id of Q");
    let carrier_label = knives::release_model::carrier_label("integration");
    let provenance = vec![
        (carrier_label.clone(), p.clone()),
        ("feat/beta".to_owned(), beta.clone()),
    ];
    let parents = vec![
        knives::ledger::RecordedParent {
            commit: p.as_str().to_owned(),
            branches: vec![carrier_label],
        },
        knives::ledger::RecordedParent {
            commit: beta.as_str().to_owned(),
            branches: vec!["feat/beta".to_owned()],
        },
    ];
    let text = format!(
        "cut integration as {} (change {}) with 2 parent(s): {}; carries integration's earlier \
         write(s), not members: {}",
        q.short(),
        change.short(),
        knives::release_model::members_event_text(&provenance),
        p.short()
    );
    knives::ledger::Scribe::new(
        knives::ledger::Ledger::at(home.path().join("ledger").join("demo")),
        knives::ids::UpstreamName::new("demo"),
        lab.work_path().to_path_buf(),
        "fixture".to_owned(),
    )
    .record(&knives::ledger::Draft {
        evidence: vec![
            q.as_str().to_owned(),
            p.as_str().to_owned(),
            beta.as_str().to_owned(),
        ],
        parents,
        ..knives::ledger::Draft::event(Some("integration"), text, None)
    })
    .expect("fixture: record Q as a cut");
    assert_eq!(
        knives::release_model::last_recorded_cut(&entries(&home), Some("integration"))
            .map(|cut| cut.commit),
        Some(q.clone()),
        "fixture: Q is the newest cut before cut --at P"
    );
    let before = entries(&home).len();

    // When: `cut --at P` records the missed release of plain commits after Q.
    let at_p = knives_release(&lab, &home, &["cut", "--at", p.as_str()]);
    let out = both(&at_p);

    // Then: P is recorded as one cut event with W0 as its carrier, and Q
    // stays the newest cut: `knives audit` finds no `release-drift` for
    // `integration`, and a plain cut of Q says it is identical to the
    // newest recorded cut rather than re-recording Q over P.
    assert_ne!(at_p.status.code(), Some(3), "{out}");
    assert_eq!(entries(&home).len(), before + 1, "{out}");
    let p_event = newest_event(&home);
    assert_eq!(p_event.evidence.first(), Some(&p.as_str().to_owned()));
    assert!(records_carrier(&p_event, &w0), "{p_event:?}");
    let report = audit_report(&lab, &home);
    assert!(
        !report["findings"]
            .as_array()
            .expect("findings")
            .iter()
            .any(|finding| {
                finding["kind"] == "release-drift" && finding.to_string().contains("integration")
            }),
        "Q must stay the newest cut after P is recorded: {report}"
    );
    let plain = knives_release(&lab, &home, &["cut"]);
    let plain_out = both(&plain);
    assert_eq!(plain.status.code(), Some(3), "{plain_out}");
    assert!(
        plain_out.contains(&format!("identical to integration@origin ({})", q.short())),
        "Q must stay the newest cut when cutting again: {plain_out}"
    );
    assert_eq!(entries(&home).len(), before + 1, "{plain_out}");
}

#[test]
fn a_published_release_of_plain_commits_on_the_newest_cut_is_recorded_and_its_change_is_held() {
    // Given: W0, a cut of `feat/alpha` (`alpha one`, `alpha two`), pushed;
    // P published by hand as two commits of one parent each on W0 and tagged:
    // the first (`c1`) adds `fix-one.txt`, which the second does not touch,
    // and the second (`p`) adds `fix-two.txt` and removes `alpha two`.
    let (lab, home, w0, alpha, c1, p) = plain_commits_with_member_loss();
    let before = entries(&home).len();

    // When: `cut --at P` runs with no `--allow-loss`.
    let refused = knives_release(&lab, &home, &["cut", "--at", p.as_str()]);
    let refused_out = both(&refused);

    // Then: refused for the removed member line (never for merging no
    // release it was made on), and writes nothing.
    assert!(
        !refused_out.contains("does not merge the release it was made on"),
        "cut --at P refused for its shape: {refused_out}"
    );
    assert_eq!(refused.status.code(), Some(3), "{refused_out}");
    assert!(
        refused_out.contains("alpha two") && refused_out.contains("--allow-loss"),
        "{refused_out}"
    );
    assert_eq!(entries(&home).len(), before, "{refused_out}");

    // When: `cut --at P` runs with `--allow-loss`.
    let recorded = knives_release(
        &lab,
        &home,
        &["cut", "--at", p.as_str(), "--allow-loss", "reviewed loss"],
    );
    let rec_out = both(&recorded);

    // Then: P is recorded as one cut event at P whose carrier is W0, not
    // refused for its shape.
    assert!(
        !rec_out.contains("does not merge the release it was made on"),
        "cut --at P refused for its shape: {rec_out}"
    );
    assert_ne!(recorded.status.code(), Some(3), "{rec_out}");
    assert_eq!(entries(&home).len(), before + 1, "{rec_out}");
    let event = newest_event(&home);
    assert!(event.text.starts_with("cut integration as "), "{event:?}");
    assert_eq!(
        event.evidence.first(),
        Some(&p.as_str().to_owned()),
        "{event:?}"
    );
    assert!(records_carrier(&event, &w0), "{event:?}");

    // And: opening the ledger anew, the record is the newest cut, and its
    // members are W0's recorded members, never the first plain commit.
    let reopened = entries(&home);
    let cut = knives::release_model::last_recorded_cut(&reopened, Some("integration"))
        .expect("newest cut after reopening the ledger");
    assert_eq!(cut.commit, p, "{cut:?}");
    assert!(records_member(&event, &alpha), "{event:?}");
    assert!(!records_member(&event, &c1), "{event:?}");
    assert!(cut.members.contains(&alpha), "{cut:?}");
    assert!(!cut.members.contains(&c1), "{cut:?}");

    // When: a later published merge of P and `feat/beta` reverts the change
    // only the first plain commit made (`fix-one.txt`), and a plain cut runs.
    lab.branch("feat/beta", "beta.txt", "beta\n");
    compose(&lab, &[p.as_str(), "feat/beta"], |work| {
        std::fs::remove_file(work.join("fix-one.txt")).expect("remove fix-one.txt");
    });
    publish(&lab);
    let before_next = entries(&home).len();
    let next = knives_release(&lab, &home, &["cut"]);
    let next_out = both(&next);

    // Then: refused for `fix-one.txt`, and writes nothing.
    assert_eq!(next.status.code(), Some(3), "{next_out}");
    assert!(next_out.contains("fix-one.txt"), "{next_out}");
    assert_eq!(entries(&home).len(), before_next, "{next_out}");

    // And: a release of plain commits recorded after a cut that descends
    // from it leaves that later cut as the newest cut.
    plain_commits_recorded_after_a_descendant_cut_keeps_descendant_newest();
}

/// W0, a cut of `feat/alpha`, pushed; then D, a direct child of W0 (one
/// parent, W0) adding `fix.txt` and published at `integration@origin`.
/// Returns the lab, its home, W0 and D.
fn direct_child_on_the_first_cut() -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w0 = publish(&lab);
    let child = commit_files(&lab, "integration", w0.as_str(), &[("fix.txt", "fix\n")]);
    assert_eq!(publish(&lab), child, "fixture: child is published");
    (lab, home, w0, child)
}

#[test]
fn a_tagged_direct_child_of_a_recorded_write_is_a_cut_and_an_untagged_one_stays_adopts() {
    // Given: a tagged commit of one parent on W0, published at
    // `integration@origin`.
    let (lab, home, w0, tagged_child) = direct_child_on_the_first_cut();
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", tagged_child.as_str()]);
    let before = entries(&home).len();

    // When: `cut --at` runs on the tagged child.
    let cut = knives_release(&lab, &home, &["cut", "--at", tagged_child.as_str()]);
    let out = both(&cut);

    // Then: recorded as one cut event at the child, with W0 its carrier.
    assert_ne!(cut.status.code(), Some(3), "{out}");
    assert_eq!(entries(&home).len(), before + 1, "{out}");
    let event = newest_event(&home);
    assert!(event.text.starts_with("cut integration as "), "{event:?}");
    assert_eq!(
        event.evidence.first(),
        Some(&tagged_child.as_str().to_owned()),
        "{event:?}"
    );
    assert!(records_carrier(&event, &w0), "{event:?}");

    // Given: the same one-parent commit on W0 with no tag and no
    // `record: published` note.
    let (untagged_lab, untagged_home, untagged_w0, untagged_child) =
        direct_child_on_the_first_cut();
    let before_untagged = entries(&untagged_home).len();

    // When: `cut --at` runs on the untagged child.
    let refused = knives_release(
        &untagged_lab,
        &untagged_home,
        &["cut", "--at", untagged_child.as_str()],
    );
    let refused_out = both(&refused);

    // Then: refused as today — every parent of `integration` is an earlier
    // write, pointing to `adopt` — and writes nothing.
    assert_eq!(refused.status.code(), Some(3), "{refused_out}");
    assert!(
        refused_out.contains(&format!(
            "every parent of integration is an earlier write, and the publish remote holds {}, \
             which is never rewritten: make a new release commit on {} and {}'s members, which \
             takes {}'s tree",
            untagged_w0.short(),
            untagged_child.short(),
            untagged_w0.short(),
            untagged_child.short()
        )) && refused_out.contains("then adopt"),
        "{refused_out}"
    );
    assert_eq!(
        entries(&untagged_home).len(),
        before_untagged,
        "{refused_out}"
    );

    // When: the remedy is followed (a new release commit on the child and
    // W0's members taking the child's tree) and `adopt` records it.
    let alpha = commit_at(&untagged_lab, "feat/alpha");
    let made_again = compose(
        &untagged_lab,
        &[untagged_child.as_str(), alpha.as_str()],
        |_| {},
    );
    let adopted = knives_release(
        &untagged_lab,
        &untagged_home,
        &["adopt", "integration", "--why", "hand fix on W0"],
    );
    let adopt_out = both(&adopted);

    // Then: `adopt` records it as an edit event at the new commit, or at the
    // copy whose parent lines it wrote again (the same change).
    assert!(adopted.status.success(), "{adopt_out}");
    assert_eq!(
        entries(&untagged_home).len(),
        before_untagged + 1,
        "{adopt_out}"
    );
    let adopt_event = newest_event(&untagged_home);
    assert!(
        adopt_event.text.starts_with("edited integration as "),
        "{adopt_event:?}"
    );
    let work = knives::jj::Repo::open(untagged_lab.work_path()).expect("open work repo");
    let recorded = adopt_event.evidence.first().expect("the adopt's commit");
    assert_eq!(
        work.change_id_of(recorded)
            .expect("change id of the recorded commit"),
        work.change_id_of(made_again.as_str())
            .expect("change id of the composed commit"),
        "{adopt_event:?}"
    );
}

#[test]
fn a_direct_child_only_a_published_note_names_is_a_cut() {
    // Given: a direct child of W0 (one parent, W0) published at
    // `integration@origin`, with no tag, named only by a `record: published`
    // note in the ledger.
    let (lab, home, w0, child) = direct_child_on_the_first_cut();
    let noted = lab::knives(
        &lab,
        &home,
        &[
            "notch",
            "integration",
            "-m",
            "record: published as v1.0.0",
            "--evidence",
            child.as_str(),
            "--repo",
            "demo",
        ],
    );
    assert!(noted.status.success(), "fixture: {}", both(&noted));
    let before = entries(&home).len();

    // When: `cut --at` runs on the noted child.
    let cut = knives_release(&lab, &home, &["cut", "--at", child.as_str()]);
    let out = both(&cut);

    // Then: recorded as one cut event at the child, with W0 its carrier.
    assert_ne!(cut.status.code(), Some(3), "{out}");
    assert_eq!(entries(&home).len(), before + 1, "{out}");
    let event = newest_event(&home);
    assert!(event.text.starts_with("cut integration as "), "{event:?}");
    assert_eq!(
        event.evidence.first(),
        Some(&child.as_str().to_owned()),
        "{event:?}"
    );
    assert!(records_carrier(&event, &w0), "{event:?}");
}

#[test]
fn a_tagged_tip_of_plain_commits_above_an_unrecorded_merge_is_refused_until_the_merge_is_recorded()
{
    // Given: W0, a cut of `feat/alpha`, pushed; M, a published merge of W0
    // and `feat/beta` that no event records; then two commits of one parent
    // each on M, published at `integration@origin` and tagged at the tip.
    let (lab, home, merge) = unrecorded_release_over_the_first_cut();
    commit_files(&lab, "fix/one", merge.as_str(), &[("fix-one.txt", "one\n")]);
    let tip = commit_files(&lab, "fix/two", "fix/one", &[("fix-two.txt", "two\n")]);
    lab.jj_work(["bookmark", "delete", "fix/one"]);
    lab.jj_work(["bookmark", "delete", "fix/two"]);
    lab.jj_work(["bookmark", "set", "integration", "-r", tip.as_str()]);
    assert_eq!(publish(&lab), tip, "fixture: tip is published");
    lab.jj_work(["tag", "set", "v1.0.0-int.2", "-r", tip.as_str()]);
    let before = entries(&home).len();

    // When: `cut --at <tip>` runs while the merge is unrecorded.
    let refused = knives_release(&lab, &home, &["cut", "--at", tip.as_str()]);
    let refused_out = both(&refused);

    // Then: refused, names the merge and `knives release cut --at <merge>`,
    // and writes nothing.
    assert_eq!(refused.status.code(), Some(3), "{refused_out}");
    assert!(
        refused_out.contains(&format!("knives release cut --at {}", merge.short())),
        "{refused_out}"
    );
    assert_eq!(entries(&home).len(), before, "{refused_out}");

    // When: `cut --at <merge>` records the merge, then `cut --at <tip>` runs.
    let at_merge = knives_release(&lab, &home, &["cut", "--at", merge.as_str()]);
    let merge_out = both(&at_merge);
    assert_ne!(at_merge.status.code(), Some(3), "{merge_out}");
    assert_eq!(entries(&home).len(), before + 1, "{merge_out}");
    let at_tip = knives_release(&lab, &home, &["cut", "--at", tip.as_str()]);
    let tip_out = both(&at_tip);

    // Then: the tip is recorded as one cut event at `tip`, with the merge
    // its carrier.
    assert_ne!(at_tip.status.code(), Some(3), "{tip_out}");
    assert_eq!(entries(&home).len(), before + 2, "{tip_out}");
    let tip_event = newest_event(&home);
    assert!(
        tip_event.text.starts_with("cut integration as "),
        "{tip_event:?}"
    );
    assert_eq!(
        tip_event.evidence.first(),
        Some(&tip.as_str().to_owned()),
        "{tip_event:?}"
    );
    assert!(records_carrier(&tip_event, &merge), "{tip_event:?}");
}

// ---------------------------------------------------------------------------
// A drop that a recorded write made, read from the ledger's writes
// ---------------------------------------------------------------------------

/// Whether `event`'s text names `commit` among the members it records as
/// dropped (`dropped: …` or `dropped from …: …`).
fn records_dropped(event: &knives::ledger::Entry, commit: &CommitId) -> bool {
    event
        .text
        .split("; ")
        .any(|part| part.starts_with("dropped") && part.contains(commit.short()))
}

/// Whether `event`'s text records a line of `commit` as lost (`lost: …`).
fn records_lost(event: &knives::ledger::Entry, commit: &CommitId) -> bool {
    event
        .text
        .split("; ")
        .any(|part| part.starts_with("lost: ") && part.contains(commit.short()))
}

/// Whether `output`, a cut, went ahead: knives exits 0, or 1 for findings of
/// the plan around it. A refusal exits 3, and an argument knives does not
/// take (`--allow-loss` where `src/` has none) exits 2.
fn went_ahead(output: &std::process::Output) -> bool {
    matches!(output.status.code(), Some(0 | 1))
}

/// C, a cut of `feat/m` (`m one`, `m two`) and `feat/n`, pushed; then in the
/// work checkout `include feat/x` (E1, which lists M, N and X), `drop
/// feat/m` (E2, which lists N and X) and, where `drop_x`, `drop feat/x` (E3,
/// which lists N); then releases.md's fast-forward recipe and its adopt (A),
/// pushed. No remote holds E1 or E2: edits are never pushed. Where `drop_x`,
/// A does not merge `feat/x`, so the push does not send its commit either.
/// Returns the lab, its home, [E1, A] and [M, X].
fn member_dropped_by_an_edit(
    drop_x: bool,
) -> (Lab, tempfile::TempDir, [CommitId; 2], [CommitId; 2]) {
    let lab = Lab::new();
    lab.branch("feat/m", "m.txt", "m one\nm two\n");
    lab.branch("feat/n", "n.txt", "n\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    publish(&lab);
    lab.branch("feat/x", "x.txt", "x\n");
    let included = knives_release(&lab, &home, &["include", "feat/x"]);
    assert!(included.status.success(), "fixture: {}", both(&included));
    let e1 = commit_at(&lab, "integration");
    let dropped: &[&str] = if drop_x {
        &["feat/m", "feat/x"]
    } else {
        &["feat/m"]
    };
    for &branch in dropped {
        let edit = knives_release(&lab, &home, &["drop", branch, "--why", "withdrawn"]);
        assert!(
            edit.status.success(),
            "fixture: drop {branch}: {}",
            both(&edit)
        );
    }
    let a = recipe_publish(&lab, &home);
    let members = [commit_at(&lab, "feat/m"), commit_at(&lab, "feat/x")];
    (lab, home, [e1, a], members)
}

#[test]
fn a_member_a_recorded_edit_dropped_is_a_drop_in_a_clone_that_lacks_the_listing_edit() {
    // Given: [`member_dropped_by_an_edit`] with `feat/x` kept, so A's
    // parents are `feat/n`, `feat/x` and C; and a second clone, which holds
    // A and so every remaining parent's commit, and neither E1, the newest
    // write that lists `feat/m`, nor E2, the edit that dropped it.
    let (lab, home, [e1, a], [m, x]) = member_dropped_by_an_edit(false);
    let clone = fresh_clone(&lab, "without-the-edits");
    let clone_repo = knives::jj::Repo::open(&clone).expect("open second clone");
    assert!(
        clone_repo.resolve_commit(e1.as_str()).is_err()
            && clone_repo.resolve_commit(x.as_str()).is_ok(),
        "fixture: the second clone holds `feat/x`'s commit and not E1"
    );
    let before = entries(&home).len();

    // When: a plain cut runs in the second clone.
    let refused = release_in(&lab, &home, &clone, &["cut"]);
    let out = both(&refused);

    // Then: refused, never as unread for want of E1, and naming `feat/m` a
    // drop that `--allow-drop` states; nothing is written.
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(!out.contains(&format!("fetch {}", e1.short())), "{out}");
    assert!(
        out.contains(&format!("--allow-drop {}", m.short())),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");

    // When: the cut with `--allow-drop <feat/m>` in the second clone.
    let recorded = release_in(&lab, &home, &clone, &["cut", "--allow-drop", m.short()]);
    let out = both(&recorded);

    // Then: A is recorded, naming `feat/m` dropped.
    assert_ne!(recorded.status.code(), Some(3), "{out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&a.as_str().to_owned()),
        "{out}"
    );
    assert!(records_dropped(&event, &m), "{event:?}");
}

#[test]
fn a_drop_the_clone_cannot_prove_is_refused_naming_the_fetch() {
    // Given: [`member_dropped_by_an_edit`] with `feat/x` dropped too, so A's
    // parents are `feat/n` and C, the carrier, and A does not reach
    // `feat/x`; a second clone, which fetches A and C; then `feat/x` pushed,
    // which that clone does not fetch. `feat/x`'s commit is a remaining
    // recorded parent of E2, the edit that dropped `feat/m`: its history is
    // what proves that drop.
    let (lab, home, [_e1, a], [m, x]) = member_dropped_by_an_edit(true);
    let clone = fresh_clone(&lab, "without-feat-x");
    lab.push_branch("feat/x");
    let holds = |commit: &CommitId| {
        knives::jj::Repo::open(&clone)
            .expect("open second clone")
            .resolve_commit(commit.as_str())
            .is_ok()
    };
    assert!(
        holds(&a) && !holds(&x),
        "fixture: the second clone holds A and not `feat/x`'s commit"
    );
    let before = entries(&home).len();
    let stated = ["cut", "--allow-drop", m.short()];

    // When: the cut with `--allow-drop <feat/m>` runs in the second clone.
    let refused = release_in(&lab, &home, &clone, &stated);
    let out = both(&refused);

    // Then: nothing proves the drop, and `--allow-drop` does not waive
    // that: refused, naming the fetch of `feat/x`'s commit; nothing is
    // written.
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("fetch") && out.contains(x.short()), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");

    // When: the second clone fetches `feat/x`, and the same cut runs again.
    lab.jj_at(&clone, ["git", "fetch", "--all-remotes"]);
    assert!(holds(&x), "fixture: the second clone fetched `feat/x`");
    let recorded = release_in(&lab, &home, &clone, &stated);
    let out = both(&recorded);

    // Then: A is recorded, naming `feat/m` dropped.
    assert_ne!(recorded.status.code(), Some(3), "{out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&a.as_str().to_owned()),
        "{out}"
    );
    assert!(records_dropped(&event, &m), "{event:?}");
}

#[test]
fn a_member_dropped_before_a_fast_forward_is_a_drop_not_a_loss() {
    // Given: W0, a cut of `feat/alpha` and `feat/beta`, pushed; `drop
    // feat/beta`, an edit; then releases.md's fast-forward recipe, which
    // gives A1 the parents `feat/alpha` and W0, the carrier, whose history
    // holds `feat/beta`; adopted and pushed.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (alpha, beta) = (commit_at(&lab, "feat/alpha"), commit_at(&lab, "feat/beta"));
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w0 = publish(&lab);
    let dropped = knives_release(&lab, &home, &["drop", "feat/beta", "--why", "withdrawn"]);
    assert!(dropped.status.success(), "fixture: {}", both(&dropped));
    let a1 = recipe_publish(&lab, &home);
    assert_eq!(
        release_parents(&lab, "integration"),
        [alpha, w0],
        "fixture: A1's parents are `feat/alpha` and W0"
    );
    let before = entries(&home).len();

    // When: a plain cut runs.
    let refused = knives_release(&lab, &home, &["cut"]);
    let out = both(&refused);

    // Then: refused, naming `feat/beta` a drop that `--allow-drop` states,
    // never a member whose lines A1 lost; nothing is written.
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(!out.contains("--allow-loss"), "{out}");
    assert!(
        out.contains(&format!("--allow-drop {}", beta.short())),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");

    // When: the cut with `--allow-drop <feat/beta>`.
    let recorded = knives_release(&lab, &home, &["cut", "--allow-drop", beta.short()]);
    let out = both(&recorded);

    // Then: A1 is recorded, naming `feat/beta` dropped and no line of it
    // lost.
    assert_ne!(recorded.status.code(), Some(3), "{out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&a1.as_str().to_owned()),
        "{out}"
    );
    assert!(records_dropped(&event, &beta), "{event:?}");
    assert!(!records_lost(&event, &beta), "{event:?}");
}

// A row of a true loss runs the cut with `--allow-loss` after the refusals
// before it, and asserts that record first: the loss is what the row holds,
// and a `src/` that has no `--allow-loss` fails there, exiting 2 for the
// flag. Each refusal's output and the ledger's length after it are asserted
// next.

#[test]
fn a_member_dropped_included_again_and_short_of_a_line_is_a_loss() {
    // Given: C, a cut of `feat/m` (`m one`, `m two`) and `feat/n`, pushed;
    // `drop feat/m`, then `include feat/m`, which lists it again, pushed;
    // then P, published by hand as a merge of that edit and `feat/z`
    // without `m two`.
    let lab = Lab::new();
    lab.branch("feat/m", "m.txt", "m one\nm two\n");
    lab.branch("feat/n", "n.txt", "n\n");
    let m = commit_at(&lab, "feat/m");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    publish(&lab);
    for args in [
        &["drop", "feat/m", "--why", "withdrawn"][..],
        &["include", "feat/m"][..],
    ] {
        let edit = knives_release(&lab, &home, args);
        assert!(edit.status.success(), "fixture: {args:?}: {}", both(&edit));
    }
    let included = publish(&lab);
    lab.branch("feat/z", "z.txt", "z\n");
    let p = compose(&lab, &[included.as_str(), "feat/z"], |work| {
        std::fs::write(work.join("m.txt"), "m one\n").expect("write m.txt");
    });
    publish(&lab);
    let before = entries(&home).len();

    // When: the cut with `--allow-drop <feat/m>`, then the cut with
    // `--allow-loss <reason>`.
    let stated = knives_release(&lab, &home, &["cut", "--allow-drop", m.short()]);
    let after_stated = entries(&home).len();
    let reason = "review: m two is withdrawn";
    let recorded = knives_release(&lab, &home, &["cut", "--allow-loss", reason]);
    let (stated_out, out) = (both(&stated), both(&recorded));

    // Then: `--allow-loss` records P, with `m.txt:2` lost for `feat/m` and
    // its reason; `feat/m` stays a member, and nothing names it dropped.
    assert!(
        went_ahead(&recorded),
        "{out}\nthe cut with --allow-drop: {stated_out}"
    );
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&p.as_str().to_owned()),
        "{out}"
    );
    assert!(records_lost(&event, &m), "{event:?}");
    assert!(event.text.contains("m.txt:2"), "{event:?}");
    assert!(
        event.text.contains(&format!("; why lost: {reason}")),
        "{event:?}"
    );
    assert!(!records_dropped(&event, &m), "{event:?}");
    assert!(records_member(&event, &m), "{event:?}");

    // And: the cut with `--allow-drop <feat/m>` was refused for `m two`,
    // naming `--allow-loss`, and wrote nothing.
    assert_eq!(stated.status.code(), Some(3), "{stated_out}");
    assert!(
        stated_out.contains("m two") && stated_out.contains("--allow-loss"),
        "{stated_out}"
    );
    assert_eq!(after_stated, before, "{stated_out}");
}

#[test]
fn a_removed_parent_a_remaining_member_carries_is_no_drop() {
    // Given: C, a cut of `feat/n`, `feat/r` (`r one`, `r two`) and
    // `feat/s`, a commit on `feat/r`, pushed; `drop feat/r`, an edit that
    // removes R from the parent list while `feat/s`, a remaining member,
    // holds R in its history, pushed; then P, published by hand as a merge
    // of that edit and `feat/z` without `r two`.
    let lab = Lab::new();
    lab.branch("feat/n", "n.txt", "n\n");
    lab.branch("feat/r", "r.txt", "r one\nr two\n");
    let r = commit_at(&lab, "feat/r");
    let s = commit_files(&lab, "feat/s", "feat/r", &[("s.txt", "s\n")]);
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let parents = release_parents(&lab, "integration");
    assert!(
        parents.contains(&r) && parents.contains(&s),
        "fixture: C lists R and S: {parents:?}"
    );
    publish(&lab);
    let dropped = knives_release(&lab, &home, &["drop", "feat/r", "--why", "feat/s holds it"]);
    assert!(dropped.status.success(), "fixture: {}", both(&dropped));
    let edit = publish(&lab);
    lab.branch("feat/z", "z.txt", "z\n");
    let p = compose(&lab, &[edit.as_str(), "feat/z"], |work| {
        std::fs::write(work.join("r.txt"), "r one\n").expect("write r.txt");
    });
    publish(&lab);
    let before = entries(&home).len();

    // When: a plain cut, then the cut with `--allow-loss <reason>`.
    let refused = knives_release(&lab, &home, &["cut"]);
    let after_refused = entries(&home).len();
    let reason = "review: r two is withdrawn";
    let recorded = knives_release(&lab, &home, &["cut", "--allow-loss", reason]);
    let (refused_out, out) = (both(&refused), both(&recorded));

    // Then: `--allow-loss` records P, with `r.txt:2` lost for R and its
    // reason, and nothing names R dropped.
    assert!(went_ahead(&recorded), "{out}\nthe plain cut: {refused_out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&p.as_str().to_owned()),
        "{out}"
    );
    assert!(records_lost(&event, &r), "{event:?}");
    assert!(event.text.contains("r.txt:2"), "{event:?}");
    assert!(
        event.text.contains(&format!("; why lost: {reason}")),
        "{event:?}"
    );
    assert!(!records_dropped(&event, &r), "{event:?}");

    // And: the plain cut was refused for `r two`, naming `--allow-loss` and
    // never `--allow-drop` for R, and wrote nothing.
    assert_eq!(refused.status.code(), Some(3), "{refused_out}");
    assert!(
        refused_out.contains("r two") && refused_out.contains("--allow-loss"),
        "{refused_out}"
    );
    assert!(
        !refused_out.contains(&format!("--allow-drop {}", r.short())),
        "{refused_out}"
    );
    assert_eq!(after_refused, before, "{refused_out}");
}

#[test]
fn a_drop_after_an_at_record_leaves_that_record_as_it_is() {
    // Given: W0, a cut of `feat/m` (`m one`, `m two`) and `feat/n`, pushed;
    // P, published by hand as a merge of W0 and `feat/z` without `m two`,
    // tagged and not recorded; then A, P's fast-forward that drops `feat/m`
    // (`feat/n`, `feat/z` and P, its tree without `m.txt`), published and
    // recorded as an adopt event over P, where knives refuses to write over
    // a release that no event records.
    let lab = Lab::new();
    lab.branch("feat/m", "m.txt", "m one\nm two\n");
    lab.branch("feat/n", "n.txt", "n\n");
    let m = commit_at(&lab, "feat/m");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w0 = publish(&lab);
    lab.branch("feat/z", "z.txt", "z\n");
    let p = compose(&lab, &[w0.as_str(), "feat/z"], |work| {
        std::fs::write(work.join("m.txt"), "m one\n").expect("write m.txt");
    });
    publish(&lab);
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", p.as_str()]);
    let a = compose(&lab, &["feat/n", "feat/z", p.as_str()], |work| {
        std::fs::remove_file(work.join("m.txt")).expect("remove m.txt");
    });
    let members = [
        ("feat/n", commit_at(&lab, "feat/n")),
        ("feat/z", commit_at(&lab, "feat/z")),
    ];
    append_adopt_event(&lab, &home, (&a, ("cut", &w0)), (&members, &p));
    assert_eq!(publish(&lab), a, "fixture: A is published");
    let before = entries(&home).len();

    // When: `cut --at P` with `--allow-drop <feat/m>`, then with
    // `--allow-loss <reason>`.
    let stated = knives_release(
        &lab,
        &home,
        &["cut", "--at", p.as_str(), "--allow-drop", m.short()],
    );
    let after_stated = entries(&home).len();
    let reason = "review: m two left out of P";
    let recorded = knives_release(
        &lab,
        &home,
        &["cut", "--at", p.as_str(), "--allow-loss", reason],
    );
    let (stated_out, out) = (both(&stated), both(&recorded));

    // Then: the record judges `feat/m` as of P: `--allow-loss` records P with
    // `m.txt:2` lost for `feat/m` and its reason, `feat/m` among its
    // members, and nothing names it dropped.
    assert!(
        went_ahead(&recorded),
        "{out}\nthe cut with --allow-drop: {stated_out}"
    );
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&p.as_str().to_owned()),
        "{out}"
    );
    assert!(records_lost(&event, &m), "{event:?}");
    assert!(event.text.contains("m.txt:2"), "{event:?}");
    assert!(
        event.text.contains(&format!("; why lost: {reason}")),
        "{event:?}"
    );
    assert!(!records_dropped(&event, &m), "{event:?}");
    assert!(records_member(&event, &m), "{event:?}");

    // And: `--allow-drop <feat/m>` could not record the line P lacks: that
    // cut was refused for `m two`, naming `--allow-loss`, and wrote nothing.
    assert_eq!(stated.status.code(), Some(3), "{stated_out}");
    assert!(
        stated_out.contains("m two") && stated_out.contains("--allow-loss"),
        "{stated_out}"
    );
    assert_eq!(after_stated, before, "{stated_out}");
}

// ---------------------------------------------------------------------------
// A released commit whose every parent is a recorded write
// ---------------------------------------------------------------------------

#[test]
fn a_released_merge_of_recorded_writes_gets_mains_no_match_refusal() {
    // Given: W1, a cut of `feat/alpha`, pushed; E1, `include feat/beta`, an
    // edit beside it; then T, published by hand as a merge of W1 and E1, and
    // tagged: a released merge whose every parent is a recorded write.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w1 = publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let included = knives_release(&lab, &home, &["include", "feat/beta"]);
    assert!(included.status.success(), "fixture: {}", both(&included));
    let e1 = commit_at(&lab, "integration");
    let t = compose(&lab, &[w1.as_str(), e1.as_str()], |_| {});
    assert_eq!(publish(&lab), t, "fixture: T is published");
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", t.as_str()]);
    let before = entries(&home).len();

    // When: `adopt integration` runs over T.
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "a merge of two writes"],
    );
    let out = both(&adopted);

    // Then: `main`'s answer, the refusal of a release whose members match
    // no recorded write, as `main` prints it; never a refusal that sends
    // the person to `knives release cut --at`; nothing is written.
    assert_eq!(adopted.status.code(), Some(3), "{out}");
    assert!(!out.contains("knives release cut --at"), "{out}");
    let (w1, t) = (w1.short(), t.short());
    let refusal = format!(
        "demo: every parent of integration is an earlier write, and the publish remote holds \
         {w1}, which is never rewritten: make a new release commit on {t} and {w1}'s members, \
         which takes {t}'s tree (`jj new {t} 'parents({w1})' -m 'integration, made again on \
         {t}'`), move integration onto it (`jj bookmark set integration -r @`), then step off \
         it (`jj new 'trunk()'`), then adopt"
    );
    assert!(out.contains(&refusal), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

// ---------------------------------------------------------------------------
// A recorded release of plain commits that changes no file
// ---------------------------------------------------------------------------

#[test]
fn an_edit_over_a_recorded_release_of_plain_commits_that_changes_no_file_reads_it_as_the_carrier() {
    // Given: W0, a cut of `feat/alpha`, pushed; P, published by hand as two
    // commits of one parent each on W0, `c1`, which adds `fix-one.txt`, and
    // its revert, the head of `fix/revert`, and tagged: a release of plain
    // commits whose change over W0 is empty; P recorded with `cut --at P`;
    // then `feat/x`.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w0 = publish(&lab);
    let c1 = commit_files(&lab, "fix/one", w0.as_str(), &[("fix-one.txt", "one\n")]);
    lab.jj_work(["new", "-r", c1.as_str(), "-m", "revert fix/one"]);
    std::fs::remove_file(lab.work_path().join("fix-one.txt")).expect("revert fix-one.txt");
    lab.jj_work(["bookmark", "create", "fix/revert", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    lab.jj_work(["bookmark", "delete", "fix/one"]);
    let p = commit_at(&lab, "fix/revert");
    lab.jj_work(["bookmark", "set", "integration", "-r", p.as_str()]);
    assert_eq!(publish(&lab), p, "fixture: P is the published commit");
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", p.as_str()]);
    let at_p = knives_release(&lab, &home, &["cut", "--at", p.as_str()]);
    assert!(
        at_p.status.code() != Some(3) && records_carrier(&newest_event(&home), &w0),
        "fixture: `cut --at P` records P on W0: {}",
        both(&at_p)
    );
    lab.branch("feat/x", "x.txt", "x\n");
    let x = commit_at(&lab, "feat/x");

    // When: `include feat/x` runs over P.
    let include = knives_release(&lab, &home, &["include", "feat/x"]);
    let out = both(&include);

    // Then: it is written on P, read as the carrier, and `feat/x`; no line
    // names `c1`, the edit records no plain commit as a member, and the new
    // commit keeps the revert's change and W0's member.
    assert!(include.status.success(), "{out}");
    assert_eq!(
        release_parents(&lab, "integration"),
        [p.clone(), x],
        "{out}"
    );
    assert!(!out.contains(c1.short()), "{out}");
    let edit = newest_event(&home);
    assert!(records_carrier(&edit, &p), "{edit:?}");
    assert!(!records_member(&edit, &c1), "{edit:?}");
    assert!(!has_file(&lab, "integration", "fix-one.txt"), "{out}");
    assert!(has_file(&lab, "integration", "alpha.txt"), "{out}");
}

// ---------------------------------------------------------------------------
// A drop at the record of a missed release, and a member brought back
// ---------------------------------------------------------------------------

#[test]
fn a_drop_before_the_recipe_stays_a_drop_at_the_record_of_a_missed_release_on_the_adopt() {
    // Given: W0, a cut of `feat/alpha` and `feat/beta`, pushed; E, `drop
    // feat/beta`, an edit; then releases.md's fast-forward recipe, which
    // gives A1 the parents `feat/alpha` and W0, the carrier, whose history
    // holds `feat/beta`, adopted and pushed; P, published by hand as a merge
    // of A1 and `feat/gamma`, tagged and not recorded, whose history does
    // not hold E; then A2, P's fast-forward with `feat/delta`, published and
    // recorded as an adopt event over P, where knives refuses to write over
    // a release that no event records.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (alpha, beta) = (commit_at(&lab, "feat/alpha"), commit_at(&lab, "feat/beta"));
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w0 = publish(&lab);
    let dropped = knives_release(&lab, &home, &["drop", "feat/beta", "--why", "withdrawn"]);
    assert!(dropped.status.success(), "fixture: {}", both(&dropped));
    let e = commit_at(&lab, "integration");
    let a1 = recipe_publish(&lab, &home);
    assert_eq!(
        release_parents(&lab, "integration"),
        [alpha.clone(), w0],
        "fixture: A1's parents are `feat/alpha` and W0"
    );
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let p = compose(&lab, &[a1.as_str(), "feat/gamma"], |_| {});
    assert_eq!(publish(&lab), p, "fixture: P is published");
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", p.as_str()]);
    let in_history = knives::jj::Repo::open(lab.work_path())
        .expect("open work checkout")
        .is_ancestor(&e, &p);
    assert!(
        matches!(in_history, Ok(false)),
        "fixture: P's history does not hold E, the edit that dropped `feat/beta`: {in_history:?}"
    );
    lab.branch("feat/delta", "delta.txt", "delta\n");
    let a2 = compose(
        &lab,
        &["feat/alpha", "feat/gamma", "feat/delta", p.as_str()],
        |_| {},
    );
    let members = [
        ("feat/alpha", alpha),
        ("feat/gamma", commit_at(&lab, "feat/gamma")),
        ("feat/delta", commit_at(&lab, "feat/delta")),
    ];
    append_adopt_event(&lab, &home, (&a2, ("edit", &a1)), (&members, &p));
    assert_eq!(publish(&lab), a2, "fixture: A2 is published");

    // When: `cut --at P` with `--allow-drop <feat/beta>`.
    let recorded = knives_release(
        &lab,
        &home,
        &["cut", "--at", p.as_str(), "--allow-drop", beta.short()],
    );
    let out = both(&recorded);

    // Then: P is recorded, naming `feat/beta` dropped, as E, a write
    // recorded before P, removed it, and no line of it lost, though the
    // history of W0, a carrier, holds it.
    assert!(went_ahead(&recorded), "{out}");
    let event = newest_event(&home);
    assert!(event.text.starts_with("cut integration as"), "{event:?}");
    assert_eq!(
        event.evidence.first(),
        Some(&p.as_str().to_owned()),
        "{out}"
    );
    assert!(records_dropped(&event, &beta), "{event:?}");
    assert!(!records_lost(&event, &beta), "{event:?}");
}

/// `alpha.txt` on the trunk of
/// [`member_brought_back_by_a_branch_built_on_it`].
const ALPHA_TRUNK: &str = "top\nmiddle\nbottom\n";
/// `alpha.txt` of `feat/alpha` there: its own lines are `alpha one`, line
/// 2, and `alpha two`, line 4. A line of the trunk stands between them, so
/// a write that takes one of them out merges with a write that takes out
/// both.
const ALPHA_BOTH: &str = "top\nalpha one\nmiddle\nalpha two\nbottom\n";
/// `alpha.txt` there without `alpha two`.
const ALPHA_ONE: &str = "top\nalpha one\nmiddle\nbottom\n";

/// A trunk whose `alpha.txt` is [`ALPHA_TRUNK`]; W1, a cut of `feat/alpha`,
/// whose `alpha.txt` is [`ALPHA_BOTH`], and `feat/beta`, pushed; A, W1 with
/// `alpha two` taken out by hand ([`ALPHA_ONE`]), adopted and pushed, which
/// still lists `feat/alpha` as a member parent; E1, `drop feat/alpha`, whose
/// one parent is `feat/beta`; then E2, `include feat/alpha-next`, a commit
/// on `feat/alpha` that adds `next.txt` and leaves `alpha.txt` without
/// `alpha two`, and, where `without_alpha_one`, without `alpha one` too,
/// pushed: a member parent of E2 whose history holds `feat/alpha`. Returns
/// the lab, its home, E2 and `feat/alpha`.
fn member_brought_back_by_a_branch_built_on_it(
    without_alpha_one: bool,
) -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let lab = lab::trunk_with(&[("alpha.txt", ALPHA_TRUNK)]);
    lab.branch("feat/alpha", "alpha.txt", ALPHA_BOTH);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (alpha, beta) = (commit_at(&lab, "feat/alpha"), commit_at(&lab, "feat/beta"));
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    publish(&lab);
    lab::edit_by_hand(&lab, "integration", &[("alpha.txt", ALPHA_ONE)]);
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "retired by hand"],
    );
    assert!(
        matches!(adopted.status.code(), Some(0 | 1)),
        "fixture: adopt: {}",
        both(&adopted)
    );
    publish(&lab);
    let adopt = newest_event(&home);
    assert!(
        adopt.text.contains("adopted: ") && records_member(&adopt, &alpha),
        "fixture: A, an adopt, lists `feat/alpha` as a member parent: {adopt:?}"
    );
    assert_eq!(
        lab::file_at_revision(&lab, "integration", "alpha.txt"),
        ALPHA_ONE,
        "fixture: A lacks `alpha two`"
    );
    let dropped = knives_release(&lab, &home, &["drop", "feat/alpha", "--why", "withdrawn"]);
    assert!(
        matches!(dropped.status.code(), Some(0 | 1)),
        "fixture: drop feat/alpha: {}",
        both(&dropped)
    );
    assert_eq!(
        release_parents(&lab, "integration"),
        std::slice::from_ref(&beta),
        "fixture: E1's one parent is `feat/beta`"
    );
    let alpha_txt = if without_alpha_one {
        ALPHA_TRUNK
    } else {
        ALPHA_ONE
    };
    let next = commit_files(
        &lab,
        "feat/alpha-next",
        "feat/alpha",
        &[("alpha.txt", alpha_txt), ("next.txt", "next\n")],
    );
    let included = knives_release(&lab, &home, &["include", "feat/alpha-next"]);
    assert!(
        matches!(included.status.code(), Some(0 | 1)),
        "fixture: include feat/alpha-next: {}",
        both(&included)
    );
    assert_eq!(
        release_parents(&lab, "integration"),
        [beta, next],
        "fixture: E2's parents are `feat/beta` and `feat/alpha-next`"
    );
    assert_eq!(
        lab::file_at_revision(&lab, "integration", "alpha.txt"),
        alpha_txt,
        "fixture: E2's `alpha.txt` is `feat/alpha-next`'s"
    );
    let e2 = publish(&lab);
    (lab, home, e2, alpha)
}

#[test]
fn a_member_brought_back_by_a_branch_built_on_it_is_read_again_line_by_line() {
    // Given: [`member_brought_back_by_a_branch_built_on_it`] where
    // `feat/alpha-next` lacks only `alpha two`, a line that A, the newest
    // recorded write that lists `feat/alpha`, already lacked.
    let (lab, home, e2, alpha) = member_brought_back_by_a_branch_built_on_it(false);

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: E2 is recorded. It includes `feat/alpha` again, in the history
    // of `feat/alpha-next`, so E1's removal is no drop, and it lost no line
    // that A held: `feat/alpha` stays a member, named neither dropped nor
    // lost.
    assert!(went_ahead(&cut), "{out}");
    let event = newest_event(&home);
    assert!(event.text.starts_with("cut integration as"), "{event:?}");
    assert_eq!(
        event.evidence.first(),
        Some(&e2.as_str().to_owned()),
        "{out}"
    );
    assert!(records_member(&event, &alpha), "{event:?}");
    assert!(!records_dropped(&event, &alpha), "{event:?}");
    assert!(!records_lost(&event, &alpha), "{event:?}");

    // Given: the same fixture where `feat/alpha-next` also lacks `alpha
    // one`, a line that A held.
    let (lab, home, e2, alpha) = member_brought_back_by_a_branch_built_on_it(true);
    let before = entries(&home).len();

    // When: the cut with `--allow-drop <feat/alpha>`, then the cut with
    // `--allow-loss <reason>`.
    let stated = knives_release(&lab, &home, &["cut", "--allow-drop", alpha.short()]);
    let after_stated = entries(&home).len();
    let reason = "review: the first line is withdrawn";
    let recorded = knives_release(&lab, &home, &["cut", "--allow-loss", reason]);
    let (stated_out, out) = (both(&stated), both(&recorded));

    // Then: `--allow-loss` records E2, with `alpha one`, `alpha.txt:2`, lost
    // for `feat/alpha` and its reason, and no line of `alpha two`,
    // `alpha.txt:4`, which A already lacked; `feat/alpha` stays a member,
    // and nothing names it dropped.
    assert!(
        went_ahead(&recorded),
        "{out}\nthe cut with --allow-drop: {stated_out}"
    );
    let event = newest_event(&home);
    assert!(event.text.starts_with("cut integration as"), "{event:?}");
    assert_eq!(
        event.evidence.first(),
        Some(&e2.as_str().to_owned()),
        "{out}"
    );
    assert!(records_lost(&event, &alpha), "{event:?}");
    assert!(event.text.contains("alpha.txt:2"), "{event:?}");
    assert!(!event.text.contains("alpha.txt:4"), "{event:?}");
    assert!(
        event.text.contains(&format!("; why lost: {reason}")),
        "{event:?}"
    );
    assert!(!records_dropped(&event, &alpha), "{event:?}");
    assert!(records_member(&event, &alpha), "{event:?}");

    // And: `feat/alpha` is no drop: the cut with `--allow-drop <feat/alpha>`
    // was refused for `alpha one`, naming `--allow-loss` and no drop to
    // state, and wrote nothing.
    assert_eq!(stated.status.code(), Some(3), "{stated_out}");
    assert!(
        stated_out.contains("alpha one") && stated_out.contains("--allow-loss"),
        "{stated_out}"
    );
    assert!(!stated_out.contains("name each drop:"), "{stated_out}");
    assert_eq!(after_stated, before, "{stated_out}");
}

// ---------------------------------------------------------------------------
// Edits over a recorded release of plain commits
// ---------------------------------------------------------------------------

/// W0, a cut of `feat/alpha` and `feat/beta`, each with its own file,
/// pushed; P, published by hand as two commits of one parent each on W0
/// (`c1`, which adds `fix-one.txt`, then P, which adds `fix-two.txt`), the
/// head of `fix/two`, and tagged; then `cut --at P`, which records P, a
/// release of plain commits whose carrier is W0. Returns the lab, its home,
/// [W0, `c1`, P] and [`feat/alpha`, `feat/beta`].
fn plain_release_of_two_members() -> (Lab, tempfile::TempDir, [CommitId; 3], [CommitId; 2]) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let members = [commit_at(&lab, "feat/alpha"), commit_at(&lab, "feat/beta")];
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let parents = release_parents(&lab, "integration");
    assert!(
        parents.len() == 2 && members.iter().all(|member| parents.contains(member)),
        "fixture: W0 merges `feat/alpha` and `feat/beta`: {parents:?}"
    );
    let w0 = publish(&lab);
    let c1 = commit_files(&lab, "fix/one", w0.as_str(), &[("fix-one.txt", "one\n")]);
    let p = commit_files(&lab, "fix/two", "fix/one", &[("fix-two.txt", "two\n")]);
    lab.jj_work(["bookmark", "delete", "fix/one"]);
    lab.jj_work(["bookmark", "set", "integration", "-r", p.as_str()]);
    assert_eq!(publish(&lab), p, "fixture: P is the published commit");
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", p.as_str()]);
    let at_p = knives_release(&lab, &home, &["cut", "--at", p.as_str()]);
    assert!(
        at_p.status.code() != Some(3) && records_carrier(&newest_event(&home), &w0),
        "fixture: `cut --at P` records P on W0: {}",
        both(&at_p)
    );
    (lab, home, [w0, c1, p], members)
}

/// The commits that `event` records as its member parents: each recorded
/// parent but a carrier ([`records_carrier`]), sorted.
fn recorded_member_parents(event: &knives::ledger::Entry) -> Vec<CommitId> {
    let carrier = knives::release_model::carrier_label("integration");
    let mut members: Vec<CommitId> = event
        .parents
        .iter()
        .filter(|parent| parent.branches != [carrier.as_str()])
        .map(|parent| CommitId::new(parent.commit.as_str()))
        .collect();
    members.sort();
    members
}

/// Assert that `edit` is the event of the edit at `integration`, and that
/// the edit keeps the change of `plain`, P's plain commits: its tree holds
/// `fix-one.txt` and `fix-two.txt`, and its event names no plain commit as
/// a member.
fn assert_edit_keeps_plain_commits(lab: &Lab, edit: &knives::ledger::Entry, plain: &[CommitId]) {
    let written = commit_at(lab, "integration");
    assert!(edit.text.starts_with("edited integration as"), "{edit:?}");
    assert_eq!(
        edit.evidence.first().map(String::as_str),
        Some(written.as_str()),
        "{edit:?}"
    );
    for file in ["fix-one.txt", "fix-two.txt"] {
        assert!(has_file(lab, "integration", file), "{file}: {edit:?}");
    }
    for commit in plain {
        assert!(!records_member(edit, commit), "{commit:?}: {edit:?}");
    }
}

#[test]
fn a_drop_over_a_recorded_release_of_plain_commits_is_a_drop() {
    // Given: [`plain_release_of_two_members`].
    let (lab, home, [_w0, c1, p], [alpha, beta]) = plain_release_of_two_members();

    // When: `drop feat/beta` runs over P.
    let dropped = knives_release(&lab, &home, &["drop", "feat/beta", "--why", "withdrawn"]);
    let out = both(&dropped);

    // Then: it writes E, composed afresh from W0's recorded members without
    // `feat/beta`: E keeps the plain commits' change with no plain commit
    // among its members, and `feat/alpha` is its one member parent.
    assert!(dropped.status.success(), "{out}");
    let edit = newest_event(&home);
    assert_edit_keeps_plain_commits(&lab, &edit, &[c1, p.clone()]);
    assert_eq!(
        recorded_member_parents(&edit),
        std::slice::from_ref(&alpha),
        "{edit:?}"
    );

    // When: releases.md's fast-forward recipe makes A, on E's member and P,
    // the published head, with E's tree, adopts A and pushes it; then a
    // plain cut runs.
    let a = recipe_publish(&lab, &home);
    assert_eq!(
        release_parents(&lab, "integration"),
        [alpha, p.clone()],
        "fixture: A's parents are `feat/alpha`, E's member, and P"
    );
    let before = entries(&home).len();
    let refused = knives_release(&lab, &home, &["cut"]);
    let out = both(&refused);

    // Then: refused, naming `feat/beta` a drop that `--allow-drop` states,
    // never a member whose lines A lost; nothing is written.
    assert_eq!(refused.status.code(), Some(3), "{out}");
    let stated = format!("--allow-drop {}", beta.short());
    assert!(
        out.lines()
            .any(|line| line.starts_with("  name each drop: ") && line.contains(&stated)),
        "{out}"
    );
    assert!(!out.contains("--allow-loss"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");

    // When: the cut with `--allow-drop <feat/beta>`.
    let recorded = knives_release(&lab, &home, &["cut", "--allow-drop", beta.short()]);
    let out = both(&recorded);

    // Then: A, the published adopt's commit, is recorded with P as its
    // carrier, naming `feat/beta` dropped and no line of it lost, and not
    // keeping it as a member, though the history of P, a carrier, holds it.
    assert!(went_ahead(&recorded), "{out}");
    let event = newest_event(&home);
    assert!(event.text.starts_with("cut integration as"), "{event:?}");
    assert_eq!(
        event.evidence.first(),
        Some(&a.as_str().to_owned()),
        "{out}"
    );
    assert!(records_carrier(&event, &p), "{event:?}");
    assert!(records_dropped(&event, &beta), "{event:?}");
    assert!(!records_lost(&event, &beta), "{event:?}");
    assert!(!records_member(&event, &beta), "{event:?}");
}

#[test]
fn an_advance_over_a_recorded_release_of_plain_commits_moves_the_member_and_keeps_the_plain_commits()
 {
    // Given: [`plain_release_of_two_members`]; then a new commit on
    // `feat/alpha`, past the member P keeps.
    let (lab, home, _, _) = plain_release_of_two_members();
    commit_files(
        &lab,
        "feat/alpha",
        "feat/alpha",
        &[("alpha.txt", "alpha\nmore\n")],
    );

    // When: a bare `advance` runs over P.
    let bare = knives_release(&lab, &home, &["advance"]);
    let out = both(&bare);

    // Then: it names `feat/alpha` as moved past the member P keeps, and
    // never says that every member is at its branch tip.
    assert!(
        !out.contains("every member of integration is at its branch tip"),
        "{out}"
    );
    assert!(out.contains("feat/alpha"), "{out}");

    // Given: the same fixture again, with the same new commit.
    let (lab, home, [_w0, c1, p], [_alpha, beta]) = plain_release_of_two_members();
    let moved = commit_files(
        &lab,
        "feat/alpha",
        "feat/alpha",
        &[("alpha.txt", "alpha\nmore\n")],
    );

    // When: `advance feat/alpha` runs over P.
    let advanced = knives_release(&lab, &home, &["advance", "feat/alpha"]);
    let out = both(&advanced);

    // Then: it writes an edit that keeps the plain commits' change with no
    // plain commit among its members, and whose member parents are
    // `feat/alpha`'s new tip and `feat/beta`.
    assert!(advanced.status.success(), "{out}");
    let edit = newest_event(&home);
    assert_edit_keeps_plain_commits(&lab, &edit, &[c1, p]);
    let mut members = vec![moved, beta];
    members.sort();
    assert_eq!(recorded_member_parents(&edit), members, "{edit:?}");
}

#[test]
fn a_rebase_over_a_recorded_release_of_plain_commits_moves_its_members_and_keeps_the_plain_commits()
{
    // Given: [`plain_release_of_two_members`]; then the upstream trunk
    // moved; then `knives start`, which writes the checkout's rebase rule,
    // as the tagged-release rows of `tests/release_rebase.rs` run it.
    let (lab, home, [_w0, c1, p], [alpha, beta]) = plain_release_of_two_members();
    lab.advance_upstream("upstream moved\n");
    let trunk = commit_at(&lab, "main@upstream");
    let started = lab::knives_start(&lab, &home, "feat/gamma");
    assert!(
        started.status.success(),
        "fixture: knives start: {}",
        both(&started)
    );

    // When: `rebase main@upstream` runs over P.
    let rebase = knives_release(&lab, &home, &["rebase", "main@upstream"]);
    let out = both(&rebase);

    // Then: it writes an edit that keeps the plain commits' change with no
    // plain commit among its members, and whose member parents are
    // `feat/alpha` and `feat/beta` rebased onto the moved trunk: two commits
    // on it, with the two members' change ids; its output names no plain
    // commit, `c1` among them, as a stale member.
    assert!(rebase.status.success(), "{out}");
    assert!(!out.contains(c1.short()), "{out}");
    let edit = newest_event(&home);
    assert_edit_keeps_plain_commits(&lab, &edit, &[c1, p]);
    let repo = knives::jj::Repo::open(lab.work_path()).expect("open work checkout");
    let members = recorded_member_parents(&edit);
    for member in &members {
        assert!(
            matches!(repo.is_ancestor(&trunk, member), Ok(true)),
            "{member:?} is not on the moved trunk: {edit:?}"
        );
    }
    let change = |commit: &CommitId| repo.change_id_of(commit.as_str()).ok();
    let mut moved: Vec<_> = members.iter().map(change).collect();
    moved.sort();
    let mut expected = vec![change(&alpha), change(&beta)];
    expected.sort();
    assert_eq!(moved, expected, "{edit:?}");
}

/// `feat/delta`, on the trunk: its own commit, a merge of it and
/// `feat/alpha`, and a second commit of its own on that merge. The working
/// copy off it. Returns the merge.
fn delta_merging_alpha(lab: &Lab) -> CommitId {
    lab.branch("feat/delta", "delta.txt", "delta one\n");
    lab.jj_work([
        "new",
        "-r",
        "feat/delta",
        "-r",
        "feat/alpha",
        "-m",
        "merge feat/alpha into feat/delta",
    ]);
    lab.jj_work(["new", "-m", "feat/delta two"]);
    std::fs::write(lab.work_path().join("delta-two.txt"), "delta two\n")
        .expect("write delta-two.txt");
    lab.jj_work(["bookmark", "set", "feat/delta", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let parents = release_parents(lab, "feat/delta");
    assert_eq!(parents.len(), 1, "fixture: feat/delta two: {parents:?}");
    parents[0].clone()
}

#[test]
fn a_member_whose_merge_joins_a_member_the_release_merges_is_included() {
    // Given (control): the first cut of `feat/alpha`, pushed: a release that
    // merges `feat/alpha` itself; then [`delta_merging_alpha`].
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    publish(&lab);
    let merge = delta_merging_alpha(&lab);

    // When: `include feat/delta` runs.
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    let out = both(&included);

    // Then: the merge's other line is a member the release carries, so
    // `feat/delta` is included and the output names the merge.
    assert!(included.status.success(), "{out}");
    assert!(
        out.contains(&format!(
            "feat/delta's history carries merge(s) {} whose other lines",
            merge.short()
        )),
        "{out}"
    );
}

#[test]
fn a_member_whose_merge_joins_a_member_the_carrier_keeps_is_included() {
    // Given: [`published_over_the_first_cut`] recorded by a plain cut: a
    // release that merges `feat/gamma` over its carrier, the first cut, and
    // keeps `feat/alpha`, the carrier's member, which it does not merge;
    // then [`delta_merging_alpha`].
    let (lab, home, _published, _gamma) = published_over_the_first_cut(|_| {});
    let recorded = knives_release(&lab, &home, &["cut"]);
    assert_ne!(
        recorded.status.code(),
        Some(3),
        "fixture: {}",
        both(&recorded)
    );
    let merge = delta_merging_alpha(&lab);

    // When: `include feat/delta` runs.
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    let out = both(&included);

    // Then: as over a release that merges `feat/alpha` itself (the control
    // above), the merge's other line is one the release carries, here through
    // the member its record keeps, so `feat/delta` is included and the output
    // names the merge; no line says the release does not carry `feat/alpha`.
    assert!(included.status.success(), "{out}");
    assert!(
        out.contains(&format!(
            "feat/delta's history carries merge(s) {} whose other lines",
            merge.short()
        )),
        "{out}"
    );
    assert!(!out.contains("the release does not carry"), "{out}");
}

/// `side`, a commit on the trunk that adds `side.txt`, which no member
/// holds; then `feat/delta`, on the trunk: its own commit, one merge of it,
/// `feat/alpha` and `side`, and a second commit of its own on that merge.
/// The working copy off it. Returns `side`'s commit.
fn delta_merging_alpha_and_side(lab: &Lab) -> CommitId {
    lab.branch("side", "side.txt", "side\n");
    lab.branch("feat/delta", "delta.txt", "delta one\n");
    let lines = [
        commit_at(lab, "feat/delta"),
        commit_at(lab, "feat/alpha"),
        commit_at(lab, "side"),
    ];
    lab.jj_work([
        "new",
        "-r",
        "feat/delta",
        "-r",
        "feat/alpha",
        "-r",
        "side",
        "-m",
        "merge feat/alpha and side into feat/delta",
    ]);
    lab.jj_work(["new", "-m", "feat/delta two"]);
    std::fs::write(lab.work_path().join("delta-two.txt"), "delta two\n")
        .expect("write delta-two.txt");
    lab.jj_work(["bookmark", "set", "feat/delta", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let parents = release_parents(lab, "feat/delta");
    assert_eq!(parents.len(), 1, "fixture: feat/delta two: {parents:?}");
    let merged = release_parents(lab, parents[0].as_str());
    assert_eq!(merged, lines, "fixture: the merge's parents");
    let [_, _, side] = lines;
    side
}

/// The short ids `out` lists as commits the release does not carry, from
/// each `it brings N commit(s) the release does not carry: …` it prints.
fn not_carried(out: &str) -> Vec<&str> {
    out.lines()
        .filter_map(|line| line.split_once("commit(s) the release does not carry: "))
        .flat_map(|(_, listed)| {
            listed
                .split_once(';')
                .map_or(listed, |(list, _)| list)
                .split(", ")
        })
        .collect()
}

#[test]
fn a_member_whose_merge_joins_a_member_the_carrier_keeps_and_a_commit_no_member_holds_is_refused() {
    // Given (control): [`published_over_the_first_cut`] recorded by a plain
    // cut, as in `a_member_whose_merge_joins_a_member_the_carrier_keeps_is_included`;
    // then [`delta_merging_alpha_and_side`], whose merge joins `feat/alpha`,
    // which the release keeps through its carrier, and `side`, a commit
    // neither the trunk nor the published release holds.
    let (lab, home, published, _gamma) = published_over_the_first_cut(|_| {});
    let recorded = knives_release(&lab, &home, &["cut"]);
    assert_ne!(
        recorded.status.code(),
        Some(3),
        "fixture: {}",
        both(&recorded)
    );
    let side = delta_merging_alpha_and_side(&lab);
    for (holder, revision) in [
        ("the trunk", "main@origin"),
        ("the trunk", "main@upstream"),
        ("the published release", published.as_str()),
    ] {
        let holds = knives::jj::Repo::open(lab.work_path())
            .expect("open work checkout")
            .is_ancestor(&side, &commit_at(&lab, revision));
        assert!(
            matches!(holds, Ok(false)),
            "fixture: {holder} ({revision}) does not hold `side`'s commit: {holds:?}"
        );
    }
    let alpha = commit_at(&lab, "feat/alpha");
    let (before, integration) = (entries(&home).len(), commit_at(&lab, "integration"));

    // When: `include feat/delta` runs.
    let refused = knives_release(&lab, &home, &["include", "feat/delta"]);
    let out = both(&refused);

    // Then: what the release keeps waives no other commit: `feat/delta` is
    // refused and nothing is written; the refusal lists `side`'s commit as
    // one the release does not carry, and names no commit of `feat/alpha`.
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
    assert_eq!(commit_at(&lab, "integration"), integration, "{out}");
    assert!(not_carried(&out).contains(&side.short()), "{out}");
    assert!(!out.contains(alpha.short()), "{out}");
}

// ---------------------------------------------------------------------------
// Every reader of a release that keeps members through its carrier
// ---------------------------------------------------------------------------

/// `shared.txt` on the trunk of [`kept_through_the_carrier`].
const SHARED_TRUNK: &str = "top\nshared\nbottom\n";
/// `shared.txt` of `feat/alpha` there: its line 2 rewritten.
const SHARED_ALPHA: &str = "top\nshared by alpha\nbottom\n";
/// `shared.txt` of `feat/gamma` there: the same line rewritten otherwise, so
/// a merge of the two conflicts there.
const SHARED_GAMMA: &str = "top\nshared by gamma\nbottom\n";
/// `shared.txt` of P: that conflict resolved by keeping both lines, P's own
/// change over its members.
const SHARED_BOTH: &str = "top\nshared by alpha\nshared by gamma\nbottom\n";

/// [`published_over_the_first_cut`] with a change of P's own: a trunk whose
/// `shared.txt` is [`SHARED_TRUNK`]; W0, the first cut of `feat/alpha`
/// (`alpha.txt`, two lines, and [`SHARED_ALPHA`]), pushed; then P,
/// published by hand as a merge of W0 and `feat/gamma` (`gamma.txt`, two
/// lines, and [`SHARED_GAMMA`]) that resolves their conflict in
/// `shared.txt` to [`SHARED_BOTH`], and recorded by a plain cut. P merges
/// `feat/gamma` over its carrier, keeps `feat/alpha`, the carrier's member,
/// which it does not merge, and takes a resolution in its tree. Returns the
/// lab, its home, P and [`feat/alpha`, `feat/gamma`].
fn kept_through_the_carrier() -> (Lab, tempfile::TempDir, CommitId, [CommitId; 2]) {
    let lab = lab::trunk_with(&[("shared.txt", SHARED_TRUNK)]);
    let alpha = commit_files(
        &lab,
        "feat/alpha",
        "main@origin",
        &[
            ("alpha.txt", "alpha one\nalpha two\n"),
            ("shared.txt", SHARED_ALPHA),
        ],
    );
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    let gamma = commit_files(
        &lab,
        "feat/gamma",
        "main@origin",
        &[
            ("gamma.txt", "gamma one\ngamma two\n"),
            ("shared.txt", SHARED_GAMMA),
        ],
    );
    compose(&lab, &["integration", "feat/gamma"], |work| {
        std::fs::write(work.join("shared.txt"), SHARED_BOTH).expect("write shared.txt");
    });
    let published = publish(&lab);
    assert_eq!(
        lab::file_at_revision(&lab, published.as_str(), "shared.txt"),
        SHARED_BOTH,
        "fixture: P resolves `shared.txt` to both lines"
    );
    let recorded = knives_release(&lab, &home, &["cut"]);
    let event = newest_event(&home);
    assert!(
        went_ahead(&recorded) && event.evidence.first() == Some(&published.as_str().to_owned()),
        "fixture: a plain cut records P: {}",
        both(&recorded)
    );
    (lab, home, published, [alpha, gamma])
}

/// Assert that `edit` is the event of the edit written at `integration`.
fn assert_edit_at_integration(lab: &Lab, edit: &knives::ledger::Entry) {
    let written = commit_at(lab, "integration");
    assert!(edit.text.starts_with("edited integration as"), "{edit:?}");
    assert_eq!(
        edit.evidence.first().map(String::as_str),
        Some(written.as_str()),
        "{edit:?}"
    );
}

#[test]
fn an_advance_of_a_member_the_carrier_keeps_moves_it_and_the_bare_advance_names_it() {
    // Given: [`kept_through_the_carrier`]; then a new commit on `feat/alpha`,
    // past the member P keeps, that adds `alpha-next.txt` and leaves
    // `shared.txt` as it was.
    let (lab, home, _, _) = kept_through_the_carrier();
    commit_files(
        &lab,
        "feat/alpha",
        "feat/alpha",
        &[("alpha-next.txt", "alpha next\n")],
    );

    // When: a bare `advance` runs over P.
    let bare = knives_release(&lab, &home, &["advance"]);
    let out = both(&bare);

    // Then: it names `feat/alpha` as moved past the member P keeps, and
    // never says that every member is at its branch tip.
    assert!(
        !out.contains("every member of integration is at its branch tip"),
        "{out}"
    );
    assert!(out.contains("feat/alpha"), "{out}");

    // Given: the same fixture again, with the same new commit.
    let (lab, home, _, [_, gamma]) = kept_through_the_carrier();
    let moved = commit_files(
        &lab,
        "feat/alpha",
        "feat/alpha",
        &[("alpha-next.txt", "alpha next\n")],
    );

    // When: `advance feat/alpha` runs over P.
    let advanced = knives_release(&lab, &home, &["advance", "feat/alpha"]);
    let out = both(&advanced);

    // Then: it writes an edit whose member parents are `feat/gamma` and
    // `feat/alpha`'s new tip, whose tree holds `alpha-next.txt`, and whose
    // `shared.txt` is still P's resolution, its own change over its members.
    assert!(advanced.status.success(), "{out}");
    let edit = newest_event(&home);
    assert_edit_at_integration(&lab, &edit);
    let mut members = vec![moved, gamma];
    members.sort();
    assert_eq!(recorded_member_parents(&edit), members, "{edit:?}");
    assert!(has_file(&lab, "integration", "alpha-next.txt"), "{edit:?}");
    assert_eq!(
        lab::file_at_revision(&lab, "integration", "shared.txt"),
        SHARED_BOTH,
        "{edit:?}"
    );
}

#[test]
fn a_drop_of_a_member_the_carrier_keeps_drops_it() {
    // Given: [`kept_through_the_carrier`].
    let (lab, home, p, [alpha, gamma]) = kept_through_the_carrier();

    // When: `drop feat/alpha` runs over P.
    let dropped = knives_release(&lab, &home, &["drop", "feat/alpha", "--why", "withdrawn"]);
    let out = both(&dropped);

    // Then: it writes E, whose event names `feat/alpha` dropped, whose one
    // member parent is `feat/gamma`, and whose tree lacks `alpha.txt` and
    // holds `feat/gamma`'s `shared.txt` with no conflict: without
    // `feat/alpha`, the conflict P resolved is gone.
    assert!(dropped.status.success(), "{out}");
    let edit = newest_event(&home);
    assert_edit_at_integration(&lab, &edit);
    assert!(
        edit.text
            .contains(": dropped feat/alpha: withdrawn; parents: "),
        "{edit:?}"
    );
    assert_eq!(
        recorded_member_parents(&edit),
        std::slice::from_ref(&gamma),
        "{edit:?}"
    );
    assert!(!has_file(&lab, "integration", "alpha.txt"), "{edit:?}");
    assert_eq!(
        lab::file_at_revision(&lab, "integration", "shared.txt"),
        SHARED_GAMMA,
        "{edit:?}"
    );
    assert!(
        lab::conflicts_of(&lab, "integration").is_empty(),
        "{edit:?}"
    );

    // When: releases.md's fast-forward recipe makes A, on E's member and P,
    // the published head, with E's tree, adopts A and pushes it; then a
    // plain cut runs.
    let a = recipe_publish(&lab, &home);
    assert_eq!(
        release_parents(&lab, "integration"),
        [gamma, p],
        "fixture: A's parents are `feat/gamma`, E's member, and P"
    );
    let before = entries(&home).len();
    let refused = knives_release(&lab, &home, &["cut"]);
    let out = both(&refused);

    // Then: refused, naming `feat/alpha` a drop that `--allow-drop` states;
    // nothing is written.
    assert_eq!(refused.status.code(), Some(3), "{out}");
    let stated = format!("--allow-drop {}", alpha.short());
    assert!(
        out.lines()
            .any(|line| line.starts_with("  name each drop: ") && line.contains(&stated)),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");

    // When: the cut with `--allow-drop <feat/alpha>`.
    let recorded = knives_release(&lab, &home, &["cut", "--allow-drop", alpha.short()]);
    let out = both(&recorded);

    // Then: A, the published adopt's commit, is recorded, naming
    // `feat/alpha` dropped and no line of it lost, and not keeping it as a
    // member, though the history of P, a carrier, holds it.
    assert!(went_ahead(&recorded), "{out}");
    let event = newest_event(&home);
    assert!(event.text.starts_with("cut integration as"), "{event:?}");
    assert_eq!(
        event.evidence.first(),
        Some(&a.as_str().to_owned()),
        "{out}"
    );
    assert!(records_dropped(&event, &alpha), "{event:?}");
    assert!(!records_lost(&event, &alpha), "{event:?}");
    assert!(!records_member(&event, &alpha), "{event:?}");
}

#[test]
fn a_rebase_of_a_release_that_keeps_members_through_its_carrier_moves_them_all() {
    // Given: [`kept_through_the_carrier`]; then the upstream trunk moved, in
    // a file of its own; then `knives start`, which writes the checkout's
    // rebase rule, as the tagged-release rows of `tests/release_rebase.rs`
    // run it, on a branch no member is.
    let (lab, home, _, [alpha, gamma]) = kept_through_the_carrier();
    lab.advance_upstream("upstream moved\n");
    let trunk = commit_at(&lab, "main@upstream");
    let started = lab::knives_start(&lab, &home, "feat/zeta");
    assert!(
        started.status.success(),
        "fixture: knives start: {}",
        both(&started)
    );

    // When: `rebase main@upstream` runs over P.
    let rebase = knives_release(&lab, &home, &["rebase", "main@upstream"]);
    let out = both(&rebase);

    // Then: it writes an edit whose member parents are `feat/alpha` and
    // `feat/gamma` rebased onto the moved trunk: two commits on it, with the
    // two members' change ids; and whose `shared.txt` is still P's
    // resolution, its own change over its members.
    assert!(rebase.status.success(), "{out}");
    let edit = newest_event(&home);
    assert_edit_at_integration(&lab, &edit);
    let repo = knives::jj::Repo::open(lab.work_path()).expect("open work checkout");
    let members = recorded_member_parents(&edit);
    for member in &members {
        assert!(
            matches!(repo.is_ancestor(&trunk, member), Ok(true)),
            "{member:?} is not on the moved trunk: {edit:?}"
        );
    }
    let change = |commit: &CommitId| repo.change_id_of(commit.as_str()).ok();
    let mut moved: Vec<_> = members.iter().map(change).collect();
    moved.sort();
    let mut expected = vec![change(&alpha), change(&gamma)];
    expected.sort();
    assert_eq!(moved, expected, "{edit:?}");
    assert_eq!(
        lab::file_at_revision(&lab, "integration", "shared.txt"),
        SHARED_BOTH,
        "{edit:?}"
    );
}

#[test]
fn the_plan_measures_a_local_branch_against_the_members_a_release_keeps() {
    // Given: [`kept_through_the_carrier`]; then [`delta_merging_alpha`], a
    // local branch whose merge joins `feat/alpha`, which the release keeps
    // through its carrier.
    let (lab, home, _, [alpha, _]) = kept_through_the_carrier();
    delta_merging_alpha(&lab);

    // When: the plan runs.
    let plan = knives_release(&lab, &home, &[]);
    let out = both(&plan);

    // Then: it measures `feat/delta` against every member of the release,
    // as `include` does, the member its record keeps among them: it tells
    // nobody to rebase `feat/delta` off the trunk, and names no commit of
    // `feat/alpha` as one the release does not carry.
    assert!(
        !out.lines()
            .any(|line| line.contains("feat/delta") && line.contains("rebase it off the trunk")),
        "{out}"
    );
    assert!(!not_carried(&out).contains(&alpha.short()), "{out}");
}

#[test]
fn an_edit_over_a_release_that_keeps_members_lists_them_among_its_parents() {
    // Given: [`kept_through_the_carrier`]; then `feat/zeta`, a new member off
    // the trunk that merges nothing.
    let (lab, home, _, [alpha, gamma]) = kept_through_the_carrier();
    let zeta = commit_files(&lab, "feat/zeta", "main@origin", &[("zeta.txt", "zeta\n")]);

    // When: `include feat/zeta` runs over P.
    let included = knives_release(&lab, &home, &["include", "feat/zeta"]);
    let out = both(&included);

    // Then: it writes an edit whose member parents are `feat/gamma`,
    // `feat/alpha`, the member P keeps through its carrier, and `feat/zeta`,
    // and whose `shared.txt` is still P's resolution.
    assert!(included.status.success(), "{out}");
    let edit = newest_event(&home);
    assert_edit_at_integration(&lab, &edit);
    let mut members = vec![alpha, gamma, zeta];
    members.sort();
    assert_eq!(recorded_member_parents(&edit), members, "{edit:?}");
    assert_eq!(
        lab::file_at_revision(&lab, "integration", "shared.txt"),
        SHARED_BOTH,
        "{edit:?}"
    );

    // Given: the same fixture again; then a new commit on `feat/gamma`,
    // P's member parent, that adds `gamma-next.txt`.
    let (lab, home, _, [alpha, _]) = kept_through_the_carrier();
    let moved = commit_files(
        &lab,
        "feat/gamma",
        "feat/gamma",
        &[("gamma-next.txt", "gamma next\n")],
    );

    // When: `advance feat/gamma` runs over P.
    let advanced = knives_release(&lab, &home, &["advance", "feat/gamma"]);
    let out = both(&advanced);

    // Then: it writes an edit whose member parents are `feat/alpha` and
    // `feat/gamma`'s new tip, and whose `shared.txt` is still P's
    // resolution.
    assert!(advanced.status.success(), "{out}");
    let edit = newest_event(&home);
    assert_edit_at_integration(&lab, &edit);
    let mut members = vec![alpha, moved];
    members.sort();
    assert_eq!(recorded_member_parents(&edit), members, "{edit:?}");
    assert_eq!(
        lab::file_at_revision(&lab, "integration", "shared.txt"),
        SHARED_BOTH,
        "{edit:?}"
    );
}

/// `shared.txt` of [`a_release_that_resolves_members_on_two_bases`], cut down
/// from the real file whose resolution an include lost
/// (`tests/fixtures/kept_resolution/README.md`): the trunk's, R's, and the
/// members' and the release's.
const KEPT_TRUNK: &str = include_str!("fixtures/kept_resolution/trunk.txt");
const KEPT_R: &str = include_str!("fixtures/kept_resolution/r.txt");
const KEPT_GAMMA: &str = include_str!("fixtures/kept_resolution/gamma.txt");
const KEPT_B: &str = include_str!("fixtures/kept_resolution/b.txt");
const KEPT_C: &str = include_str!("fixtures/kept_resolution/c.txt");
const KEPT_RELEASE: &str = include_str!("fixtures/kept_resolution/release.txt");

/// A trunk whose `shared.txt` is [`KEPT_TRUNK`]; R, a commit on the trunk
/// that no branch names; `feat/b` and `feat/c`, each one commit on R; W0, the
/// first cut of `feat/b` and `feat/c`, pushed; `feat/gamma`, one commit on the
/// trunk; then P, published by hand as a merge of W0 and `feat/gamma` that
/// resolves their conflict in `shared.txt` to [`KEPT_RELEASE`], and recorded
/// by a plain cut, since that resolution loses no line. P merges
/// `feat/gamma` over its carrier W0 and keeps `feat/b` and `feat/c` through
/// it; a merge of its members takes the trunk as the base of `feat/b` and R
/// as the base of `feat/c`. Returns the lab, its home and P.
fn a_release_that_resolves_members_on_two_bases() -> (Lab, tempfile::TempDir, CommitId) {
    let lab = lab::trunk_with(&[("shared.txt", KEPT_TRUNK)]);
    let r = commit_files(&lab, "kept-base", "main@origin", &[("shared.txt", KEPT_R)]);
    lab.jj_work(["bookmark", "forget", "kept-base"]);
    commit_files(
        &lab,
        "feat/b",
        r.as_str(),
        &[("shared.txt", KEPT_B), ("b.txt", "b\n")],
    );
    commit_files(
        &lab,
        "feat/c",
        r.as_str(),
        &[("shared.txt", KEPT_C), ("c.txt", "c\n")],
    );
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        went_ahead(&first) && lab::conflicts_of(&lab, "integration").is_empty(),
        "fixture: the first cut merges `feat/b` and `feat/c` cleanly: {}",
        both(&first)
    );
    publish(&lab);
    commit_files(
        &lab,
        "feat/gamma",
        "main@origin",
        &[("shared.txt", KEPT_GAMMA), ("gamma.txt", "gamma\n")],
    );
    compose(&lab, &["integration", "feat/gamma"], |work| {
        std::fs::write(work.join("shared.txt"), KEPT_RELEASE).expect("write shared.txt");
    });
    let published = publish(&lab);
    record_by_a_plain_cut(&lab, &home, &published);
    (lab, home, published)
}

#[test]
fn an_include_over_a_release_that_keeps_members_keeps_its_resolution_of_a_file_the_member_leaves() {
    // Given: [`a_release_that_resolves_members_on_two_bases`]; then
    // `feat/zeta`, a new member on the trunk that adds `zeta.txt` and leaves
    // `shared.txt` as the trunk has it.
    let (lab, home, _p) = a_release_that_resolves_members_on_two_bases();
    commit_files(&lab, "feat/zeta", "main@origin", &[("zeta.txt", "zeta\n")]);

    // When: `include feat/zeta` runs over P.
    let included = knives_release(&lab, &home, &["include", "feat/zeta"]);
    let out = both(&included);

    // Then: it leaves no file for a person: `shared.txt`, which `feat/zeta`
    // does not change, is still P's resolution.
    assert!(included.status.success(), "{out}");
    assert_eq!(
        lab::conflicts_of(&lab, "integration"),
        Vec::<String>::new(),
        "{out}"
    );
    assert_eq!(
        lab::file_at_revision(&lab, "integration", "shared.txt"),
        KEPT_RELEASE,
        "{out}"
    );

    // When: releases.md's fast-forward steps publish the edit, then a plain
    // cut runs.
    let a = recipe_publish(&lab, &home);
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: the cut records the published commit, and the audit names no
    // `release-drift` for `integration`.
    assert!(went_ahead(&cut), "{out}");
    assert_eq!(
        newest_event(&home).evidence.first(),
        Some(&a.as_str().to_owned()),
        "{out}"
    );
    let report = audit_report(&lab, &home);
    assert!(
        !report["findings"].as_array().is_some_and(|findings| {
            findings.iter().any(|finding| {
                finding["kind"] == "release-drift" && finding.to_string().contains("integration")
            })
        }),
        "{report}"
    );
}

// ---------------------------------------------------------------------------
// What a member of the release in hand is
// ---------------------------------------------------------------------------

/// W0, the first cut of `feat/alpha`, `feat/beta` and `feat/land`, pushed;
/// then `feat/land` merged upstream by a merge commit as pull request #7;
/// then `knives start` and the bare `knives release rebase`, which moves
/// `feat/alpha` and `feat/beta` onto that merge and retires `feat/land` as
/// landed; then releases.md's fast-forward recipe, which adopts A1 and pushes
/// it; then a plain cut, which records A1. The trunk holds `feat/land`, and
/// A1's carrier W0 holds it in its history. Returns the lab, its home, A1 and
/// `feat/land`'s commit.
fn a_landed_member_retired_by_rebase() -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.branch("feat/land", "land.txt", "land\n");
    let land = commit_at(&lab, "feat/land");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab.publish_pull("feat/land", 7);
    lab.merge_pull_with_merge_commit(7);
    let merged_at = commit_at(&lab, "main@upstream");
    let pulls = format!(
        "[{}]",
        forge_shim::pull_record(7, "MERGED", "feat/land", Some(merged_at.as_str()))
    );
    let started = lab::knives_start(&lab, &home, "feat/zeta");
    assert!(
        started.status.success(),
        "fixture: knives start: {}",
        both(&started)
    );
    let rebase = release_forge::knives_release_with_forge(&lab, &home, &pulls, &["rebase"]);
    let out = both(&rebase);
    assert!(
        rebase.status.success() && out.contains("dropped feat/land: landed upstream as #7"),
        "fixture: the bare rebase retires `feat/land`: {out}"
    );
    assert!(
        !release_parents(&lab, "integration").contains(&land),
        "fixture: the rebase's edit does not merge `feat/land`"
    );
    let a1 = recipe_publish(&lab, &home);
    let recorded = knives_release(&lab, &home, &["cut"]);
    let event = newest_event(&home);
    assert!(
        went_ahead(&recorded) && event.evidence.first() == Some(&a1.as_str().to_owned()),
        "fixture: a plain cut records A1: {}",
        both(&recorded)
    );
    (lab, home, a1, land)
}

#[test]
fn a_kept_member_the_trunk_holds_is_no_member_of_the_next_edit() {
    // Given: [`a_landed_member_retired_by_rebase`]; then `feat/y`, a new
    // member that merges nothing.
    let (lab, home, _a1, land) = a_landed_member_retired_by_rebase();
    commit_files(&lab, "feat/y", "main@origin", &[("y.txt", "y\n")]);

    // When: `include feat/y` runs over A1.
    let included = knives_release(&lab, &home, &["include", "feat/y"]);
    let out = both(&included);

    // Then: `feat/land` has landed: the trunk holds it, so it is no member of
    // the release in hand, and the edit neither merges it nor lists it as a
    // member parent.
    assert!(included.status.success(), "{out}");
    let edit = newest_event(&home);
    assert_edit_at_integration(&lab, &edit);
    assert!(!recorded_member_parents(&edit).contains(&land), "{edit:?}");
    assert!(
        !release_parents(&lab, "integration").contains(&land),
        "{edit:?}"
    );
}

/// W0, the first cut of `feat/x` (`X_old`, `x.txt`) and `feat/b`, pushed;
/// then `feat/x` rewritten by hand to `X_new` (the same change, a new
/// description); then P, published by hand as a merge of W0 and `X_new`,
/// and recorded by a plain cut. The record merges `X_new` and keeps
/// `X_old`, which its carrier W0 holds, and which `X_new` stands for as a
/// rewrite. Returns the lab, its home, P, [`X_old`, `X_new`] and `feat/b`'s
/// commit.
fn a_member_rewritten_by_hand_over_its_carrier()
-> (Lab, tempfile::TempDir, CommitId, [CommitId; 2], CommitId) {
    let lab = Lab::new();
    lab.branch("feat/x", "x.txt", "x one\nx two\n");
    lab.branch("feat/b", "b.txt", "b\n");
    let x_old = commit_at(&lab, "feat/x");
    let b = commit_at(&lab, "feat/b");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab.jj_work([
        "describe",
        "-r",
        "feat/x",
        "-m",
        "feat/x, rewritten by hand",
    ]);
    let x_new = commit_at(&lab, "feat/x");
    assert_ne!(x_old, x_new, "fixture: the rewrite moved `feat/x`");
    let p = compose(&lab, &["integration", "feat/x"], |_| {});
    assert_eq!(publish(&lab), p, "fixture: P is the published commit");
    let recorded = knives_release(&lab, &home, &["cut"]);
    let event = newest_event(&home);
    assert!(
        went_ahead(&recorded) && event.evidence.first() == Some(&p.as_str().to_owned()),
        "fixture: a plain cut records P: {}",
        both(&recorded)
    );
    (lab, home, p, [x_old, x_new], b)
}

#[test]
fn a_kept_member_a_member_parent_rewrites_is_dropped_with_that_parent() {
    // Given: [`a_member_rewritten_by_hand_over_its_carrier`].
    let (lab, home, _p, [x_old, x_new], b) = a_member_rewritten_by_hand_over_its_carrier();

    // When: `drop feat/x` runs over P.
    let dropped = knives_release(&lab, &home, &["drop", "feat/x", "--why", "withdrawn"]);
    let out = both(&dropped);

    // Then: `X_old`, the member P keeps, is read as `X_new`, the member
    // parent that rewrites it, so the drop removes both: the edit's one
    // member parent is `feat/b`, and its tree lacks `x.txt`.
    assert!(dropped.status.success(), "{out}");
    let edit = newest_event(&home);
    assert_edit_at_integration(&lab, &edit);
    assert_eq!(
        recorded_member_parents(&edit),
        std::slice::from_ref(&b),
        "{edit:?}"
    );
    let parents = release_parents(&lab, "integration");
    assert!(
        !parents.contains(&x_old) && !parents.contains(&x_new),
        "{parents:?}"
    );
    assert!(!has_file(&lab, "integration", "x.txt"), "{edit:?}");
}

#[test]
fn a_drop_made_again_after_a_branch_built_on_the_member_stays_a_drop() {
    // Given: W0, the first cut of `feat/m` and `feat/n`, pushed; then E1,
    // `drop feat/m`; E2, `include feat/m-next`, a branch built on `feat/m`;
    // E3, `drop feat/m-next`; then releases.md's fast-forward recipe, which
    // gives A3 the member `feat/n` and W0 as carrier, adopts it and pushes it.
    let lab = Lab::new();
    lab.branch("feat/m", "m.txt", "m one\nm two\n");
    lab.branch("feat/n", "n.txt", "n\n");
    let m = commit_at(&lab, "feat/m");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    let e1 = knives_release(&lab, &home, &["drop", "feat/m", "--why", "withdrawn"]);
    assert!(e1.status.success(), "fixture: E1: {}", both(&e1));
    commit_on(&lab, "feat/m-next", "feat/m", "m-next.txt");
    let e2 = knives_release(&lab, &home, &["include", "feat/m-next"]);
    assert!(e2.status.success(), "fixture: E2: {}", both(&e2));
    let e3 = knives_release(&lab, &home, &["drop", "feat/m-next", "--why", "withdrawn"]);
    assert!(e3.status.success(), "fixture: E3: {}", both(&e3));
    let a3 = recipe_publish(&lab, &home);
    let before = entries(&home).len();

    // When: a plain cut runs.
    let refused = knives_release(&lab, &home, &["cut"]);
    let out = both(&refused);

    // Then: E3 removes again what E2 brought back, so `feat/m` is still
    // removed for A3: the cut is refused, naming `feat/m` a drop that
    // `--allow-drop` states, and writes nothing.
    assert_eq!(refused.status.code(), Some(3), "{out}");
    let stated = format!("--allow-drop {}", m.short());
    assert!(
        out.lines()
            .any(|line| line.starts_with("  name each drop: ") && line.contains(&stated)),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");

    // When: the cut with `--allow-drop <feat/m>`.
    let recorded = knives_release(&lab, &home, &["cut", "--allow-drop", m.short()]);
    let out = both(&recorded);

    // Then: A3 is recorded, naming `feat/m` dropped and no line of it lost,
    // and not keeping it as a member.
    assert!(went_ahead(&recorded), "{out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&a3.as_str().to_owned()),
        "{out}"
    );
    assert!(records_dropped(&event, &m), "{event:?}");
    assert!(!records_lost(&event, &m), "{event:?}");
    assert!(!records_member(&event, &m), "{event:?}");
}

#[test]
fn the_plan_over_a_recorded_release_of_plain_commits_measures_a_branch_as_include_does() {
    // Given: [`plain_release_of_two_members`]; then [`delta_merging_alpha`],
    // a local branch whose merge joins `feat/alpha`, a member P's record
    // keeps through its carrier W0.
    let (lab, home, _, [alpha, _]) = plain_release_of_two_members();
    delta_merging_alpha(&lab);

    // When: the plan runs; then `include feat/delta` runs.
    let plan = knives_release(&lab, &home, &[]);
    let out = both(&plan);
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);

    // Then: `include` takes `feat/delta`, and the plan measures it the same
    // way, against the members P keeps: it tells nobody to rebase
    // `feat/delta` off the trunk, and names no commit of `feat/alpha` as one
    // the release does not carry.
    assert!(
        included.status.success(),
        "include takes feat/delta: {}",
        both(&included)
    );
    assert!(
        !out.lines()
            .any(|line| line.contains("feat/delta") && line.contains("rebase it off the trunk")),
        "{out}"
    );
    assert!(!not_carried(&out).contains(&alpha.short()), "{out}");
}

#[test]
fn a_kept_member_the_trunk_holds_is_no_member_of_an_advance_or_the_plan() {
    // Given: [`a_landed_member_retired_by_rebase`].
    let (lab, home, _a1, land) = a_landed_member_retired_by_rebase();

    // When: the plan runs over A1.
    let plan = knives_release(&lab, &home, &[]);
    let out = both(&plan);

    // Then: `feat/land` has landed: the trunk holds it, so it is no member of
    // the release in hand, and the plan names neither `feat/land` nor its
    // commit in any line.
    assert!(
        !out.contains("feat/land") && !out.contains(land.short()),
        "{out}"
    );

    // Given: a new commit on `feat/alpha`, past A1's member parent.
    commit_files(
        &lab,
        "feat/alpha",
        "feat/alpha",
        &[("alpha-next.txt", "alpha next\n")],
    );

    // When: `advance feat/alpha` runs over A1.
    let advanced = knives_release(&lab, &home, &["advance", "feat/alpha"]);
    let out = both(&advanced);

    // Then: the advance composes afresh from the members of the release in
    // hand, which `feat/land` is not: the edit neither merges it nor lists it
    // as a member parent.
    assert!(advanced.status.success(), "{out}");
    let edit = newest_event(&home);
    assert_edit_at_integration(&lab, &edit);
    assert!(!recorded_member_parents(&edit).contains(&land), "{edit:?}");
    assert!(
        !release_parents(&lab, "integration").contains(&land),
        "{edit:?}"
    );
}

#[test]
fn a_kept_member_a_member_parent_rewrites_is_read_as_that_parent_by_include_and_the_plan() {
    // Given: [`a_member_rewritten_by_hand_over_its_carrier`].
    let (lab, home, _p, [x_old, x_new], b) = a_member_rewritten_by_hand_over_its_carrier();

    // When: the plan runs over P.
    let plan = knives_release(&lab, &home, &[]);
    let out = both(&plan);

    // Then: `X_old`, the member P keeps, is read as `X_new`, the member
    // parent that rewrites it, so the plan names `X_old`'s commit in no line.
    assert!(!out.contains(x_old.short()), "{out}");

    // Given: `feat/y`, a new member that merges nothing.
    let y = commit_files(&lab, "feat/y", "main@origin", &[("y.txt", "y\n")]);

    // When: `include feat/y` runs over P.
    let included = knives_release(&lab, &home, &["include", "feat/y"]);
    let out = both(&included);

    // Then: the edit's member parents are `X_new`, `feat/b` and `feat/y`, and
    // `X_old` is no parent of it.
    assert!(included.status.success(), "{out}");
    let edit = newest_event(&home);
    assert_edit_at_integration(&lab, &edit);
    let mut members = vec![x_new, b, y];
    members.sort();
    assert_eq!(recorded_member_parents(&edit), members, "{edit:?}");
    assert!(
        !release_parents(&lab, "integration").contains(&x_old),
        "{edit:?}"
    );
}

/// W0, the first cut of `feat/m` (`m one`, `m two`) and `feat/n`, pushed;
/// then E1, `drop feat/m`; E2, `include feat/m-next`, a branch built on
/// `feat/m`; E3, `drop feat/m-next`; then releases.md's fast-forward recipe,
/// which gives A3 the member `feat/n` and W0 as carrier, adopts it and pushes
/// it; then the cut with `--allow-drop <feat/m>`, which records A3 with
/// `feat/m` dropped. Returns the lab, its home and the commits of `feat/m`,
/// `feat/m-next` and `feat/n`.
fn a_member_dropped_again_after_a_branch_built_on_it() -> (Lab, tempfile::TempDir, [CommitId; 3]) {
    let lab = Lab::new();
    lab.branch("feat/m", "m.txt", "m one\nm two\n");
    lab.branch("feat/n", "n.txt", "n\n");
    let m = commit_at(&lab, "feat/m");
    let n = commit_at(&lab, "feat/n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    let e1 = knives_release(&lab, &home, &["drop", "feat/m", "--why", "withdrawn"]);
    assert!(e1.status.success(), "fixture: E1: {}", both(&e1));
    let m_next = commit_on(&lab, "feat/m-next", "feat/m", "m-next.txt");
    let e2 = knives_release(&lab, &home, &["include", "feat/m-next"]);
    assert!(e2.status.success(), "fixture: E2: {}", both(&e2));
    let e3 = knives_release(&lab, &home, &["drop", "feat/m-next", "--why", "withdrawn"]);
    assert!(e3.status.success(), "fixture: E3: {}", both(&e3));
    let a3 = recipe_publish(&lab, &home);
    let recorded = knives_release(&lab, &home, &["cut", "--allow-drop", m.short()]);
    let event = newest_event(&home);
    assert!(
        went_ahead(&recorded) && event.evidence.first() == Some(&a3.as_str().to_owned()),
        "fixture: the cut with `--allow-drop <feat/m>` records A3: {}",
        both(&recorded)
    );
    (lab, home, [m, m_next, n])
}

#[test]
fn a_member_dropped_again_is_no_member_of_the_next_include_or_the_plan() {
    // Given: [`a_member_dropped_again_after_a_branch_built_on_it`].
    let (lab, home, [m, m_next, n]) = a_member_dropped_again_after_a_branch_built_on_it();

    // When: the plan runs over A3.
    let plan = knives_release(&lab, &home, &[]);
    let out = both(&plan);

    // Then: `feat/m`, dropped by E1 and again by E3, is no member of the
    // release in hand: no line names `feat/m` as a branch, nor its commit.
    // Each word is read whole, so `feat/m-next`, a local branch of its own,
    // is not `feat/m`.
    assert!(!out.contains(m.short()), "{out}");
    let between_words = |c: char| !(c.is_alphanumeric() || matches!(c, '/' | '-' | '_'));
    let mut words = out.split(between_words);
    assert!(!words.any(|word| word == "feat/m"), "{out}");

    // Given: `feat/y`, a new member that merges nothing.
    let y = commit_files(&lab, "feat/y", "main@origin", &[("y.txt", "y\n")]);

    // When: `include feat/y` runs over A3.
    let included = knives_release(&lab, &home, &["include", "feat/y"]);
    let out = both(&included);

    // Then: the edit's member parents are `feat/n` and `feat/y`, and neither
    // `feat/m` nor `feat/m-next` is a parent of it.
    assert!(included.status.success(), "{out}");
    let edit = newest_event(&home);
    assert_edit_at_integration(&lab, &edit);
    let mut members = vec![n, y];
    members.sort();
    assert_eq!(recorded_member_parents(&edit), members, "{edit:?}");
    let parents = release_parents(&lab, "integration");
    assert!(
        !parents.contains(&m) && !parents.contains(&m_next),
        "{parents:?}"
    );
}

#[test]
fn a_member_dropped_again_stays_out_of_an_advance() {
    // Given: [`a_member_dropped_again_after_a_branch_built_on_it`]; then a
    // new commit on `feat/n`, past A3's member parent.
    let (lab, home, [m, m_next, _n]) = a_member_dropped_again_after_a_branch_built_on_it();
    let moved = commit_files(&lab, "feat/n", "feat/n", &[("n.txt", "n\nn two\n")]);

    // When: `advance feat/n` runs over A3.
    let advanced = knives_release(&lab, &home, &["advance", "feat/n"]);
    let out = both(&advanced);

    // Then: the advance composes afresh from the members of the release in
    // hand, `feat/n` alone: the edit's one member parent is `feat/n`'s new
    // tip, and neither `feat/m` nor `feat/m-next` is a member parent or a
    // parent of it.
    assert!(advanced.status.success(), "{out}");
    let edit = newest_event(&home);
    assert_edit_at_integration(&lab, &edit);
    let members = recorded_member_parents(&edit);
    assert_eq!(members, std::slice::from_ref(&moved), "{edit:?}");
    assert!(
        !members.contains(&m) && !members.contains(&m_next),
        "{edit:?}"
    );
    let parents = release_parents(&lab, "integration");
    assert!(
        !parents.contains(&m) && !parents.contains(&m_next),
        "{parents:?}"
    );
}

#[test]
fn a_member_brought_back_through_a_carrier_is_no_drop_of_a_release_published_on_it() {
    // Given: [`member_brought_back_by_a_branch_built_on_it`] where
    // `feat/alpha-next` lacks only `alpha two`, a line that A already
    // lacked, E2 pushed; then `feat/z`, a new member off the trunk, and P,
    // published by hand as a merge of E2, its carrier, and `feat/z`, so P
    // lacks `alpha two` too.
    let (lab, home, e2, alpha) = member_brought_back_by_a_branch_built_on_it(false);
    commit_files(&lab, "feat/z", "main@origin", &[("z.txt", "z\n")]);
    let p = compose(&lab, &[e2.as_str(), "feat/z"], |_| {});
    assert_eq!(publish(&lab), p, "fixture: P is the published commit");

    // When: a plain cut runs.
    let recorded = knives_release(&lab, &home, &["cut"]);
    let out = both(&recorded);

    // Then: `feat/alpha-next`, which E2 lists, is a kept member of P through
    // its carrier E2: the trunk does not hold it, and no member parent of P
    // rewrites it. So it still brings `feat/alpha` back for P: `feat/alpha`
    // is no drop, and is read line by line against A, which already lacked
    // `alpha two`. The cut records P, keeps `feat/alpha` a member, and names
    // it neither dropped nor lost.
    assert!(went_ahead(&recorded), "{out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&p.as_str().to_owned()),
        "{out}"
    );
    assert!(records_member(&event, &alpha), "{event:?}");
    assert!(!records_dropped(&event, &alpha), "{event:?}");
    assert!(!records_lost(&event, &alpha), "{event:?}");
}

#[test]
fn a_carrier_member_that_a_member_parent_rewrites_brings_no_dropped_member_back() {
    // Given: W0, the first cut of `feat/m` (`m one`, `m two`) and `feat/n`,
    // pushed; then E1, `drop feat/m`; E2, `include feat/x`, a branch built
    // on `feat/m` (`X_old`), pushed; then `feat/x` rewritten by hand off
    // `feat/m` onto the trunk (`X_new`, the same change, so a rewrite that
    // stands for `X_old`); then P, published by hand as a merge of E2, its
    // carrier, and `X_new`, with `m.txt` taken out.
    let lab = Lab::new();
    lab.branch("feat/m", "m.txt", "m one\nm two\n");
    lab.branch("feat/n", "n.txt", "n\n");
    let m = commit_at(&lab, "feat/m");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    let e1 = knives_release(&lab, &home, &["drop", "feat/m", "--why", "withdrawn"]);
    assert!(e1.status.success(), "fixture: E1: {}", both(&e1));
    let x_old = commit_on(&lab, "feat/x", "feat/m", "x.txt");
    let included = knives_release(&lab, &home, &["include", "feat/x"]);
    assert!(
        included.status.success(),
        "fixture: E2: {}",
        both(&included)
    );
    let e2 = publish(&lab);
    lab.jj_work(["rebase", "-r", "feat/x", "-d", "main@origin"]);
    let x_new = commit_at(&lab, "feat/x");
    let checkout = lab.work_path();
    assert_eq!(
        lab.revision(checkout, x_new.as_str(), "change_id"),
        lab.revision(checkout, x_old.as_str(), "change_id"),
        "fixture: X_new is a rewrite of X_old, the same change"
    );
    let holds_m = knives::jj::Repo::open(checkout)
        .expect("open work checkout")
        .is_ancestor(&m, &x_new);
    assert!(
        matches!(holds_m, Ok(false)),
        "fixture: X_new's history does not hold `feat/m`: {holds_m:?}"
    );
    // The rebase moved the local `integration` too, off `X_old`; the publish
    // remote still holds E2, the commit P merges.
    let rebased = commit_at(&lab, "integration");
    let p = compose(&lab, &[e2.as_str(), x_new.as_str()], |work| {
        std::fs::remove_file(work.join("m.txt")).expect("remove m.txt");
    });
    if rebased != e2 {
        lab.jj_work(["abandon", rebased.as_str()]);
    }
    assert_eq!(publish(&lab), p, "fixture: P is the published commit");
    assert!(
        !has_file(&lab, p.as_str(), "m.txt"),
        "fixture: P lacks `m.txt`"
    );
    let before = entries(&home).len();

    // When: a plain cut runs.
    let refused = knives_release(&lab, &home, &["cut"]);
    let out = both(&refused);

    // Then: `X_old`, which E2 lists, is a candidate kept member of P, but
    // P's member parent `X_new` rewrites it, so it is read as `X_new`, whose
    // history does not hold `feat/m`: it brings nothing back, and a
    // carrier's ancestry alone cancels no drop. So `feat/m` is still a drop
    // for P: the cut is refused, naming `feat/m` a drop that `--allow-drop`
    // states, and writes nothing.
    assert_eq!(refused.status.code(), Some(3), "{out}");
    let stated = format!("--allow-drop {}", m.short());
    assert!(
        out.lines()
            .any(|line| line.starts_with("  name each drop: ") && line.contains(&stated)),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");
}

// ---------------------------------------------------------------------------
// The drop rule over the members of the release being checked
// ---------------------------------------------------------------------------

#[test]
fn a_member_brought_back_through_the_carrier_of_a_release_of_two_plain_commits_is_no_drop() {
    // Given: [`member_brought_back_by_a_branch_built_on_it`] where
    // `feat/alpha-next` lacks only `alpha two`, a line that A already
    // lacked, E2 pushed; then P, published by hand as two commits of one
    // parent each on E2 (`c1`, which adds `fix-one.txt`, then P, which adds
    // `fix-two.txt`), the head of `fix/two`, and tagged: a release of plain
    // commits whose carrier is E2.
    let (lab, home, e2, alpha) = member_brought_back_by_a_branch_built_on_it(false);
    let c1 = commit_files(&lab, "fix/one", e2.as_str(), &[("fix-one.txt", "one\n")]);
    let p = commit_files(&lab, "fix/two", "fix/one", &[("fix-two.txt", "two\n")]);
    lab.jj_work(["bookmark", "delete", "fix/one"]);
    lab.jj_work(["bookmark", "set", "integration", "-r", p.as_str()]);
    assert_eq!(publish(&lab), p, "fixture: P is the published commit");
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", p.as_str()]);
    assert_eq!(
        release_parents(&lab, c1.as_str()),
        std::slice::from_ref(&e2),
        "fixture: `c1`'s one parent is E2"
    );
    assert_eq!(
        release_parents(&lab, p.as_str()),
        std::slice::from_ref(&c1),
        "fixture: P's one parent is `c1`"
    );

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: P's members are those of E2, its carrier, and `feat/alpha-next`,
    // a member parent of E2, holds `feat/alpha` in its history: E1's removal
    // is no drop for P. The cut names no drop to state and goes ahead with no
    // `--allow-drop`; it records P as a release of plain commits on E2, and
    // names `feat/alpha` neither dropped nor lost.
    assert!(!out.contains("name each drop:"), "{out}");
    assert!(went_ahead(&cut), "{out}");
    let event = newest_event(&home);
    assert!(event.text.starts_with("cut integration as"), "{event:?}");
    assert_eq!(
        event.evidence.first(),
        Some(&p.as_str().to_owned()),
        "{out}"
    );
    assert!(records_carrier(&event, &e2), "{event:?}");
    assert!(!records_dropped(&event, &alpha), "{event:?}");
    assert!(!records_lost(&event, &alpha), "{event:?}");
}

#[test]
fn a_member_brought_back_by_a_member_parent_the_release_holds_as_a_rewrite_is_no_drop() {
    // Given: [`member_brought_back_by_a_branch_built_on_it`] where
    // `feat/alpha-next` (`B`) lacks only `alpha two`, a line that A already
    // lacked, E2 pushed; then `B` reworded by hand (`B_new`, the same parent
    // and tree: a rewrite that stands for `B`); then P, published by hand as
    // a merge of E2, its carrier, and `B_new`.
    let (lab, home, e2, alpha) = member_brought_back_by_a_branch_built_on_it(false);
    let b_old = commit_at(&lab, "feat/alpha-next");
    lab.jj_work([
        "describe",
        "-r",
        "feat/alpha-next",
        "-m",
        "feat/alpha-next, reworded by hand",
    ]);
    let b_new = commit_at(&lab, "feat/alpha-next");
    let checkout = lab.work_path();
    assert_ne!(b_old, b_new, "fixture: the reword moved `feat/alpha-next`");
    assert_eq!(
        lab.revision(checkout, b_new.as_str(), "change_id"),
        lab.revision(checkout, b_old.as_str(), "change_id"),
        "fixture: B_new is a rewrite of B, the same change"
    );
    assert_eq!(
        release_parents(&lab, b_new.as_str()),
        std::slice::from_ref(&alpha),
        "fixture: B_new's one parent is `feat/alpha`, B's"
    );
    assert_eq!(
        lab.jj_work_output([
            "diff",
            "--from",
            b_old.as_str(),
            "--to",
            b_new.as_str(),
            "--summary",
        ]),
        "",
        "fixture: B_new has B's tree"
    );
    let holds_alpha = knives::jj::Repo::open(checkout)
        .expect("open work checkout")
        .is_ancestor(&alpha, &b_new);
    assert!(
        matches!(holds_alpha, Ok(true)),
        "fixture: B_new's history holds `feat/alpha`: {holds_alpha:?}"
    );
    // The reword moved the local `integration` too, off `B`; the publish
    // remote still holds E2, the commit P merges.
    let rebased = commit_at(&lab, "integration");
    let p = compose(&lab, &[e2.as_str(), b_new.as_str()], |_| {});
    if rebased != e2 {
        lab.jj_work(["abandon", rebased.as_str()]);
    }
    assert_eq!(publish(&lab), p, "fixture: P is the published commit");
    assert_eq!(
        release_parents(&lab, "integration"),
        [e2, b_new],
        "fixture: P's parents are E2 and B_new"
    );

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: `B`, which E2 lists, is read as `B_new`, the member parent of P
    // that rewrites it, and `B_new` holds `feat/alpha` in its history: E1's
    // removal is no drop for P. The cut names no drop to state and goes ahead
    // with no `--allow-drop`; it records P, and names `feat/alpha` neither
    // dropped nor lost.
    assert!(!out.contains("name each drop:"), "{out}");
    assert!(went_ahead(&cut), "{out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&p.as_str().to_owned()),
        "{out}"
    );
    assert!(!records_dropped(&event, &alpha), "{event:?}");
    assert!(!records_lost(&event, &alpha), "{event:?}");
}

/// W0, the first cut of `feat/alpha` and `feat/k` (K, `k one`, `k two`) on
/// the trunk T0, pushed; then P, published by hand as a merge of W0, its
/// carrier, and `feat/gamma`, new, and recorded by a plain cut, which keeps
/// `feat/alpha` and K, the carrier's members that P does not merge. Returns
/// the lab, its home, T0, P and [`feat/alpha`, K].
fn alpha_and_k_kept_through_the_carrier()
-> (Lab, tempfile::TempDir, CommitId, CommitId, [CommitId; 2]) {
    let lab = Lab::new();
    let t0 = commit_at(&lab, "main@upstream");
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/k", "k.txt", "k one\nk two\n");
    let (alpha, k) = (commit_at(&lab, "feat/alpha"), commit_at(&lab, "feat/k"));
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    let parents = release_parents(&lab, "integration");
    assert!(
        parents.len() == 2 && parents.contains(&alpha) && parents.contains(&k),
        "fixture: W0 merges `feat/alpha` and K: {parents:?}"
    );
    let w0 = publish(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let p = compose(&lab, &[w0.as_str(), "feat/gamma"], |_| {});
    assert_eq!(publish(&lab), p, "fixture: P is the published commit");
    let recorded = knives_release(&lab, &home, &["cut"]);
    let event = newest_event(&home);
    assert!(
        went_ahead(&recorded)
            && event.evidence.first() == Some(&p.as_str().to_owned())
            && records_carrier(&event, &w0)
            && records_member(&event, &alpha)
            && records_member(&event, &k),
        "fixture: a plain cut records P on W0, keeping `feat/alpha` and K: {}\n{event:?}",
        both(&recorded)
    );
    (lab, home, t0, p, [alpha, k])
}

/// Whether `revision` of the work checkout holds `commit` in its history.
fn reaches(lab: &Lab, revision: &str, commit: &CommitId) -> bool {
    knives::jj::Repo::open(lab.work_path())
        .expect("open work checkout")
        .is_ancestor(commit, &commit_at(lab, revision))
        .expect("read the history")
}

/// P2, published by hand as a merge of `p`, its carrier, and `feat/z`, a new
/// member off `base` whose history does not hold `kept`, so that P2 holds
/// `kept` only through its carrier. Its commit.
fn p2_merging_p_and_feat_z(lab: &Lab, p: &CommitId, base: &CommitId, kept: &CommitId) -> CommitId {
    let z = commit_files(lab, "feat/z", base.as_str(), &[("z.txt", "z\n")]);
    assert!(
        !reaches(lab, z.as_str(), kept),
        "fixture: `feat/z` does not hold {}",
        kept.short()
    );
    let p2 = compose(lab, &[p.as_str(), "feat/z"], |_| {});
    assert_eq!(publish(lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        release_parents(lab, "integration"),
        [p.clone(), z],
        "fixture: P2's parents are P and `feat/z`"
    );
    p2
}

#[test]
fn a_kept_member_that_only_another_trunk_view_reaches_stays_a_member_and_no_drop() {
    // Given: [`alpha_and_k_kept_through_the_carrier`]; then the fork's own
    // `main` on origin merges K, while the upstream trunk, the registry's
    // trunk, does not reach it; then [`p2_merging_p_and_feat_z`] with
    // `feat/z` off T0: P2, published by hand as a merge of P, its carrier,
    // and `feat/z`, a new member, so that P2 holds K only through its
    // carrier; then `feat/delta`, a new member off T0 that merges nothing.
    let (lab, home, t0, p, [_alpha, k]) = alpha_and_k_kept_through_the_carrier();
    lab.jj_work([
        "new",
        "-r",
        "main@origin",
        "-r",
        k.as_str(),
        "-m",
        "the fork's main merges feat/k",
    ]);
    lab.jj_work(["bookmark", "set", "main", "-r", "@"]);
    lab.jj_work(["new", "-r", t0.as_str()]);
    lab.push_branch("main");
    lab.fetch_work();
    assert!(
        reaches(&lab, "main@origin", &k),
        "fixture: origin's `main` reaches K"
    );
    assert!(
        !reaches(&lab, "main@upstream", &k),
        "fixture: the upstream trunk does not reach K"
    );
    let p2 = p2_merging_p_and_feat_z(&lab, &p, &t0, &k);
    commit_files(&lab, "feat/delta", t0.as_str(), &[("delta.txt", "delta\n")]);

    // When: a plain cut runs.
    let cut_p2 = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut_p2);

    // Then: P2's base, the trunk commit its members are read from, does not
    // hold K, whatever origin's `main` holds: K, which P2 holds only through
    // its carrier, stays a member. The cut asks for no `--allow-drop` and
    // goes ahead; it records P2, keeps K as a member, and names K neither
    // dropped nor lost.
    assert!(!out.contains("--allow-drop"), "{out}");
    assert!(went_ahead(&cut_p2), "{out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&p2.as_str().to_owned()),
        "{out}"
    );
    assert!(records_member(&event, &k), "{event:?}");
    assert!(!records_dropped(&event, &k), "{event:?}");
    assert!(!records_lost(&event, &k), "{event:?}");

    // When: `include feat/delta` runs over P2.
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    let out = both(&included);

    // Then: K is still a member of P2, so the edit's recorded member parents
    // hold it.
    assert!(included.status.success(), "{out}");
    let edit = newest_event(&home);
    assert_edit_at_integration(&lab, &edit);
    assert!(recorded_member_parents(&edit).contains(&k), "{edit:?}");

    // When: releases.md's fast-forward recipe publishes the edit as A, an
    // adopt, and a plain cut runs.
    let a = recipe_publish(&lab, &home);
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: K, a member of A, is no drop: the cut names no drop to state and
    // goes ahead with no `--allow-drop`; it records A, and names K neither
    // dropped nor lost.
    assert!(!out.contains("name each drop:"), "{out}");
    assert!(went_ahead(&cut), "{out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&a.as_str().to_owned()),
        "{out}"
    );
    assert!(!records_dropped(&event, &k), "{event:?}");
    assert!(!records_lost(&event, &k), "{event:?}");
}

#[test]
fn a_kept_member_upstream_merged_after_the_base_stays_a_member_until_a_rebase() {
    // Given: [`alpha_and_k_kept_through_the_carrier`], on the trunk T0; then
    // upstream merges K by a merge commit as pull request #7, and no `knives
    // release rebase` runs, so P's base stays T0; then
    // [`p2_merging_p_and_feat_z`] with `feat/z` off T0: P2, published by
    // hand as a merge of P, its carrier, and `feat/z`, a new member, so that
    // P2 holds K only through its carrier; then `feat/delta`, a new member
    // off T0 that merges nothing.
    let (lab, home, t0, p, [_alpha, k]) = alpha_and_k_kept_through_the_carrier();
    lab.publish_pull("feat/k", 7);
    lab.merge_pull_with_merge_commit(7);
    assert!(
        reaches(&lab, "main@upstream", &k),
        "fixture: the upstream trunk reaches K"
    );
    assert!(
        !reaches(&lab, t0.as_str(), &k),
        "fixture: T0 does not reach K"
    );
    let p2 = p2_merging_p_and_feat_z(&lab, &p, &t0, &k);
    commit_files(&lab, "feat/delta", t0.as_str(), &[("delta.txt", "delta\n")]);

    // When: a plain cut runs.
    let cut_p2 = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut_p2);

    // Then: P2's base, T0, does not hold K, and the upstream merge after it
    // retires no member until a rebase moves the base past it: K, which P2
    // holds only through its carrier, stays a member. The cut asks for no
    // `--allow-drop` and goes ahead; it records P2, keeps K as a member, and
    // names K neither dropped nor lost.
    assert!(!out.contains("--allow-drop"), "{out}");
    assert!(went_ahead(&cut_p2), "{out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&p2.as_str().to_owned()),
        "{out}"
    );
    assert!(records_member(&event, &k), "{event:?}");
    assert!(!records_dropped(&event, &k), "{event:?}");
    assert!(!records_lost(&event, &k), "{event:?}");

    // When: `include feat/delta` runs over P2.
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    let out = both(&included);

    // Then: K is still a member of P2, so the edit's recorded member parents
    // hold it.
    assert!(included.status.success(), "{out}");
    let edit = newest_event(&home);
    assert_edit_at_integration(&lab, &edit);
    assert!(recorded_member_parents(&edit).contains(&k), "{edit:?}");

    // When: releases.md's fast-forward recipe publishes the edit as A, an
    // adopt, and a plain cut runs.
    let a = recipe_publish(&lab, &home);
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: K, a member of A, is no drop: the cut names no drop to state and
    // goes ahead with no `--allow-drop`; it records A, and names K neither
    // dropped nor lost.
    assert!(!out.contains("name each drop:"), "{out}");
    assert!(went_ahead(&cut), "{out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&a.as_str().to_owned()),
        "{out}"
    );
    assert!(!records_dropped(&event, &k), "{event:?}");
    assert!(!records_lost(&event, &k), "{event:?}");
}

/// Record an edit event of `commit` on `integration` in `home`'s ledger with
/// knives' own `Scribe` and `Draft`, in the shape an older knives wrote an
/// `include` of `included`: `parents` are its recorded parents in order, each
/// with its branch, and an empty branch names a parent with no label at all,
/// as that older knives listed the earlier write it composed on, with no
/// carrier label.
fn append_older_include_event(
    lab: &Lab,
    home: &tempfile::TempDir,
    (commit, included): (&CommitId, &str),
    parents: &[(&str, CommitId)],
) {
    let opened = knives::jj::Repo::open(lab.work_path()).expect("open work checkout");
    let change = opened
        .change_id_of(commit.as_str())
        .expect("change id of the included commit");
    let mut evidence = vec![commit.as_str().to_owned()];
    let mut recorded = Vec::new();
    let mut provenance = Vec::new();
    for (branch, parent) in parents {
        evidence.push(parent.as_str().to_owned());
        let (label, branches) = if branch.is_empty() {
            (parent.short().to_owned(), Vec::new())
        } else {
            ((*branch).to_owned(), vec![(*branch).to_owned()])
        };
        recorded.push(knives::ledger::RecordedParent {
            commit: parent.as_str().to_owned(),
            branches,
        });
        provenance.push((label, parent.clone()));
    }
    let text = format!(
        "edited integration as {} (change {}) with {} parent(s): included {included}; \
         parents: {}",
        commit.short(),
        change.short(),
        provenance.len(),
        knives::release_model::members_event_text(&provenance)
    );
    knives::ledger::Scribe::new(
        knives::ledger::Ledger::at(home.path().join("ledger").join("demo")),
        knives::ids::UpstreamName::new("demo"),
        lab.work_path().to_owned(),
        "fixture".to_owned(),
    )
    .record(&knives::ledger::Draft {
        evidence,
        parents: recorded,
        ..knives::ledger::Draft::event(Some("integration"), text, None)
    })
    .expect("append include event");
}

/// [`published_over_the_first_cut`]: P, a merge of W0, its carrier, and
/// `feat/gamma`, without `alpha two` and recorded by
/// [`cut_allowing_loss_fixture`] where `p_without_alpha_two`, else whole and
/// recorded by a plain cut. Then `feat/delta`, a new member that merges
/// nothing, and E1, `include feat/delta` as an older knives wrote it: its
/// commit composed by hand as a merge of W0, `feat/gamma` and `feat/delta`
/// whose `alpha.txt` lacks `alpha two`, set as `integration` and recorded by
/// [`append_older_include_event`] with W0 among its parents with no carrier
/// label. Asserts that P's record keeps `feat/alpha` through W0. Returns the
/// lab, its home, [W0, E1] and [`feat/alpha`, `feat/gamma`, `feat/delta`].
fn older_include_over_a_kept_member(
    p_without_alpha_two: bool,
) -> (Lab, tempfile::TempDir, [CommitId; 2], [CommitId; 3]) {
    let p_alpha_txt = if p_without_alpha_two {
        "alpha one\n"
    } else {
        "alpha one\nalpha two\n"
    };
    let (lab, home, p, gamma) = published_over_the_first_cut(|work| {
        std::fs::write(work.join("alpha.txt"), p_alpha_txt).expect("write alpha.txt");
    });
    let alpha = commit_at(&lab, "feat/alpha");
    let w0 = release_parents(&lab, p.as_str())
        .first()
        .cloned()
        .expect("P's first parent");
    assert_eq!(
        release_parents(&lab, p.as_str()),
        [w0.clone(), gamma.clone()],
        "fixture: P's parents are W0 and `feat/gamma`"
    );
    assert_eq!(
        lab::file_at_revision(&lab, p.as_str(), "alpha.txt"),
        p_alpha_txt,
        "fixture: P's `alpha.txt`"
    );
    if p_without_alpha_two {
        let recorded = cut_allowing_loss_fixture(&lab, &home, "review: alpha two is withdrawn");
        assert_eq!(recorded, p, "fixture: the cut records P");
    } else {
        let recorded = knives_release(&lab, &home, &["cut"]);
        assert!(went_ahead(&recorded), "fixture: {}", both(&recorded));
    }
    let p_record = newest_event(&home);
    assert!(
        p_record.evidence.first() == Some(&p.as_str().to_owned())
            && records_carrier(&p_record, &w0),
        "fixture: the cut records P on W0: {p_record:?}"
    );
    assert!(
        records_member(&p_record, &alpha),
        "P's record keeps `feat/alpha` through its carrier W0: {p_record:?}"
    );
    lab.branch("feat/delta", "delta.txt", "delta\n");
    let delta = commit_at(&lab, "feat/delta");
    let e1 = compose(&lab, &[w0.as_str(), "feat/gamma", "feat/delta"], |work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("write alpha.txt");
    });
    assert_eq!(
        release_parents(&lab, "integration"),
        [w0.clone(), gamma.clone(), delta.clone()],
        "fixture: E1's parents are W0, `feat/gamma` and `feat/delta`"
    );
    assert_eq!(
        lab::file_at_revision(&lab, "integration", "alpha.txt"),
        "alpha one\n",
        "fixture: E1's `alpha.txt` lacks `alpha two`"
    );
    append_older_include_event(
        &lab,
        &home,
        (&e1, "feat/delta"),
        &[
            ("", w0.clone()),
            ("feat/gamma", gamma.clone()),
            ("feat/delta", delta.clone()),
        ],
    );
    let include = newest_event(&home);
    let w0_unlabelled = include
        .parents
        .iter()
        .any(|parent| parent.commit == w0.as_str() && parent.branches.is_empty());
    assert!(
        include.text.contains(": included feat/delta; parents: ")
            && include.evidence.first() == Some(&e1.as_str().to_owned())
            && w0_unlabelled,
        "fixture: E1 is recorded as an include whose parents list W0 with no label: {include:?}"
    );
    (lab, home, [w0, e1], [alpha, gamma, delta])
}

#[test]
fn a_member_kept_through_a_carrier_an_older_include_lists_unlabelled_is_no_drop() {
    // Given: [`older_include_over_a_kept_member`] with P without `alpha
    // two`: P's record keeps `feat/alpha` through its carrier W0 and already
    // lacks `alpha two`; and E1, the older `include feat/delta`, which keeps
    // P's `alpha.txt` and whose unlabelled parent W0 holds `feat/alpha`.
    let (lab, home, _, [alpha, _, _]) = older_include_over_a_kept_member(true);

    // When: releases.md's fast-forward recipe publishes E1 as A, an adopt,
    // and a plain cut runs.
    let a = recipe_publish(&lab, &home);
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: E1's member parent W0 holds `feat/alpha`, so E1 did not leave it
    // out, and A, which did, is no edit: `feat/alpha` is no drop. The cut
    // names no drop to state and goes ahead with no waiver; it records A,
    // keeps `feat/alpha` a member, and names it neither dropped nor lost.
    assert!(!out.contains("name each drop"), "{out}");
    assert!(went_ahead(&cut), "{out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&a.as_str().to_owned()),
        "{out}"
    );
    assert!(records_member(&event, &alpha), "{event:?}");
    assert!(!records_dropped(&event, &alpha), "{event:?}");
    assert!(!records_lost(&event, &alpha), "{event:?}");
}

#[test]
fn an_unproven_drop_names_the_later_edit_that_left_the_member_out() {
    // Given: [`older_include_over_a_kept_member`] with P whole: P's record
    // keeps `feat/alpha` through its carrier W0 and holds both its lines;
    // E1, the older `include feat/delta`, takes `alpha two` out, and its
    // unlabelled parent W0 still holds `feat/alpha`. Then `feat/x`, a branch
    // off the trunk, and E2, `include feat/x`; E3, `drop feat/x`;
    // releases.md's fast-forward recipe, which adopts A and pushes it; a
    // second clone, which fetches A; then `feat/x` pushed, which that clone
    // does not fetch.
    let (lab, home, [_w0, e1], [alpha, _, _]) = older_include_over_a_kept_member(false);
    lab.branch("feat/x", "x.txt", "x\n");
    let x = commit_at(&lab, "feat/x");
    let included = knives_release(&lab, &home, &["include", "feat/x"]);
    assert!(
        included.status.success(),
        "fixture: E2: {}",
        both(&included)
    );
    let e2 = commit_at(&lab, "integration");
    assert!(
        release_parents(&lab, "integration").contains(&x),
        "fixture: E2 merges `feat/x`"
    );
    let dropped = knives_release(&lab, &home, &["drop", "feat/x", "--why", "withdrawn"]);
    assert!(dropped.status.success(), "fixture: E3: {}", both(&dropped));
    assert!(
        !release_parents(&lab, "integration").contains(&x),
        "fixture: E3 leaves out `feat/x`"
    );
    let a = recipe_publish(&lab, &home);
    let a_alpha_txt = if has_file(&lab, a.as_str(), "alpha.txt") {
        lab::file_at_revision(&lab, a.as_str(), "alpha.txt")
    } else {
        String::new()
    };
    assert!(
        !a_alpha_txt.contains("alpha two"),
        "fixture: A lacks `alpha two`: {a_alpha_txt:?}"
    );
    let clone = fresh_clone(&lab, "without-feat-x");
    lab.push_branch("feat/x");
    let holds = |commit: &CommitId| {
        knives::jj::Repo::open(&clone)
            .expect("open second clone")
            .resolve_commit(commit.as_str())
            .is_ok()
    };
    assert!(
        holds(&a) && !holds(&x),
        "fixture: the second clone holds A and not `feat/x`'s commit"
    );
    let before = entries(&home).len();
    let stated = ["cut", "--allow-drop", alpha.short()];

    // When: a plain cut runs in the second clone, then the cut with
    // `--allow-drop <feat/alpha>`.
    let refused = release_in(&lab, &home, &clone, &["cut"]);
    let out = both(&refused);
    let refused_stated = release_in(&lab, &home, &clone, &stated);
    let stated_out = both(&refused_stated);

    // Then: E1 did not leave `feat/alpha` out, since its member parent W0
    // holds it, and whether E2 did needs `feat/x`'s history, which the clone
    // does not hold. The plain cut is refused: it names E2 as the write whose
    // member parent `feat/x` must be fetched, names `feat/x`'s commit and its
    // fetch, names E1 nowhere, and does not say that E2 removed
    // `feat/alpha`. `--allow-drop` does not waive it: that cut is refused
    // too. Nothing is written.
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.lines()
            .any(|line| line.contains(e2.short()) && line.contains(x.short())),
        "{out}"
    );
    assert!(
        out.lines()
            .any(|line| line.contains("fetch") && line.contains(x.short())),
        "{out}"
    );
    assert!(!out.contains(e1.short()), "{out}");
    assert!(
        out.lines()
            .filter(|line| line.contains(e2.short()))
            .all(|line| !line.contains("removed")),
        "{out}"
    );
    assert_eq!(refused_stated.status.code(), Some(3), "{stated_out}");
    assert_eq!(entries(&home).len(), before, "{out}\n{stated_out}");

    // When: the second clone fetches `feat/x`, and the cut with
    // `--allow-drop <feat/alpha>` runs again.
    lab.jj_at(&clone, ["git", "fetch", "--all-remotes"]);
    assert!(holds(&x), "fixture: the second clone fetched `feat/x`");
    let recorded = release_in(&lab, &home, &clone, &stated);
    let out = both(&recorded);

    // Then: `feat/x`'s history does not hold `feat/alpha`, so E2, an edit,
    // left it out: it is a drop, which `--allow-drop` states. A is recorded,
    // naming `feat/alpha` dropped.
    assert!(went_ahead(&recorded), "{out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&a.as_str().to_owned()),
        "{out}"
    );
    assert!(records_dropped(&event, &alpha), "{event:?}");
}

/// W0, the first cut of `feat/alpha`, pushed; then `include feat/beta` and
/// releases.md's fast-forward recipe, which adopts A1 on W0 and pushes it,
/// and A1 tagged: a published release whose one record is the recipe's
/// adopt, which is no cut event; then P2, published by hand as a merge of A1
/// and `feat/gamma`, and tagged. Returns the lab, its home, A1 and P2.
fn a_release_published_on_an_adopt_no_cut_records() -> (Lab, tempfile::TempDir, CommitId, CommitId)
{
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let included = knives_release(&lab, &home, &["include", "feat/beta"]);
    assert!(
        included.status.success(),
        "fixture: include feat/beta: {}",
        both(&included)
    );
    let a1 = recipe_publish(&lab, &home);
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", a1.as_str()]);
    assert!(
        newest_event(&home)
            .text
            .starts_with("edited integration as"),
        "fixture: A1's one record is the recipe's adopt"
    );
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let p2 = compose(&lab, &[a1.as_str(), "feat/gamma"], |_| {});
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    lab.jj_work(["tag", "set", "v1.0.0-int.2", "-r", p2.as_str()]);
    (lab, home, a1, p2)
}

#[test]
fn at_records_a_published_release_whose_one_record_is_an_adopt() {
    // Given: [`a_release_published_on_an_adopt_no_cut_records`]: A1 is the
    // newest recorded write, by its adopt, and no cut event records it.
    let (lab, home, a1, _p2) = a_release_published_on_an_adopt_no_cut_records();

    // When: `cut --at A1` runs.
    let recorded = knives_release(&lab, &home, &["cut", "--at", a1.as_str()]);
    let out = both(&recorded);

    // Then: an adopt is no record of a release, so the cut writes a cut
    // event at A1.
    assert_ne!(recorded.status.code(), Some(3), "{out}");
    let event = newest_event(&home);
    assert!(event.text.starts_with("cut integration as"), "{event:?}");
    assert_eq!(
        event.evidence.first(),
        Some(&a1.as_str().to_owned()),
        "{event:?}"
    );

    // When (control): `cut --at A1` runs again, now that a cut event
    // records A1.
    let before = entries(&home).len();
    let again = knives_release(&lab, &home, &["cut", "--at", a1.as_str()]);
    let out = both(&again);

    // Then: it is refused, says A1 is already recorded, and writes nothing.
    assert_eq!(again.status.code(), Some(3), "{out}");
    assert!(out.contains("is already recorded"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn the_plain_cut_of_a_release_on_an_adopt_records_it_after_the_at_record() {
    // Given: [`a_release_published_on_an_adopt_no_cut_records`]: A1 is the
    // newest recorded write, by its adopt, and no cut event records it; P2,
    // a merge of A1 and `feat/gamma`, is published and tagged.
    let (lab, home, a1, p2) = a_release_published_on_an_adopt_no_cut_records();

    // When: `cut --at A1` runs.
    let at_a1 = knives_release(&lab, &home, &["cut", "--at", a1.as_str()]);
    let out = both(&at_a1);

    // Then: it is not refused, and records A1.
    assert_ne!(at_a1.status.code(), Some(3), "{out}");
    assert_eq!(
        newest_event(&home).evidence.first(),
        Some(&a1.as_str().to_owned()),
        "{out}"
    );

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: it goes ahead and records P2, the later release, naming A1 as
    // the previous recorded cut.
    assert!(went_ahead(&cut), "{out}");
    assert_eq!(
        newest_event(&home).evidence.first(),
        Some(&p2.as_str().to_owned()),
        "{out}"
    );
    let previous = format!("previous recorded cut integration was {}", a1.short());
    assert!(out.contains(&previous), "{out}");

    // When (control): `cut --at A1` runs once more, now that a cut event
    // records A1 and P2 is recorded on it.
    let before = entries(&home).len();
    let again = knives_release(&lab, &home, &["cut", "--at", a1.as_str()]);
    let out = both(&again);

    // Then: it is refused, says A1 is already recorded, and writes nothing.
    assert_eq!(again.status.code(), Some(3), "{out}");
    assert!(out.contains("is already recorded"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

/// W0, the first cut of `feat/alpha` (`alpha one`, `alpha two`), pushed;
/// then `include feat/beta` (E), unpublished; then releases.md's
/// fast-forward recipe, as [`recipe_publish`] runs it, which builds A1 from
/// E's parents and W0, with `alpha two` taken out of `alpha.txt` by hand
/// before its adopt; A1 pushed and tagged: a published release whose one
/// record is that adopt; then P2, published by hand as a merge of A1 and
/// `feat/gamma`, and tagged. Returns the lab, its home, W0, E, A1 and P2.
fn a_release_on_an_adopt_that_lost_a_line_no_cut_records() -> (Lab, tempfile::TempDir, [CommitId; 4])
{
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    let w0 = publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let included = knives_release(&lab, &home, &["include", "feat/beta"]);
    assert!(
        included.status.success(),
        "fixture: include feat/beta: {}",
        both(&included)
    );
    lab.fetch_work();
    let old = commit_at(&lab, "integration@origin");
    let e = commit_at(&lab, "integration");
    let mut args: Vec<String> = vec!["rebase".into(), "-r".into(), "integration".into()];
    for parent in release_parents(&lab, "integration") {
        args.extend(["-d".into(), parent.as_str().to_owned()]);
    }
    args.extend(["-d".into(), old.as_str().to_owned()]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    lab::jj_in(lab.work_path(), &args);
    lab.jj_work(["restore", "--from", e.as_str(), "--into", "integration"]);
    lab::edit_by_hand(&lab, "integration", &[("alpha.txt", "alpha one\n")]);
    let why = format!(
        "fast-forward of {} onto the published head {}, with alpha two taken out by hand",
        e.as_str(),
        old.as_str()
    );
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", why.as_str()],
    );
    // `adopt` records A1 and exits 1 for its finding: a line of `feat/alpha`
    // absent from a file the baseline left without a conflict.
    let out = both(&adopted);
    assert!(
        matches!(adopted.status.code(), Some(0 | 1))
            && out.contains("as the newest write of integration"),
        "fixture: the recipe's adopt: {out}"
    );
    let a1 = publish(&lab);
    assert_eq!(
        release_parents(&lab, "integration").last(),
        Some(&old),
        "fixture: the recipe puts the published head last"
    );
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", a1.as_str()]);
    assert!(
        newest_event(&home)
            .text
            .starts_with("edited integration as"),
        "fixture: A1's one record is the recipe's adopt"
    );
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let p2 = compose(&lab, &[a1.as_str(), "feat/gamma"], |_| {});
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    lab.jj_work(["tag", "set", "v1.0.0-int.2", "-r", p2.as_str()]);
    (lab, home, [w0, e, a1, p2])
}

#[test]
fn at_reads_a_release_whose_one_record_is_an_adopt_against_the_write_before_it() {
    // Given: [`a_release_on_an_adopt_that_lost_a_line_no_cut_records`]: A1
    // is the newest recorded write, by its adopt, and no cut event records
    // it; W0, the newest recorded write in A1's history, holds `alpha two`
    // of the recorded member `feat/alpha`, E is no ancestor of A1, and A1
    // lacks `alpha two`.
    let (lab, home, [w0, e, a1, p2]) = a_release_on_an_adopt_that_lost_a_line_no_cut_records();
    let w0_alpha = lab.jj_work_output(["file", "show", "-r", w0.as_str(), "alpha.txt"]);
    assert!(w0_alpha.contains("alpha two"), "fixture: {w0_alpha}");
    assert!(
        !reaches(&lab, a1.as_str(), &e),
        "fixture: E is an ancestor of A1"
    );
    let a1_alpha = lab.jj_work_output(["file", "show", "-r", a1.as_str(), "alpha.txt"]);
    assert!(!a1_alpha.contains("alpha two"), "fixture: {a1_alpha}");
    let before = entries(&home).len();

    // When: `cut --at A1` runs with no `--allow-loss`.
    let refused = knives_release(&lab, &home, &["cut", "--at", a1.as_str()]);
    let out = both(&refused);

    // Then: A1 is read against W0, never against its own adopt: the cut is
    // refused for `alpha two`, `alpha.txt:2`, and writes nothing.
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("alpha.txt:2"), "{out}");
    assert!(out.contains("alpha two"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");

    // When: `cut --at A1` runs with `--allow-loss`.
    let reason = "review: alpha two withdrawn";
    let recorded = knives_release(
        &lab,
        &home,
        &["cut", "--at", a1.as_str(), "--allow-loss", reason],
    );
    let out = both(&recorded);

    // Then: it records the loss at A1, with its reason.
    assert!(went_ahead(&recorded), "{out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&a1.as_str().to_owned()),
        "{event:?}"
    );
    assert!(event.text.contains("alpha.txt:2"), "{event:?}");
    assert!(
        event.text.contains(&format!("; why lost: {reason}")),
        "{event:?}"
    );

    // When: a plain cut runs, with no `--allow-loss`.
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: it goes ahead and records P2, charging `alpha two` no more: its
    // event names no `alpha.txt`.
    assert!(went_ahead(&cut), "{out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&p2.as_str().to_owned()),
        "{out}"
    );
    assert!(!event.text.contains("alpha.txt"), "{event:?}");
}

/// The trunk, R, `feat/b` and `feat/c` of
/// [`a_release_that_resolves_members_on_two_bases`], built by its steps, and
/// `feat/zeta`, one commit on the trunk that adds `zeta.txt` and leaves
/// `shared.txt` as the trunk has it; W0, the first cut of `feat/b` and
/// `feat/c`, and of `feat/zeta` too where `zeta_in_w0`, pushed; `feat/gamma`,
/// as that fixture builds it; then P, published by hand as a merge of W0, its
/// carrier, `feat/gamma` and, unless `zeta_in_w0`, `feat/zeta`, that resolves
/// the conflict in `shared.txt` to [`KEPT_RELEASE`], and recorded by a plain
/// cut ([`record_by_a_plain_cut`]). Returns the lab, its home, P and the
/// commits of `feat/b`, `feat/c` and `feat/zeta`.
fn a_release_that_resolves_members_beside_zeta(
    zeta_in_w0: bool,
) -> (Lab, tempfile::TempDir, CommitId, [CommitId; 3]) {
    let lab = lab::trunk_with(&[("shared.txt", KEPT_TRUNK)]);
    let r = commit_files(&lab, "kept-base", "main@origin", &[("shared.txt", KEPT_R)]);
    lab.jj_work(["bookmark", "forget", "kept-base"]);
    let b = commit_files(
        &lab,
        "feat/b",
        r.as_str(),
        &[("shared.txt", KEPT_B), ("b.txt", "b\n")],
    );
    let c = commit_files(
        &lab,
        "feat/c",
        r.as_str(),
        &[("shared.txt", KEPT_C), ("c.txt", "c\n")],
    );
    let add_zeta = || commit_files(&lab, "feat/zeta", "main@origin", &[("zeta.txt", "zeta\n")]);
    let early_zeta = zeta_in_w0.then(add_zeta);
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    let w0 = newest_event(&home);
    assert!(
        went_ahead(&first)
            && lab::conflicts_of(&lab, "integration").is_empty()
            && records_member(&w0, &b)
            && records_member(&w0, &c)
            && early_zeta.iter().all(|zeta| records_member(&w0, zeta)),
        "fixture: the first cut merges its members cleanly and lists each: {}",
        both(&first)
    );
    publish(&lab);
    commit_files(
        &lab,
        "feat/gamma",
        "main@origin",
        &[("shared.txt", KEPT_GAMMA), ("gamma.txt", "gamma\n")],
    );
    let zeta = early_zeta.unwrap_or_else(add_zeta);
    let parents: &[&str] = if zeta_in_w0 {
        &["integration", "feat/gamma"]
    } else {
        &["integration", "feat/gamma", "feat/zeta"]
    };
    compose(&lab, parents, |work| {
        std::fs::write(work.join("shared.txt"), KEPT_RELEASE).expect("write shared.txt");
    });
    let published = publish(&lab);
    record_by_a_plain_cut(&lab, &home, &published);
    (lab, home, published, [b, c, zeta])
}

/// Record `published`, P of [`a_release_that_resolves_members_on_two_bases`]
/// or [`a_release_that_resolves_members_beside_zeta`], by a plain cut, which
/// goes ahead since P's resolution of `shared.txt` loses no line: it exits 0,
/// its event is a cut whose first evidence is P, and `shared.txt` at P is
/// [`KEPT_RELEASE`].
fn record_by_a_plain_cut(lab: &Lab, home: &tempfile::TempDir, published: &CommitId) {
    let recorded = knives_release(lab, home, &["cut"]);
    assert_eq!(
        recorded.status.code(),
        Some(0),
        "fixture: a plain cut records P: {}",
        both(&recorded)
    );
    let event = newest_event(home);
    assert!(
        event.text.starts_with("cut integration as")
            && event.evidence.first() == Some(&published.as_str().to_owned()),
        "fixture: a plain cut records P: {event:?}"
    );
    assert_eq!(
        lab::file_at_revision(lab, published.as_str(), "shared.txt"),
        KEPT_RELEASE,
        "fixture: P keeps its resolution of shared.txt"
    );
}

/// Assert that `dropped`, the output of `drop feat/zeta` over P of
/// [`a_release_that_resolves_members_beside_zeta`], went through and removed
/// `zeta`, `feat/zeta`'s commit: no member parent of the edit's event is
/// `zeta`, and `zeta.txt` is gone from `integration`; and that it leaves no
/// file for a person: `shared.txt`, which `feat/zeta` does not change, is
/// still P's resolution.
fn assert_zeta_dropped_keeping_the_resolution(
    lab: &Lab,
    home: &tempfile::TempDir,
    zeta: &CommitId,
    dropped: &std::process::Output,
) {
    let out = both(dropped);
    assert!(dropped.status.success(), "{out}");
    assert!(
        !recorded_member_parents(&newest_event(home)).contains(zeta),
        "{out}"
    );
    assert!(!has_file(lab, "integration", "zeta.txt"), "{out}");
    assert_eq!(
        lab::conflicts_of(lab, "integration"),
        Vec::<String>::new(),
        "{out}"
    );
    assert_eq!(
        lab::file_at_revision(lab, "integration", "shared.txt"),
        KEPT_RELEASE,
        "{out}"
    );
}

#[test]
fn a_drop_of_a_member_parent_that_leaves_the_resolved_file_keeps_the_resolution() {
    // Given (control): [`a_release_that_resolves_members_beside_zeta`] with
    // `feat/zeta` a parent of P: P merges `feat/gamma` and `feat/zeta` over
    // its carrier W0, of `feat/b` and `feat/c`, and resolves `shared.txt`,
    // which `feat/zeta` leaves as the trunk has it.
    let (lab, home, _p, [_, _, zeta]) = a_release_that_resolves_members_beside_zeta(false);

    // When: `drop feat/zeta` runs over P.
    let dropped = knives_release(&lab, &home, &["drop", "feat/zeta", "--why", "withdrawn"]);

    // Then: it removes `feat/zeta` and leaves no file for a person:
    // `shared.txt` is still P's resolution.
    assert_zeta_dropped_keeping_the_resolution(&lab, &home, &zeta, &dropped);
}

#[test]
fn a_drop_of_a_member_that_leaves_the_resolved_file_keeps_the_resolution() {
    // Given: [`a_release_that_resolves_members_beside_zeta`] with `feat/zeta`
    // in W0: P merges `feat/gamma` over its carrier W0, of `feat/b`, `feat/c`
    // and `feat/zeta`, and resolves `shared.txt`, which `feat/zeta` leaves as
    // the trunk has it. P's record keeps the three through W0 and lists
    // `feat/zeta` after `feat/b` and `feat/c`, as an include's new parents
    // list the new member last.
    let (lab, home, _p, [b, c, zeta]) = a_release_that_resolves_members_beside_zeta(true);
    let event = newest_event(&home);
    assert!(
        records_member(&event, &b) && records_member(&event, &c) && records_member(&event, &zeta),
        "{event:?}"
    );
    let at = |member: &CommitId| event.evidence.iter().position(|e| e == member.as_str());
    assert!(at(&zeta) > at(&b) && at(&zeta) > at(&c), "{event:?}");

    // When: `drop feat/zeta` runs over P.
    let dropped = knives_release(&lab, &home, &["drop", "feat/zeta", "--why", "withdrawn"]);

    // Then: it removes `feat/zeta` and leaves no file for a person:
    // `shared.txt` is still P's resolution.
    assert_zeta_dropped_keeping_the_resolution(&lab, &home, &zeta, &dropped);
}

/// W0, the first cut of `feat/alpha` and `feat/beta`, which both add
/// `shared.txt`, so the cut leaves it conflicted; the conflict resolved by
/// hand to `alpha` then `beta` and adopted as A1, a fix by hand, pushed; then
/// `include feat/delta`, which adds `delta.txt`, and releases.md's
/// fast-forward recipe, which adopts A2 and pushes it. A2 holds A1's
/// `shared.txt` as it is: it is the file's reference, and the fix is held
/// there. Returns the lab, its home, A1 and A2.
fn a_fix_by_hand_held_by_a_later_write() -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "shared.txt", "alpha\n");
    lab.branch("feat/beta", "shared.txt", "beta\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        went_ahead(&first)
            && lab::conflicts_of(&lab, "integration") == vec!["shared.txt".to_owned()],
        "fixture: the first cut leaves shared.txt conflicted: {}",
        both(&first)
    );
    lab.jj_work(["edit", "integration"]);
    std::fs::write(lab.work_path().join("shared.txt"), "alpha\nbeta\n").expect("resolve");
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopted = knives_release(
        &lab,
        &home,
        &[
            "adopt",
            "integration",
            "--why",
            "fixture: shared.txt resolved by hand",
        ],
    );
    assert!(
        adopted.status.success(),
        "fixture: the adopt of the resolution: {}",
        both(&adopted)
    );
    let a1 = publish(&lab);
    lab.branch("feat/delta", "delta.txt", "delta\n");
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(
        included.status.success(),
        "fixture: include feat/delta: {}",
        both(&included)
    );
    let a2 = recipe_publish(&lab, &home);
    assert_eq!(
        lab::file_at_revision(&lab, a2.as_str(), "shared.txt"),
        "alpha\nbeta\n",
        "fixture: A2 holds A1's fix as it is"
    );
    (lab, home, a1, a2)
}

#[test]
fn a_release_whose_member_adds_a_line_beside_a_fix_by_hand_carries_that_fix() {
    // Given: [`a_fix_by_hand_held_by_a_later_write`]; then `feat/gamma`, one
    // commit on A1 that adds `gamma` to `shared.txt` after the fix's lines
    // and adds `gamma.txt`; then P2, published by hand as a merge of A2, its
    // carrier, and `feat/gamma`. P2's `shared.txt` is the reference's file
    // with `feat/gamma`'s change on top: every line of the fix is there.
    let (lab, home, a1, _a2) = a_fix_by_hand_held_by_a_later_write();
    commit_files(
        &lab,
        "feat/gamma",
        a1.as_str(),
        &[
            ("shared.txt", "alpha\nbeta\ngamma\n"),
            ("gamma.txt", "gamma\n"),
        ],
    );
    compose(&lab, &["integration", "feat/gamma"], |_| {});
    let p2 = publish(&lab);
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "shared.txt"),
        "alpha\nbeta\ngamma\n",
        "fixture: P2 holds the fix with gamma's line on top"
    );

    // When: a plain cut runs, with no `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: P2 carries A1's fix by hand, so the cut is not refused for it,
    // and it records P2.
    assert!(!out.contains("does not carry the fix by hand"), "{out}");
    assert!(went_ahead(&cut), "{out}");
    assert_eq!(
        newest_event(&home).evidence.first(),
        Some(&p2.as_str().to_owned()),
        "{out}"
    );
}

/// Tag `p2` as `v1.0.0-int.1`; add `feat/epsilon` (`epsilon.txt`); compose
/// P3 as a hand merge of `p2` and `feat/epsilon`, publish it, and tag it as
/// `v1.0.0-int.2`. Returns P3.
fn publish_tagged_p3(lab: &Lab, p2: &CommitId) -> CommitId {
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", p2.as_str()]);
    lab.branch("feat/epsilon", "epsilon.txt", "epsilon\n");
    let p3 = compose(lab, &[p2.as_str(), "feat/epsilon"], |_| {});
    assert_eq!(publish(lab), p3, "fixture: P3 is the published commit");
    lab.jj_work(["tag", "set", "v1.0.0-int.2", "-r", p3.as_str()]);
    p3
}

/// Assert that `cut` went ahead, wrote a cut event whose first evidence is
/// `p2`, and named no fix as dropped in either its output or that event.
fn assert_recorded_carrying_fix(
    cut: &std::process::Output,
    home: &tempfile::TempDir,
    p2: &CommitId,
) {
    let out = both(cut);
    assert!(!out.contains("does not carry the fix by hand"), "{out}");
    assert!(went_ahead(cut), "{out}");
    assert!(!out.contains("without the fix by hand"), "{out}");
    let event = newest_event(home);
    assert!(event.text.starts_with("cut integration as"), "{event:?}");
    assert_eq!(
        event.evidence.first(),
        Some(&p2.as_str().to_owned()),
        "{out}"
    );
    assert!(!event.text.contains("without the fix by hand"), "{event:?}");
    assert!(!event.text.contains("fix by hand"), "{event:?}");
}

/// Assert that `refused` exited 3 as not carrying a fix by hand at `file`.
/// Returns both streams.
fn assert_refused_for_the_fix_at(refused: &std::process::Output, file: &str) -> String {
    let out = both(refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("does not carry the fix by hand"), "{out}");
    assert!(out.contains(file), "{out}");
    out
}

/// The first line of `out` that holds `refusing to cut`.
fn refusing_line(out: &str) -> &str {
    out.lines()
        .find(|line| line.contains("refusing to cut"))
        .unwrap_or_else(|| panic!("no `refusing to cut` line:\n{out}"))
}

/// Run `git merge-file -p <current> <base> <other>` in a scratch directory,
/// returning its exit code and stdout.
fn git_merge_file(current: &str, base: &str, other: &str) -> (Option<i32>, String) {
    let dir = tempfile::tempdir().expect("create merge-file scratch");
    let current_path = dir.path().join("current");
    let base_path = dir.path().join("base");
    let other_path = dir.path().join("other");
    std::fs::write(&current_path, current).expect("write current");
    std::fs::write(&base_path, base).expect("write base");
    std::fs::write(&other_path, other).expect("write other");
    let output = std::process::Command::new("git")
        .arg("merge-file")
        .arg("-p")
        .arg(&current_path)
        .arg(&base_path)
        .arg(&other_path)
        .output()
        .expect("run git merge-file");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

#[test]
fn a_release_whose_member_adds_a_line_beside_a_fix_by_hand_is_recorded_by_at() {
    // Given: [`a_fix_by_hand_held_by_a_later_write`] and `feat/gamma` (adds
    // `gamma` to `shared.txt` after the fix's lines and adds `gamma.txt`); P2,
    // a hand merge of A2 and `feat/gamma`, published and tagged; P3, a hand
    // merge of P2 and `feat/epsilon`, published and tagged.
    let (lab, home, a1, a2) = a_fix_by_hand_held_by_a_later_write();
    commit_files(
        &lab,
        "feat/gamma",
        a1.as_str(),
        &[
            ("shared.txt", "alpha\nbeta\ngamma\n"),
            ("gamma.txt", "gamma\n"),
        ],
    );
    let p2 = compose(&lab, &[a2.as_str(), "feat/gamma"], |_| {});
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "shared.txt"),
        "alpha\nbeta\ngamma\n",
        "fixture: P2 holds the fix with gamma's line on top"
    );
    publish_tagged_p3(&lab, &p2);

    // When: `cut --at P2` runs, with no `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut", "--at", p2.as_str()]);

    // Then: P2 carries A1's fix by hand, so the cut goes ahead, records P2,
    // and names no fix as dropped in either output or event.
    assert_recorded_carrying_fix(&cut, &home, &p2);
}

/// The trunk holds `notes.txt` (`1` to `9`); `feat/alpha` adds `alpha.txt`
/// alone; W0, its cut, pushed; `5` changed to `five` in `notes.txt` by hand
/// and adopted as A1, pushed; `feat/delta` on the trunk adds
/// `eight and a half` after `8`; `include feat/delta` and the recipe's adopt
/// A2, pushed; `feat/gamma` on A2 adds `five and a half` after `five` and
/// `eight and three quarters` after `eight and a half`; P2, a hand merge of
/// A2 and `feat/gamma`, published and tagged, then P3 published and tagged.
/// Returns the lab, its home and `[A1, A2, P2]`.
fn a_fix_a_later_write_changed_beside_it() -> (Lab, tempfile::TempDir, [CommitId; 3]) {
    let lab = lab::trunk_with(&[("notes.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n")]);
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab::edit_by_hand(
        &lab,
        "integration",
        &[("notes.txt", "1\n2\n3\n4\nfive\n6\n7\n8\n9\n")],
    );
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: five by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the fix: {}",
        both(&adopted)
    );
    let a1 = publish(&lab);
    lab.branch(
        "feat/delta",
        "notes.txt",
        "1\n2\n3\n4\n5\n6\n7\n8\neight and a half\n9\n",
    );
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(
        included.status.success(),
        "fixture: include feat/delta: {}",
        both(&included)
    );
    let a2 = recipe_publish(&lab, &home);
    let gamma_notes = concat!(
        "1\n2\n3\n4\nfive\nfive and a half\n6\n7\n8\n",
        "eight and a half\neight and three quarters\n9\n",
    );
    commit_files(
        &lab,
        "feat/gamma",
        a2.as_str(),
        &[("notes.txt", gamma_notes)],
    );
    let p2 = compose(&lab, &[a2.as_str(), "feat/gamma"], |_| {});
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    publish_tagged_p3(&lab, &p2);
    (lab, home, [a1, a2, p2])
}

#[test]
fn a_fix_a_later_write_changed_beside_it_is_carried_through_its_reference_file() {
    // Given: [`a_fix_a_later_write_changed_beside_it`]: A1's fix changes `5`
    // to `five` in `notes.txt`; A2, the file's reference, adds
    // `eight and a half` after `8`; `feat/gamma` on A2 adds `five and a half`
    // after `five` and `eight and three quarters` after `eight and a half`;
    // P2 holds `feat/gamma`'s `notes.txt`, published and tagged, with P3 on
    // top.
    let (lab, home, [a1, a2, p2]) = a_fix_a_later_write_changed_beside_it();
    let adopted_expected = "1\n2\n3\n4\nfive\n6\n7\n8\n9\n";
    let reference_expected = "1\n2\n3\n4\nfive\n6\n7\n8\neight and a half\n9\n";
    let released_expected = concat!(
        "1\n2\n3\n4\nfive\nfive and a half\n6\n7\n8\n",
        "eight and a half\neight and three quarters\n9\n",
    );
    let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
    let reference_notes = lab::file_at_revision(&lab, a2.as_str(), "notes.txt");
    let released_notes = lab::file_at_revision(&lab, p2.as_str(), "notes.txt");
    let gamma_notes = lab::file_at_revision(&lab, "feat/gamma", "notes.txt");
    assert_eq!(adopted_notes, adopted_expected, "fixture: A1's notes.txt");
    assert_eq!(
        reference_notes, reference_expected,
        "fixture: A2's notes.txt"
    );
    assert_eq!(released_notes, released_expected, "fixture: P2's notes.txt");
    let (onto_adopted_code, onto_adopted) =
        git_merge_file(&adopted_notes, &reference_notes, &gamma_notes);
    assert_eq!(
        onto_adopted_code,
        Some(1),
        "fixture: merging feat/gamma onto A1's file conflicts: {onto_adopted}"
    );
    assert!(
        onto_adopted.contains("<<<<<<<") && onto_adopted.contains("eight and a half"),
        "fixture: the conflict onto A1's file is at `eight and a half`: {onto_adopted}"
    );
    let (onto_reference_code, onto_reference) =
        git_merge_file(&reference_notes, &reference_notes, &gamma_notes);
    assert_eq!(
        onto_reference_code,
        Some(0),
        "fixture: merging feat/gamma onto A2's file is clean: {onto_reference}"
    );
    assert_eq!(
        onto_reference, released_notes,
        "fixture: merging feat/gamma onto A2's file gives P2's file"
    );

    // When: `cut --at P2` runs, with no `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut", "--at", p2.as_str()]);

    // Then: P2's file is the reference's with `feat/gamma`'s change on top,
    // so P2 carries A1's fix: the cut goes ahead, records P2, and names no
    // fix as dropped.
    assert_recorded_carrying_fix(&cut, &home, &p2);
}

/// The trunk holds `u.txt` and `v.txt` (`1` to `9`); W0 cuts `feat/a`; A1
/// adopts `5 -> five` by hand in both files; `feat/p` on A1 changes `7` to
/// `seven` in `v.txt` and adds `p.txt`; `feat/q` on A1 adds `q.txt`; R, a
/// hand merge of A1, `feat/p` and `feat/q`, is published and recorded by a
/// plain cut with no waiver, so R is the reference of both files. Then M, a
/// merge of `feat/p` and `feat/q`, adds `five and a half` after `five` in
/// both files, and P2 is a published hand merge of R and M holding M's two
/// files. Returns the lab, its home and P2.
fn a_criss_cross_fix_release() -> (Lab, tempfile::TempDir, CommitId) {
    let base = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";
    let lab = lab::trunk_with(&[("u.txt", base), ("v.txt", base)]);
    lab.branch("feat/a", "a.txt", "a\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    let fixed = "1\n2\n3\n4\nfive\n6\n7\n8\n9\n";
    lab::edit_by_hand(&lab, "integration", &[("u.txt", fixed), ("v.txt", fixed)]);
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: five by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: adopt A1: {}",
        both(&adopted)
    );
    let a1 = publish(&lab);
    let v_seven = "1\n2\n3\n4\nfive\n6\nseven\n8\n9\n";
    commit_files(
        &lab,
        "feat/p",
        a1.as_str(),
        &[("v.txt", v_seven), ("p.txt", "p\n")],
    );
    commit_files(&lab, "feat/q", a1.as_str(), &[("q.txt", "q\n")]);
    let r = compose(&lab, &[a1.as_str(), "feat/p", "feat/q"], |_| {});
    assert_eq!(publish(&lab), r, "fixture: R is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, r.as_str(), "u.txt"),
        fixed,
        "fixture: R holds five in u.txt"
    );
    assert_eq!(
        lab::file_at_revision(&lab, r.as_str(), "v.txt"),
        v_seven,
        "fixture: R holds five and seven in v.txt"
    );
    let cut_r = knives_release(&lab, &home, &["cut"]);
    let cut_r_out = both(&cut_r);
    assert!(
        went_ahead(&cut_r),
        "fixture: R's cut goes ahead with no waiver: {cut_r_out}"
    );
    assert_eq!(
        newest_event(&home).evidence.first(),
        Some(&r.as_str().to_owned()),
        "fixture: R is recorded: {cut_r_out}"
    );
    let u_m = "1\n2\n3\n4\nfive\nfive and a half\n6\n7\n8\n9\n";
    let v_m = "1\n2\n3\n4\nfive\nfive and a half\n6\nseven\n8\n9\n";
    lab.jj_work(["new", "-r", "feat/p", "-r", "feat/q", "-m", "feat/m"]);
    std::fs::write(lab.work_path().join("u.txt"), u_m).expect("write u.txt");
    std::fs::write(lab.work_path().join("v.txt"), v_m).expect("write v.txt");
    lab.jj_work(["bookmark", "create", "feat/m", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let p2 = compose(&lab, &[r.as_str(), "feat/m"], |work| {
        std::fs::write(work.join("u.txt"), u_m).expect("write u.txt");
        std::fs::write(work.join("v.txt"), v_m).expect("write v.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "u.txt"),
        u_m,
        "fixture: P2 holds M's u.txt"
    );
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "v.txt"),
        v_m,
        "fixture: P2 holds M's v.txt"
    );
    (lab, home, p2)
}

#[test]
fn a_fix_whose_member_and_reference_have_two_common_ancestors_is_read_file_by_file() {
    // Given: [`a_criss_cross_fix_release`]: M and R have two best common
    // ancestors, `feat/p` and `feat/q`, the heads of M's base at each file.
    // `feat/q` changed neither file since A1, their own common base, so it
    // adds nothing to their merge: M's base is `feat/p`'s file at `v.txt`
    // and A1's at `u.txt`.
    let (lab, home, p2) = a_criss_cross_fix_release();

    // When: a plain cut runs, with no `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: at each file, M's change from that base merged onto R's file,
    // the reference's, is clean and gives P2's file, so P2 carries A1's fix
    // at both `u.txt` and `v.txt`: the cut goes ahead, records P2, and names
    // no fix as dropped.
    assert_recorded_carrying_fix(&cut, &home, &p2);
}

#[test]
fn a_member_whose_change_conflicts_with_the_reference_file_leaves_the_fix_uncarried() {
    // Given: [`a_fix_by_hand_held_by_a_later_write`]; then `feat/gamma`, one
    // commit on the trunk that adds `shared.txt` as `gamma`, so its change
    // and the reference's file, A2's, conflict there; then P2, published by
    // hand as a merge of A2 and `feat/gamma` with `shared.txt` resolved by
    // hand to `alpha`, `beta`, `gamma`.
    let (lab, home, _a1, a2) = a_fix_by_hand_held_by_a_later_write();
    lab.branch("feat/gamma", "shared.txt", "gamma\n");
    let resolved = "alpha\nbeta\ngamma\n";
    let p2 = compose(&lab, &[a2.as_str(), "feat/gamma"], |work| {
        std::fs::write(work.join("shared.txt"), resolved).expect("write shared.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "shared.txt"),
        resolved,
        "fixture: P2's shared.txt is resolved by hand"
    );
    let before = entries(&home);

    // When: a plain cut runs, with no `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: `feat/gamma`, a member the reference does not hold, changes
    // `shared.txt`, and its change does not merge cleanly onto the reference's
    // file, so no order of the members' changes is clean and knives cannot
    // read whether P2 carries A1's fix: the cut is refused as undecided,
    // naming `shared.txt` and `feat/gamma`, saying that `--allow-drop` does
    // not settle it, naming P2 in its first line, and recording nothing.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    for expected in [
        "conflict in every order",
        "shared.txt",
        "feat/gamma",
        "--allow-drop does not settle this",
    ] {
        assert!(out.contains(expected), "{expected}: {out}");
    }
    assert!(refusing_line(&out).contains(p2.short()), "{out}");
    assert_eq!(entries(&home), before, "{out}");
}

/// [`a_fix_by_hand_held_by_a_later_write`]; then `feat/gamma`, one commit on
/// A1 that adds `gamma` to `shared.txt` after the fix's lines and adds
/// `gamma.txt`; then P2, published by hand as a merge of A2 and `feat/gamma`
/// whose `shared.txt` is `alpha`, `beta`, `gamma`, `by hand`. The merge of
/// the reference's file, A2's, and `feat/gamma`'s change is clean, and gives
/// `alpha`, `beta`, `gamma`: another file than P2's. Returns the lab, its
/// home and P2.
fn a_release_with_a_line_by_hand_beside_the_fix() -> (Lab, tempfile::TempDir, CommitId) {
    let (lab, home, a1, a2) = a_fix_by_hand_held_by_a_later_write();
    commit_files(
        &lab,
        "feat/gamma",
        a1.as_str(),
        &[
            ("shared.txt", "alpha\nbeta\ngamma\n"),
            ("gamma.txt", "gamma\n"),
        ],
    );
    let by_hand = "alpha\nbeta\ngamma\nby hand\n";
    let p2 = compose(&lab, &[a2.as_str(), "feat/gamma"], |work| {
        std::fs::write(work.join("shared.txt"), by_hand).expect("write shared.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "shared.txt"),
        by_hand,
        "fixture: P2's shared.txt holds a line by hand"
    );
    (lab, home, p2)
}

#[test]
fn a_release_whose_file_is_not_the_merge_of_its_reference_and_member_leaves_the_fix_uncarried() {
    // Given: [`a_release_with_a_line_by_hand_beside_the_fix`]: P2's
    // `shared.txt` is `alpha`, `beta`, `gamma`, `by hand`, while the merge of
    // the reference's file and `feat/gamma`'s change gives `alpha`, `beta`,
    // `gamma`.
    let (lab, home, p2) = a_release_with_a_line_by_hand_beside_the_fix();
    let before = entries(&home).len();

    // When: a plain cut runs, with no `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: that merge is clean but gives another file than P2's, so P2 does
    // not carry A1's fix: the cut is refused for it at `shared.txt`, names
    // P2, and records nothing.
    let out = assert_refused_for_the_fix_at(&cut, "shared.txt");
    assert!(out.contains(p2.short()), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn an_at_refusal_names_the_commit_it_records() {
    // Given: [`a_release_with_a_line_by_hand_beside_the_fix`], P2 tagged;
    // then `feat/epsilon`, which adds `epsilon.txt`, and P3, published by
    // hand as a merge of P2 and `feat/epsilon`, and tagged: the publish
    // remote's commit is P3.
    let (lab, home, p2) = a_release_with_a_line_by_hand_beside_the_fix();
    let p3 = publish_tagged_p3(&lab, &p2);
    let before = entries(&home).len();

    // When: `cut --at P2` runs.
    let cut = knives_release(&lab, &home, &["cut", "--at", p2.as_str()]);

    // Then: P2 does not carry A1's fix, so the cut is refused for it at
    // `shared.txt`. The refusal names P2 in its first line, never says that
    // the re-run records P3 as it is, and records nothing.
    let out = assert_refused_for_the_fix_at(&cut, "shared.txt");
    assert_eq!(entries(&home).len(), before, "{out}");
    assert!(refusing_line(&out).contains(p2.short()), "{out}");
    let p3_as_it_is = format!("records {} as it is", p3.short());
    assert!(!out.contains(&p3_as_it_is), "{out}");
}

#[test]
fn a_plain_cut_refusal_names_the_published_commit_not_the_local_release() {
    // Given: [`a_fix_by_hand_held_by_a_later_write`]; `feat/gamma` on the
    // trunk adding `gamma.txt` alone; P2, a published hand merge of
    // `feat/alpha`, `feat/beta`, `feat/delta` and `feat/gamma` in that order
    // with no carrier parent and `shared.txt` set to `alpha`, `beta`,
    // `by hand`; L, a second merge of the same four parents in the same order
    // with P2's tree and another description, with local `integration` set to
    // L while the publish remote holds P2.
    let (lab, home, _a1, _a2) = a_fix_by_hand_held_by_a_later_write();
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let by_hand = "alpha\nbeta\nby hand\n";
    let parents = ["feat/alpha", "feat/beta", "feat/delta", "feat/gamma"];
    let p2 = compose(&lab, &parents, |work| {
        std::fs::write(work.join("shared.txt"), by_hand).expect("write shared.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "shared.txt"),
        by_hand,
        "fixture: P2's shared.txt holds a line by hand"
    );
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-r",
        "feat/delta",
        "-r",
        "feat/gamma",
        "-m",
        "integration, local release with P2's tree",
    ]);
    lab.jj_work(["restore", "--from", p2.as_str()]);
    lab.jj_work([
        "bookmark",
        "set",
        "integration",
        "-r",
        "@",
        "--allow-backwards",
    ]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let local = commit_at(&lab, "integration");
    assert_ne!(local, p2, "fixture: L is not P2");
    assert_eq!(
        commit_at(&lab, "integration@origin"),
        p2,
        "fixture: the publish remote holds P2"
    );
    assert_eq!(
        release_parents(&lab, local.as_str()),
        release_parents(&lab, p2.as_str()),
        "fixture: L's ordered parents are P2's"
    );
    assert_eq!(
        lab.jj_work_output([
            "diff",
            "--from",
            p2.as_str(),
            "--to",
            local.as_str(),
            "--summary",
        ]),
        "",
        "fixture: L's tree is P2's"
    );
    let before = entries(&home).len();

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: the cut selects P2, the commit the publish remote holds, and is
    // refused for A1's fix at `shared.txt`, not for an unknown release
    // parent; it records nothing, and its first line names P2 and not L.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(!out.contains("no parent of"), "{out}");
    assert!(out.contains("does not carry the fix by hand"), "{out}");
    assert!(out.contains("shared.txt"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
    let first_line = refusing_line(&out);
    assert!(first_line.contains(p2.short()), "{out}");
    assert!(!first_line.contains(local.short()), "{out}");
}

#[test]
fn a_release_whose_stacked_members_both_change_a_fix_file_carries_that_fix() {
    // Given: [`a_fix_by_hand_held_by_a_later_write`]; `feat/gamma`, one commit
    // on A1 that adds `gamma` to `shared.txt` after the fix's lines; and
    // `feat/gamma-two`, one commit on `feat/gamma` that adds `gamma two`
    // after `gamma`; then P2, published by hand as a merge of A2, its
    // carrier, `feat/gamma` and `feat/gamma-two`, and tagged, and P3
    // published on it and tagged. P2's `shared.txt` is the reference's file
    // with `feat/gamma`'s change, then `feat/gamma-two`'s on top of it: every
    // line of the fix is there.
    let (lab, home, a1, a2) = a_fix_by_hand_held_by_a_later_write();
    commit_files(
        &lab,
        "feat/gamma",
        a1.as_str(),
        &[
            ("shared.txt", "alpha\nbeta\ngamma\n"),
            ("gamma.txt", "gamma\n"),
        ],
    );
    commit_files(
        &lab,
        "feat/gamma-two",
        "feat/gamma",
        &[
            ("shared.txt", "alpha\nbeta\ngamma\ngamma two\n"),
            ("gamma-two.txt", "gamma two\n"),
        ],
    );
    let p2 = compose(&lab, &[a2.as_str(), "feat/gamma", "feat/gamma-two"], |_| {});
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "shared.txt"),
        "alpha\nbeta\ngamma\ngamma two\n",
        "fixture: P2 holds the fix with both members' lines on top"
    );
    publish_tagged_p3(&lab, &p2);

    // When: `cut --at P2` runs, with no `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut", "--at", p2.as_str()]);

    // Then: each member's change counts once, `feat/gamma-two`'s read from
    // `feat/gamma`'s tip, so P2 carries A1's fix by hand: the cut goes ahead,
    // records P2, and names no fix as dropped.
    assert_recorded_carrying_fix(&cut, &home, &p2);
}

#[test]
fn a_release_whose_file_is_not_the_merge_of_its_stacked_members_leaves_the_fix_uncarried() {
    // Given: [`a_fix_by_hand_held_by_a_later_write`]; `feat/gamma`, one commit
    // on A1 that adds `gamma` to `shared.txt` after the fix's lines; and
    // `feat/gamma-two`, one commit on `feat/gamma` that adds `gamma two`
    // after `gamma`; then P2, published by hand as a merge of A2, its
    // carrier, `feat/gamma` and `feat/gamma-two` whose `shared.txt` is
    // `alpha`, `beta`, `gamma`, `gamma two`, `by hand`, and tagged, and P3
    // published on it and tagged. The merge of the reference's file with each
    // member's change once is clean and gives `alpha`, `beta`, `gamma`,
    // `gamma two`: another file than P2's, though no member's line is lost.
    let (lab, home, a1, a2) = a_fix_by_hand_held_by_a_later_write();
    commit_files(
        &lab,
        "feat/gamma",
        a1.as_str(),
        &[
            ("shared.txt", "alpha\nbeta\ngamma\n"),
            ("gamma.txt", "gamma\n"),
        ],
    );
    commit_files(
        &lab,
        "feat/gamma-two",
        "feat/gamma",
        &[
            ("shared.txt", "alpha\nbeta\ngamma\ngamma two\n"),
            ("gamma-two.txt", "gamma two\n"),
        ],
    );
    let by_hand = "alpha\nbeta\ngamma\ngamma two\nby hand\n";
    let p2 = compose(
        &lab,
        &[a2.as_str(), "feat/gamma", "feat/gamma-two"],
        |work| {
            std::fs::write(work.join("shared.txt"), by_hand).expect("write shared.txt");
        },
    );
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "shared.txt"),
        by_hand,
        "fixture: P2's shared.txt holds both members' lines and a line by hand"
    );
    publish_tagged_p3(&lab, &p2);
    let before = entries(&home).len();

    // When: `cut --at P2` runs, with no `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut", "--at", p2.as_str()]);

    // Then: that merge is clean but gives another file than P2's, so P2 does
    // not carry A1's fix: the cut is refused for it at `shared.txt`, names P2
    // in its first line, and records nothing.
    let out = assert_refused_for_the_fix_at(&cut, "shared.txt");
    assert!(refusing_line(&out).contains(p2.short()), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_release_whose_stacked_member_merges_the_reference_carries_that_fix() {
    // Given: [`a_fix_by_hand_held_by_a_later_write`]; `feat/gamma`, one commit
    // on A1 that adds `gamma` to `shared.txt` after the fix's lines; then
    // `feat/gamma-two`, a merge of A2 and `feat/gamma` that adds `gamma two`
    // after `gamma`; then P2, published by hand as a merge of A2, its
    // carrier, `feat/gamma` and `feat/gamma-two`, and tagged, and P3
    // published on it and tagged. `feat/gamma-two`'s base at `shared.txt`
    // has two heads, A2 and `feat/gamma`, whose files differ by `gamma`; A2
    // changed nothing there since A1, their own common base, so their merge
    // is `feat/gamma`'s file.
    let (lab, home, a1, a2) = a_fix_by_hand_held_by_a_later_write();
    let gamma = commit_files(
        &lab,
        "feat/gamma",
        a1.as_str(),
        &[
            ("shared.txt", "alpha\nbeta\ngamma\n"),
            ("gamma.txt", "gamma\n"),
        ],
    );
    lab.jj_work([
        "new",
        "-r",
        a2.as_str(),
        "-r",
        "feat/gamma",
        "-m",
        "feat/gamma-two",
    ]);
    std::fs::write(
        lab.work_path().join("shared.txt"),
        "alpha\nbeta\ngamma\ngamma two\n",
    )
    .expect("write shared.txt");
    std::fs::write(lab.work_path().join("gamma-two.txt"), "gamma two\n")
        .expect("write gamma-two.txt");
    lab.jj_work(["bookmark", "create", "feat/gamma-two", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let gamma_two = commit_at(&lab, "feat/gamma-two");
    let p2 = compose(&lab, &[a2.as_str(), "feat/gamma", "feat/gamma-two"], |_| {});
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "shared.txt"),
        "alpha\nbeta\ngamma\ngamma two\n",
        "fixture: P2 holds the fix with both members' lines on top"
    );
    assert_eq!(
        knives::jj::Repo::open(lab.work_path())
            .expect("open work checkout")
            .parent_commits(p2.as_str())
            .expect("read P2's parents"),
        [a2, gamma, gamma_two],
        "fixture: P2 merges A2, feat/gamma and feat/gamma-two"
    );
    publish_tagged_p3(&lab, &p2);

    // When: `cut --at P2` runs, with no `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut", "--at", p2.as_str()]);

    // Then: `feat/gamma`'s change merged onto the reference's file, A2's,
    // then `feat/gamma-two`'s from that merged base, gives P2's file, so P2
    // carries A1's fix by hand: the cut goes ahead, records P2, and names no
    // fix as dropped.
    assert_recorded_carrying_fix(&cut, &home, &p2);
}

/// The trunk holds `u.txt` and `v.txt` (`1` to `9`, one per line); `feat/a`
/// adds `a.txt`; W0, its cut, pushed; `5` changed to `five` in both files by
/// hand and adopted as A1, pushed. `feat/p` and `feat/q`, each a commit on
/// the trunk, change `7` in `v.txt` to `seven-p` and to `seven-q` and add
/// `p.txt` and `q.txt`. R is written the way knives records such a release:
/// `include feat/p`, then `include feat/q`, which leaves `v.txt`
/// conflicted; the conflict resolved in place by hand to `five`, `seven-p`
/// then `seven-q` (with A1's `u.txt`), adopted and published. Then M, a
/// merge of `feat/p` and `feat/q`, adds `six and a half` after `6` in both
/// files, one unchanged line below the fix, and P2 is a published hand merge
/// of R and M that holds `five` and `six and a half` in both files. Returns
/// the lab, its home and P2.
fn a_conflicting_heads_fix_release() -> (Lab, tempfile::TempDir, CommitId) {
    let base = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";
    let lab = lab::trunk_with(&[("u.txt", base), ("v.txt", base)]);
    lab.branch("feat/a", "a.txt", "a\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    let fixed = "1\n2\n3\n4\nfive\n6\n7\n8\n9\n";
    lab::edit_by_hand(&lab, "integration", &[("u.txt", fixed), ("v.txt", fixed)]);
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: five by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: adopt A1: {}",
        both(&adopted)
    );
    publish(&lab);
    let v_p = "1\n2\n3\n4\n5\n6\nseven-p\n8\n9\n";
    commit_files(
        &lab,
        "feat/p",
        "main@origin",
        &[("v.txt", v_p), ("p.txt", "p\n")],
    );
    let v_q = "1\n2\n3\n4\n5\n6\nseven-q\n8\n9\n";
    commit_files(
        &lab,
        "feat/q",
        "main@origin",
        &[("v.txt", v_q), ("q.txt", "q\n")],
    );
    let included_p = knives_release(&lab, &home, &["include", "feat/p"]);
    assert!(
        went_ahead(&included_p),
        "fixture: include feat/p: {}",
        both(&included_p)
    );
    let included_q = knives_release(&lab, &home, &["include", "feat/q"]);
    assert!(
        went_ahead(&included_q)
            && lab::conflicts_of(&lab, "integration") == vec!["v.txt".to_owned()],
        "fixture: include feat/q leaves v.txt conflicted: {}",
        both(&included_q)
    );
    let v_r = "1\n2\n3\n4\nfive\n6\nseven-p\nseven-q\n8\n9\n";
    lab::edit_by_hand(&lab, "integration", &[("u.txt", fixed), ("v.txt", v_r)]);
    let adopted_r = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: v.txt by hand"],
    );
    assert!(
        went_ahead(&adopted_r),
        "fixture: adopt R: {}",
        both(&adopted_r)
    );
    let r = publish(&lab);
    for (file, content) in [("u.txt", fixed), ("v.txt", v_r)] {
        assert_eq!(
            lab::file_at_revision(&lab, r.as_str(), file),
            content,
            "fixture: R holds five (and seven-p, seven-q in v.txt) in {file}"
        );
    }
    let u_m = "1\n2\n3\n4\n5\n6\nsix and a half\n7\n8\n9\n";
    let v_m = "1\n2\n3\n4\n5\n6\nsix and a half\nseven-p\nseven-q\n8\n9\n";
    lab.jj_work(["new", "-r", "feat/p", "-r", "feat/q", "-m", "feat/m"]);
    std::fs::write(lab.work_path().join("u.txt"), u_m).expect("write u.txt");
    std::fs::write(lab.work_path().join("v.txt"), v_m).expect("write v.txt");
    lab.jj_work(["bookmark", "create", "feat/m", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let u_p2 = "1\n2\n3\n4\nfive\n6\nsix and a half\n7\n8\n9\n";
    let v_p2 = "1\n2\n3\n4\nfive\n6\nsix and a half\nseven-p\nseven-q\n8\n9\n";
    let p2 = compose(&lab, &[r.as_str(), "feat/m"], |work| {
        std::fs::write(work.join("u.txt"), u_p2).expect("write u.txt");
        std::fs::write(work.join("v.txt"), v_p2).expect("write v.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    for (file, content) in [("u.txt", u_p2), ("v.txt", v_p2)] {
        assert_eq!(
            lab::file_at_revision(&lab, p2.as_str(), file),
            content,
            "fixture: P2 holds five and six and a half in {file}"
        );
    }
    (lab, home, p2)
}

#[test]
fn a_fix_whose_member_and_reference_have_conflicting_base_heads_is_refused() {
    // Given: [`a_conflicting_heads_fix_release`]: M and R have two best
    // common ancestors, `feat/p` and `feat/q`, the heads of M's base at each
    // file. At `u.txt` both hold the trunk's file; at `v.txt` each changed
    // line 7 its own way since the trunk, their own common base, so their
    // merge there is not clean.
    let (lab, home, p2) = a_conflicting_heads_fix_release();
    let before = entries(&home);

    // When: a plain cut runs, with no `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: at `v.txt` M's base cannot be read, so every order that holds M
    // is unclean and knives cannot read whether P2 carries A1's fix there:
    // the cut is refused as undecided at `v.txt`, naming `feat/m` and saying
    // that `--allow-drop` does not settle it; it does not name `u.txt`, where
    // the heads agree and M's change merged onto R's file gives P2's; it
    // names P2 in its first line and records nothing.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    for expected in [
        "conflict in every order",
        "v.txt",
        "feat/m",
        "--allow-drop does not settle this",
    ] {
        assert!(out.contains(expected), "{expected}: {out}");
    }
    assert!(!out.contains("u.txt"), "{out}");
    assert!(refusing_line(&out).contains(p2.short()), "{out}");
    assert_eq!(entries(&home), before, "{out}");
}

/// The trunk holds `notes.txt` (`1` to `9`); `feat/alpha` adds `alpha.txt`
/// alone; W0, its cut, pushed; `5` changed to `five` in `notes.txt` by hand
/// and adopted as A1, pushed; `feat/delta` on the trunk changes `8` to
/// `eight`; `include feat/delta` and the recipe's adopt A2, pushed;
/// `feat/g` on A1 adds `five and a half` after `five`, changes `8` to
/// `eight` and adds `g.txt`; `feat/h` on `feat/g` changes `eight` back to
/// `8`, adds `nine and a half` after `9` and adds `h.txt`; P2, a hand merge
/// of A2, `feat/g` and `feat/h` whose `notes.txt` holds `eight` and
/// `nine and a half`, published. Returns the lab, its home and
/// `[A1, A2, P2]`.
fn a_reference_line_an_upper_member_reverts() -> (Lab, tempfile::TempDir, [CommitId; 3]) {
    let lab = lab::trunk_with(&[("notes.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n")]);
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab::edit_by_hand(
        &lab,
        "integration",
        &[("notes.txt", "1\n2\n3\n4\nfive\n6\n7\n8\n9\n")],
    );
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: five by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the fix: {}",
        both(&adopted)
    );
    let a1 = publish(&lab);
    let delta_notes = "1\n2\n3\n4\n5\n6\n7\neight\n9\n";
    lab.branch("feat/delta", "notes.txt", delta_notes);
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(
        included.status.success(),
        "fixture: include feat/delta: {}",
        both(&included)
    );
    let a2 = recipe_publish(&lab, &home);
    assert_eq!(
        lab::file_at_revision(&lab, a2.as_str(), "notes.txt"),
        "1\n2\n3\n4\nfive\n6\n7\neight\n9\n",
        "fixture: A2's notes.txt holds the fix and feat/delta's `eight`"
    );
    let g_notes = "1\n2\n3\n4\nfive\nfive and a half\n6\n7\neight\n9\n";
    commit_files(
        &lab,
        "feat/g",
        a1.as_str(),
        &[("notes.txt", g_notes), ("g.txt", "g\n")],
    );
    let h_notes = "1\n2\n3\n4\nfive\nfive and a half\n6\n7\n8\n9\nnine and a half\n";
    commit_files(
        &lab,
        "feat/h",
        "feat/g",
        &[("notes.txt", h_notes), ("h.txt", "h\n")],
    );
    let p2_notes = "1\n2\n3\n4\nfive\nfive and a half\n6\n7\neight\n9\nnine and a half\n";
    let p2 = compose(&lab, &[a2.as_str(), "feat/g", "feat/h"], |work| {
        std::fs::write(work.join("notes.txt"), p2_notes).expect("write notes.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "notes.txt"),
        p2_notes,
        "fixture: P2's notes.txt holds `eight` and `nine and a half`"
    );
    (lab, home, [a1, a2, p2])
}

#[test]
fn a_release_that_puts_back_a_line_an_upper_member_reverted_leaves_the_fix_uncarried() {
    // Given: [`a_reference_line_an_upper_member_reverts`]: A1's fix changes
    // `5` to `five` in `notes.txt`; A2, the file's reference, changes `8` to
    // `eight`; `feat/g` on A1 adds `five and a half` and changes `8` to
    // `eight`; `feat/h` on `feat/g` changes `eight` back to `8` and adds
    // `nine and a half`; P2, published, holds `eight` and `nine and a half`.
    // `feat/g`'s change merged onto A2's file, then `feat/h`'s onto that,
    // gives `feat/h`'s file, with `8`; the one flattened merge of A2's file
    // with `feat/h`'s change from A1 gives P2's, with `eight`.
    let (lab, home, [a1, a2, p2]) = a_reference_line_an_upper_member_reverts();
    let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
    let reference_notes = lab::file_at_revision(&lab, a2.as_str(), "notes.txt");
    let g_notes = lab::file_at_revision(&lab, "feat/g", "notes.txt");
    let h_notes = lab::file_at_revision(&lab, "feat/h", "notes.txt");
    let released_notes = lab::file_at_revision(&lab, p2.as_str(), "notes.txt");
    let (lower_code, lower) = git_merge_file(&reference_notes, &adopted_notes, &g_notes);
    assert_eq!(
        lower_code,
        Some(0),
        "fixture: merging feat/g's change onto A2's file is clean: {lower}"
    );
    assert_eq!(
        lower, "1\n2\n3\n4\nfive\nfive and a half\n6\n7\neight\n9\n",
        "fixture: merging feat/g's change onto A2's file gives X1"
    );
    let (upper_code, upper) = git_merge_file(&lower, &g_notes, &h_notes);
    assert_eq!(
        upper_code,
        Some(0),
        "fixture: merging feat/h's change onto X1 is clean: {upper}"
    );
    assert_eq!(
        upper, h_notes,
        "fixture: merging feat/h's change onto X1 gives feat/h's file, with `8`"
    );
    let (flat_code, flat) = git_merge_file(&reference_notes, &adopted_notes, &h_notes);
    assert_eq!(
        flat_code,
        Some(0),
        "fixture: the flattened merge onto A2's file is clean: {flat}"
    );
    assert_eq!(
        flat, released_notes,
        "fixture: the flattened merge gives P2's file, with `eight`"
    );
    let before = entries(&home).len();

    // When: a plain cut runs, with no `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: P2's file is not the reference's with the members' changes
    // applied in their stacking order, since it puts back `eight`, which
    // `feat/h` reverted, so P2 does not carry A1's fix: the cut is refused
    // for it at `notes.txt`, names P2 in its first line, and records nothing.
    let out = assert_refused_for_the_fix_at(&cut, "notes.txt");
    assert!(refusing_line(&out).contains(p2.short()), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

/// The trunk holds `notes.txt` (`1` to `9`); `feat/alpha` adds `alpha.txt`
/// alone; W0, its cut, pushed; `5` changed to `five` in `notes.txt` by hand
/// and adopted as A1, pushed; `feat/delta` on the trunk changes `8` to
/// `eight`; `include feat/delta` and the recipe's adopt A2, pushed;
/// `feat/a` on A1 adds `five and a half` after `five`, changes `8` to
/// `eight` on its own and adds `a.txt`; `feat/b` on A2 (not on `feat/a`)
/// writes `b_notes` to `notes.txt` and adds `b.txt`; P2, a hand merge of A2,
/// then `feat/b` and `feat/a` where `b_first`, else `feat/a` and `feat/b`,
/// whose `notes.txt` is `p2_notes`, published. Returns the lab, its home and
/// `[A1, A2, P2]`.
fn two_unrelated_members_beside_a_fix(
    b_notes: &str,
    p2_notes: &str,
    b_first: bool,
) -> (Lab, tempfile::TempDir, [CommitId; 3]) {
    let lab = lab::trunk_with(&[("notes.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n")]);
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab::edit_by_hand(
        &lab,
        "integration",
        &[("notes.txt", "1\n2\n3\n4\nfive\n6\n7\n8\n9\n")],
    );
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: five by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the fix: {}",
        both(&adopted)
    );
    let a1 = publish(&lab);
    let delta_notes = "1\n2\n3\n4\n5\n6\n7\neight\n9\n";
    lab.branch("feat/delta", "notes.txt", delta_notes);
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(
        included.status.success(),
        "fixture: include feat/delta: {}",
        both(&included)
    );
    let a2 = recipe_publish(&lab, &home);
    assert_eq!(
        lab::file_at_revision(&lab, a2.as_str(), "notes.txt"),
        "1\n2\n3\n4\nfive\n6\n7\neight\n9\n",
        "fixture: A2's notes.txt holds the fix and feat/delta's `eight`"
    );
    let a_notes = "1\n2\n3\n4\nfive\nfive and a half\n6\n7\neight\n9\n";
    let a = commit_files(
        &lab,
        "feat/a",
        a1.as_str(),
        &[("notes.txt", a_notes), ("a.txt", "a\n")],
    );
    let b = commit_files(
        &lab,
        "feat/b",
        a2.as_str(),
        &[("notes.txt", b_notes), ("b.txt", "b\n")],
    );
    let (members, parents) = if b_first {
        (["feat/b", "feat/a"], [a2.clone(), b, a])
    } else {
        (["feat/a", "feat/b"], [a2.clone(), a, b])
    };
    let p2 = compose(&lab, &[a2.as_str(), members[0], members[1]], |work| {
        std::fs::write(work.join("notes.txt"), p2_notes).expect("write notes.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "notes.txt"),
        p2_notes,
        "fixture: P2's notes.txt is the release's file"
    );
    assert_eq!(
        knives::jj::Repo::open(lab.work_path())
            .expect("open work checkout")
            .parent_commits(p2.as_str())
            .expect("read P2's parents"),
        parents,
        "fixture: P2 merges A2, then {} and {}",
        members[0],
        members[1]
    );
    (lab, home, [a1, a2, p2])
}

#[test]
fn two_unrelated_members_whose_clean_orders_disagree_leave_the_fix_uncarried_listed_a_then_b() {
    // Given: [`two_unrelated_members_beside_a_fix`], P2 listing A2, then
    // `feat/a`, then `feat/b`: A1's fix changes `5` to `five`; A2, the
    // reference, changes `8` to `eight`; `feat/a` on A1 adds `five and a
    // half` and changes `8` to `eight`; `feat/b` on A2 changes `eight` back
    // to `8`; P2 holds `five and a half` and `eight`. `feat/a`'s change, then
    // `feat/b`'s, onto A2's file is clean and gives `8`; `feat/b`'s, then
    // `feat/a`'s, is clean and gives `eight`.
    let (lab, home, [a1, a2, p2]) = two_unrelated_members_beside_a_fix(
        "1\n2\n3\n4\nfive\n6\n7\n8\n9\n",
        "1\n2\n3\n4\nfive\nfive and a half\n6\n7\neight\n9\n",
        false,
    );
    let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
    let reference_notes = lab::file_at_revision(&lab, a2.as_str(), "notes.txt");
    let a_notes = lab::file_at_revision(&lab, "feat/a", "notes.txt");
    let b_notes = lab::file_at_revision(&lab, "feat/b", "notes.txt");
    let (x_code, x) = git_merge_file(&reference_notes, &adopted_notes, &a_notes);
    assert_eq!(x_code, Some(0), "fixture: A then B, feat/a's step: {x}");
    let (a_then_b_code, a_then_b) = git_merge_file(&x, &reference_notes, &b_notes);
    assert_eq!(
        a_then_b_code,
        Some(0),
        "fixture: A then B, feat/b's step: {a_then_b}"
    );
    assert_eq!(
        a_then_b, "1\n2\n3\n4\nfive\nfive and a half\n6\n7\n8\n9\n",
        "fixture: A then B gives `8`"
    );
    let (y_code, y) = git_merge_file(&reference_notes, &reference_notes, &b_notes);
    assert_eq!(y_code, Some(0), "fixture: B then A, feat/b's step: {y}");
    assert_eq!(y, b_notes, "fixture: feat/b's step gives feat/b's file");
    let (b_then_a_code, b_then_a) = git_merge_file(&y, &adopted_notes, &a_notes);
    assert_eq!(
        b_then_a_code,
        Some(0),
        "fixture: B then A, feat/a's step: {b_then_a}"
    );
    assert_eq!(
        b_then_a, "1\n2\n3\n4\nfive\nfive and a half\n6\n7\neight\n9\n",
        "fixture: B then A gives `eight`"
    );
    assert_ne!(a_then_b, b_then_a, "fixture: the two clean orders differ");
    let before = entries(&home).len();

    // When: a plain cut runs, with no `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: two clean orders give different files, so the members do not
    // settle P2's file and P2 does not carry A1's fix: the cut is refused,
    // naming `notes.txt`, both members and each order's file, saying that
    // `--allow-drop` does not settle it, naming P2 in its first line, and
    // recording nothing.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    let a_then_b_result = format!(
        "file 100644 {} from 1 clean order(s), such as feat/a, feat/b",
        git_blob_short(&a_then_b)
    );
    let b_then_a_result = format!(
        "file 100644 {} from 1 clean order(s), such as feat/b, feat/a",
        git_blob_short(&b_then_a)
    );
    for expected in [
        "give different files",
        "notes.txt",
        a_then_b_result.as_str(),
        b_then_a_result.as_str(),
        "--allow-drop does not settle this",
    ] {
        assert!(out.contains(expected), "{expected}: {out}");
    }
    assert!(refusing_line(&out).contains(p2.short()), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn two_unrelated_members_whose_clean_orders_disagree_leave_the_fix_uncarried_listed_b_then_a() {
    // Given: [`two_unrelated_members_beside_a_fix`], P2 listing A2, then
    // `feat/b`, then `feat/a`: A1's fix changes `5` to `five`; A2, the
    // reference, changes `8` to `eight`; `feat/a` on A1 adds `five and a
    // half` and changes `8` to `eight`; `feat/b` on A2 changes `eight` back
    // to `8`; P2 holds `five and a half` and `eight`. `feat/a`'s change, then
    // `feat/b`'s, onto A2's file is clean and gives `8`; `feat/b`'s, then
    // `feat/a`'s, is clean and gives `eight`.
    let (lab, home, [a1, a2, p2]) = two_unrelated_members_beside_a_fix(
        "1\n2\n3\n4\nfive\n6\n7\n8\n9\n",
        "1\n2\n3\n4\nfive\nfive and a half\n6\n7\neight\n9\n",
        true,
    );
    let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
    let reference_notes = lab::file_at_revision(&lab, a2.as_str(), "notes.txt");
    let a_notes = lab::file_at_revision(&lab, "feat/a", "notes.txt");
    let b_notes = lab::file_at_revision(&lab, "feat/b", "notes.txt");
    let (x_code, x) = git_merge_file(&reference_notes, &adopted_notes, &a_notes);
    assert_eq!(x_code, Some(0), "fixture: A then B, feat/a's step: {x}");
    let (a_then_b_code, a_then_b) = git_merge_file(&x, &reference_notes, &b_notes);
    assert_eq!(
        a_then_b_code,
        Some(0),
        "fixture: A then B, feat/b's step: {a_then_b}"
    );
    assert_eq!(
        a_then_b, "1\n2\n3\n4\nfive\nfive and a half\n6\n7\n8\n9\n",
        "fixture: A then B gives `8`"
    );
    let (y_code, y) = git_merge_file(&reference_notes, &reference_notes, &b_notes);
    assert_eq!(y_code, Some(0), "fixture: B then A, feat/b's step: {y}");
    assert_eq!(y, b_notes, "fixture: feat/b's step gives feat/b's file");
    let (b_then_a_code, b_then_a) = git_merge_file(&y, &adopted_notes, &a_notes);
    assert_eq!(
        b_then_a_code,
        Some(0),
        "fixture: B then A, feat/a's step: {b_then_a}"
    );
    assert_eq!(
        b_then_a, "1\n2\n3\n4\nfive\nfive and a half\n6\n7\neight\n9\n",
        "fixture: B then A gives `eight`"
    );
    assert_ne!(a_then_b, b_then_a, "fixture: the two clean orders differ");
    let before = entries(&home).len();

    // When: a plain cut runs, with no `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: as when P2 lists `feat/a` first, two clean orders give different
    // files, so P2 does not carry A1's fix: the cut is refused, naming
    // `notes.txt`, both members and each order's file, saying that
    // `--allow-drop` does not settle it, naming P2 in its first line, and
    // recording nothing.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    let a_then_b_result = format!(
        "file 100644 {} from 1 clean order(s), such as feat/a, feat/b",
        git_blob_short(&a_then_b)
    );
    let b_then_a_result = format!(
        "file 100644 {} from 1 clean order(s), such as feat/b, feat/a",
        git_blob_short(&b_then_a)
    );
    for expected in [
        "give different files",
        "notes.txt",
        a_then_b_result.as_str(),
        b_then_a_result.as_str(),
        "--allow-drop does not settle this",
    ] {
        assert!(out.contains(expected), "{expected}: {out}");
    }
    assert!(refusing_line(&out).contains(p2.short()), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn two_unrelated_members_of_which_one_order_is_clean_carry_the_fix_listed_a_then_b() {
    // Given: [`two_unrelated_members_beside_a_fix`], P2 listing A2, then
    // `feat/a`, then `feat/b`: A1's fix changes `5` to `five`; A2, the
    // reference, changes `8` to `eight`; `feat/a` on A1 adds `five and a
    // half` and changes `8` to `eight`; `feat/b` on A2 adds `extra` after
    // `eight`; P2 holds `five and a half`, `eight` and `extra`. `feat/a`'s
    // change, then `feat/b`'s, onto A2's file is clean and gives P2's file;
    // `feat/b`'s, then `feat/a`'s, is not clean.
    let p2_notes = "1\n2\n3\n4\nfive\nfive and a half\n6\n7\neight\nextra\n9\n";
    let (lab, home, [a1, a2, p2]) = two_unrelated_members_beside_a_fix(
        "1\n2\n3\n4\nfive\n6\n7\neight\nextra\n9\n",
        p2_notes,
        false,
    );
    let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
    let reference_notes = lab::file_at_revision(&lab, a2.as_str(), "notes.txt");
    let a_notes = lab::file_at_revision(&lab, "feat/a", "notes.txt");
    let b_notes = lab::file_at_revision(&lab, "feat/b", "notes.txt");
    let (x_code, x) = git_merge_file(&reference_notes, &adopted_notes, &a_notes);
    assert_eq!(x_code, Some(0), "fixture: A then B, feat/a's step: {x}");
    let (a_then_b_code, a_then_b) = git_merge_file(&x, &reference_notes, &b_notes);
    assert_eq!(
        a_then_b_code,
        Some(0),
        "fixture: A then B, feat/b's step: {a_then_b}"
    );
    assert_eq!(a_then_b, p2_notes, "fixture: A then B gives P2's file");
    let (y_code, y) = git_merge_file(&reference_notes, &reference_notes, &b_notes);
    assert_eq!(y_code, Some(0), "fixture: B then A, feat/b's step: {y}");
    assert_eq!(y, b_notes, "fixture: feat/b's step gives feat/b's file");
    let (b_then_a_code, b_then_a) = git_merge_file(&y, &adopted_notes, &a_notes);
    assert_ne!(
        b_then_a_code,
        Some(0),
        "fixture: B then A, feat/a's step is not clean: {b_then_a}"
    );
    publish_tagged_p3(&lab, &p2);

    // When: `cut --at P2` runs, with no `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut", "--at", p2.as_str()]);

    // Then: one order is clean at every step and gives P2's file, and no
    // clean order gives another file, so P2 carries A1's fix: the cut
    // records P2 and names no fix as dropped.
    assert_recorded_carrying_fix(&cut, &home, &p2);
}

#[test]
fn two_unrelated_members_of_which_one_order_is_clean_carry_the_fix_listed_b_then_a() {
    // Given: [`two_unrelated_members_beside_a_fix`], P2 listing A2, then
    // `feat/b`, then `feat/a`: A1's fix changes `5` to `five`; A2, the
    // reference, changes `8` to `eight`; `feat/a` on A1 adds `five and a
    // half` and changes `8` to `eight`; `feat/b` on A2 adds `extra` after
    // `eight`; P2 holds `five and a half`, `eight` and `extra`. `feat/a`'s
    // change, then `feat/b`'s, onto A2's file is clean and gives P2's file;
    // `feat/b`'s, then `feat/a`'s, is not clean.
    let p2_notes = "1\n2\n3\n4\nfive\nfive and a half\n6\n7\neight\nextra\n9\n";
    let (lab, home, [a1, a2, p2]) = two_unrelated_members_beside_a_fix(
        "1\n2\n3\n4\nfive\n6\n7\neight\nextra\n9\n",
        p2_notes,
        true,
    );
    let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
    let reference_notes = lab::file_at_revision(&lab, a2.as_str(), "notes.txt");
    let a_notes = lab::file_at_revision(&lab, "feat/a", "notes.txt");
    let b_notes = lab::file_at_revision(&lab, "feat/b", "notes.txt");
    let (x_code, x) = git_merge_file(&reference_notes, &adopted_notes, &a_notes);
    assert_eq!(x_code, Some(0), "fixture: A then B, feat/a's step: {x}");
    let (a_then_b_code, a_then_b) = git_merge_file(&x, &reference_notes, &b_notes);
    assert_eq!(
        a_then_b_code,
        Some(0),
        "fixture: A then B, feat/b's step: {a_then_b}"
    );
    assert_eq!(a_then_b, p2_notes, "fixture: A then B gives P2's file");
    let (y_code, y) = git_merge_file(&reference_notes, &reference_notes, &b_notes);
    assert_eq!(y_code, Some(0), "fixture: B then A, feat/b's step: {y}");
    assert_eq!(y, b_notes, "fixture: feat/b's step gives feat/b's file");
    let (b_then_a_code, b_then_a) = git_merge_file(&y, &adopted_notes, &a_notes);
    assert_ne!(
        b_then_a_code,
        Some(0),
        "fixture: B then A, feat/a's step is not clean: {b_then_a}"
    );
    publish_tagged_p3(&lab, &p2);

    // When: `cut --at P2` runs, with no `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut", "--at", p2.as_str()]);

    // Then: as when P2 lists `feat/a` first, one order is clean and gives
    // P2's file, so P2 carries A1's fix: the cut records P2 and names no fix
    // as dropped.
    assert_recorded_carrying_fix(&cut, &home, &p2);
}

/// The first 12 hex characters of the git blob id of `text`, as
/// `git hash-object --stdin` names it.
fn git_blob_short(text: &str) -> String {
    let mut child = std::process::Command::new("git")
        .args(["hash-object", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("run git hash-object");
    std::io::Write::write_all(
        &mut child.stdin.take().expect("git hash-object stdin"),
        text.as_bytes(),
    )
    .expect("write git hash-object stdin");
    let output = child.wait_with_output().expect("wait for git hash-object");
    assert!(output.status.success(), "git hash-object: {output:?}");
    String::from_utf8_lossy(&output.stdout).trim()[..12].to_owned()
}

#[test]
fn an_allow_drop_does_not_record_a_release_whose_clean_orders_disagree() {
    // Given: [`two_unrelated_members_beside_a_fix`] as in
    // `two_unrelated_members_whose_clean_orders_disagree_leave_the_fix_uncarried_listed_a_then_b`:
    // `feat/b` changes `eight` back to `8`; P2, published, lists A2, then
    // `feat/a`, then `feat/b`, and holds `five and a half` and `eight`; the
    // two clean orders of the members' changes give different files.
    let (lab, home, [_, _, p2]) = two_unrelated_members_beside_a_fix(
        "1\n2\n3\n4\nfive\n6\n7\n8\n9\n",
        "1\n2\n3\n4\nfive\nfive and a half\n6\n7\neight\n9\n",
        false,
    );
    let before = entries(&home).len();

    // When: a plain cut runs, naming `notes.txt` with `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut", "--allow-drop", "notes.txt"]);

    // Then: P2 may hold A1's fix, so the drop does not settle the refusal:
    // the cut exits 3 and says so, records nothing, and leaves no cut event
    // of P2 as the newest event.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("--allow-drop does not settle this"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
    let event = newest_event(&home);
    let records_p2 = event.text.starts_with("cut integration as")
        && event.evidence.first().map(String::as_str) == Some(p2.as_str());
    assert!(!records_p2, "{event:?}\n{out}");
}

/// The trunk holds `notes.txt` (`1` to `40`, one per line); `feat/alpha`
/// adds `alpha.txt` alone; W0, its cut, pushed; `5` changed to `five` in
/// `notes.txt` by hand and adopted as A1, pushed (the newest recorded write,
/// the file's reference); nine members `feat/m1` .. `feat/m9`, each one
/// commit on A1 that changes `notes.txt` at a line of its own and adds
/// `m<k>.txt`: `feat/m1` adds `five and a half` after `five`, and `feat/m2`
/// .. `feat/m9` change `12`, `16`, .. `40` to `twelve`, `sixteen`, ..
/// `forty`; P2, a hand merge of A1 and the nine members whose `notes.txt`
/// holds all nine changes, published. Returns the lab, its home and P2.
fn nine_members_beside_a_fix() -> (Lab, tempfile::TempDir, CommitId) {
    // `notes.txt`: the lines `1` to `40`, each line named in `changes`
    // written as its word, and `five and a half` after line 5 where `half`.
    let notes = |changes: &[(usize, &str)], half: bool| -> String {
        let mut lines: Vec<String> = (1..=40).map(|n: usize| n.to_string()).collect();
        for &(line, word) in changes {
            lines[line - 1] = word.to_owned();
        }
        if half {
            lines.insert(5, "five and a half".to_owned());
        }
        let mut text = lines.join("\n");
        text.push('\n');
        text
    };
    let lab = lab::trunk_with(&[("notes.txt", notes(&[], false).as_str())]);
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    let five = (5, "five");
    lab::edit_by_hand(
        &lab,
        "integration",
        &[("notes.txt", notes(&[five], false).as_str())],
    );
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: five by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the fix: {}",
        both(&adopted)
    );
    let a1 = publish(&lab);
    let words = [
        (12, "twelve"),
        (16, "sixteen"),
        (20, "twenty"),
        (24, "twenty-four"),
        (28, "twenty-eight"),
        (32, "thirty-two"),
        (36, "thirty-six"),
        (40, "forty"),
    ];
    let mut members = vec![("feat/m1".to_owned(), notes(&[five], true))];
    for (k, word) in (2..).zip(words) {
        members.push((format!("feat/m{k}"), notes(&[five, word], false)));
    }
    for (k, (name, text)) in (1..).zip(&members) {
        let own = format!("m{k}.txt");
        let own_text = format!("m{k}\n");
        commit_files(
            &lab,
            name,
            a1.as_str(),
            &[
                ("notes.txt", text.as_str()),
                (own.as_str(), own_text.as_str()),
            ],
        );
    }
    let mut changes = vec![five];
    changes.extend(words);
    let p2_notes = notes(&changes, true);
    let mut parents = vec![a1.as_str()];
    parents.extend(members.iter().map(|(name, _)| name.as_str()));
    let p2 = compose(&lab, &parents, |work| {
        std::fs::write(work.join("notes.txt"), &p2_notes).expect("write notes.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "notes.txt"),
        p2_notes,
        "fixture: P2's notes.txt holds all nine members' changes"
    );
    let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
    let m1_notes = lab::file_at_revision(&lab, "feat/m1", "notes.txt");
    let m2_notes = lab::file_at_revision(&lab, "feat/m2", "notes.txt");
    let (m1_code, after_m1) = git_merge_file(&adopted_notes, &adopted_notes, &m1_notes);
    assert_eq!(
        m1_code,
        Some(0),
        "fixture: feat/m1's change onto A1's file is clean: {after_m1}"
    );
    let (m2_code, after_m2) = git_merge_file(&after_m1, &adopted_notes, &m2_notes);
    assert_eq!(
        m2_code,
        Some(0),
        "fixture: feat/m2's change onto that is clean: {after_m2}"
    );
    (lab, home, p2)
}

#[test]
fn a_fix_file_more_than_eight_members_change_is_refused_naming_the_bound() {
    // Given: [`nine_members_beside_a_fix`]: A1's fix changes `5` to `five`
    // in `notes.txt`; nine members on A1 each change `notes.txt` at a line of
    // their own; P2, published, merges A1 and the nine.
    let (lab, home, p2) = nine_members_beside_a_fix();
    let before = entries(&home).len();

    // When: a plain cut runs, with no `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: more members change `notes.txt` than the 8 whose orders knives
    // reads, so the cut is refused, naming the bound, the file and every
    // member, saying that `--allow-drop` does not settle it, and recording
    // nothing.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("more than the 8"), "{out}");
    assert!(out.contains("notes.txt"), "{out}");
    for k in 1..=9 {
        let name = format!("feat/m{k}");
        assert!(out.contains(&name), "{name}: {out}");
    }
    assert!(out.contains("--allow-drop does not settle this"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");

    // And when: P3 is published on P2 and `cut --at P2 --allow-drop notes.txt`
    // runs, the bound refusal still stands and nothing is recorded.
    publish_tagged_p3(&lab, &p2);
    let at_p2 = knives_release(
        &lab,
        &home,
        &["cut", "--at", p2.as_str(), "--allow-drop", "notes.txt"],
    );
    let at_out = both(&at_p2);
    assert_eq!(at_p2.status.code(), Some(3), "{at_out}");
    assert!(at_out.contains("more than the 8"), "{at_out}");
    assert!(at_out.contains("notes.txt"), "{at_out}");
    assert!(
        at_out.contains("--allow-drop does not settle this"),
        "{at_out}"
    );
    assert_eq!(entries(&home).len(), before, "{at_out}");
}

/// As [`two_unrelated_members_beside_a_fix`] with `feat/b` changing `eight`
/// back to `8`, plus a third unrelated member `feat/c` on A2 that changes `2`
/// to `two` and adds `c.txt`; P2, a hand merge of A2, `feat/a`, `feat/b` and
/// `feat/c` whose `notes.txt` holds `two`, `five and a half` and `eight`,
/// published. Returns the lab, its home and `[A1, A2, P2]`.
fn three_unrelated_members_beside_a_fix() -> (Lab, tempfile::TempDir, [CommitId; 3]) {
    let lab = lab::trunk_with(&[("notes.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n")]);
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab::edit_by_hand(
        &lab,
        "integration",
        &[("notes.txt", "1\n2\n3\n4\nfive\n6\n7\n8\n9\n")],
    );
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: five by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the fix: {}",
        both(&adopted)
    );
    let a1 = publish(&lab);
    let delta_notes = "1\n2\n3\n4\n5\n6\n7\neight\n9\n";
    lab.branch("feat/delta", "notes.txt", delta_notes);
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(
        included.status.success(),
        "fixture: include feat/delta: {}",
        both(&included)
    );
    let a2 = recipe_publish(&lab, &home);
    assert_eq!(
        lab::file_at_revision(&lab, a2.as_str(), "notes.txt"),
        "1\n2\n3\n4\nfive\n6\n7\neight\n9\n",
        "fixture: A2's notes.txt holds the fix and feat/delta's `eight`"
    );
    let a_notes = "1\n2\n3\n4\nfive\nfive and a half\n6\n7\neight\n9\n";
    let a = commit_files(
        &lab,
        "feat/a",
        a1.as_str(),
        &[("notes.txt", a_notes), ("a.txt", "a\n")],
    );
    let b_notes = "1\n2\n3\n4\nfive\n6\n7\n8\n9\n";
    let b = commit_files(
        &lab,
        "feat/b",
        a2.as_str(),
        &[("notes.txt", b_notes), ("b.txt", "b\n")],
    );
    let c_notes = "1\ntwo\n3\n4\nfive\n6\n7\neight\n9\n";
    let c = commit_files(
        &lab,
        "feat/c",
        a2.as_str(),
        &[("notes.txt", c_notes), ("c.txt", "c\n")],
    );
    let p2_notes = "1\ntwo\n3\n4\nfive\nfive and a half\n6\n7\neight\n9\n";
    let p2 = compose(&lab, &[a2.as_str(), "feat/a", "feat/b", "feat/c"], |work| {
        std::fs::write(work.join("notes.txt"), p2_notes).expect("write notes.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "notes.txt"),
        p2_notes,
        "fixture: P2's notes.txt holds `two`, `five and a half` and `eight`"
    );
    assert_eq!(
        knives::jj::Repo::open(lab.work_path())
            .expect("open work checkout")
            .parent_commits(p2.as_str())
            .expect("read P2's parents"),
        [a2.clone(), a, b, c],
        "fixture: P2 merges A2, feat/a, feat/b and feat/c"
    );
    (lab, home, [a1, a2, p2])
}

#[test]
fn three_unrelated_members_whose_clean_orders_disagree_name_each_result_with_its_count() {
    // Given: [`three_unrelated_members_beside_a_fix`]: `feat/a` on A1 adds
    // `five and a half` and changes `8` to `eight`; `feat/b` on A2 changes
    // `eight` back to `8`; `feat/c` on A2 changes `2` to `two`, commuting
    // with both. Three clean orders give the `8` file (smallest: `feat/a,
    // feat/b, feat/c`) and three give the `eight` file (smallest: `feat/b,
    // feat/a, feat/c`).
    let (lab, home, [a1, a2, p2]) = three_unrelated_members_beside_a_fix();
    let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
    let reference_notes = lab::file_at_revision(&lab, a2.as_str(), "notes.txt");
    let a_notes = lab::file_at_revision(&lab, "feat/a", "notes.txt");
    let b_notes = lab::file_at_revision(&lab, "feat/b", "notes.txt");
    let c_notes = lab::file_at_revision(&lab, "feat/c", "notes.txt");
    let (first_a_code, first_a) = git_merge_file(&reference_notes, &adopted_notes, &a_notes);
    assert_eq!(
        first_a_code,
        Some(0),
        "fixture: A, B, C, feat/a's step: {first_a}"
    );
    let (plus_b_code, plus_b) = git_merge_file(&first_a, &reference_notes, &b_notes);
    assert_eq!(
        plus_b_code,
        Some(0),
        "fixture: A, B, C, feat/b's step: {plus_b}"
    );
    let (abc_code, abc) = git_merge_file(&plus_b, &reference_notes, &c_notes);
    assert_eq!(abc_code, Some(0), "fixture: A, B, C, feat/c's step: {abc}");
    assert_eq!(
        abc, "1\ntwo\n3\n4\nfive\nfive and a half\n6\n7\n8\n9\n",
        "fixture: A, B, C gives the `8` file"
    );
    let (start_b_code, start_b) = git_merge_file(&reference_notes, &reference_notes, &b_notes);
    assert_eq!(
        start_b_code,
        Some(0),
        "fixture: B, A, C, feat/b's step: {start_b}"
    );
    let (with_a_code, with_a) = git_merge_file(&start_b, &adopted_notes, &a_notes);
    assert_eq!(
        with_a_code,
        Some(0),
        "fixture: B, A, C, feat/a's step: {with_a}"
    );
    let (bac_code, bac) = git_merge_file(&with_a, &reference_notes, &c_notes);
    assert_eq!(bac_code, Some(0), "fixture: B, A, C, feat/c's step: {bac}");
    assert_eq!(
        bac, "1\ntwo\n3\n4\nfive\nfive and a half\n6\n7\neight\n9\n",
        "fixture: B, A, C gives the `eight` file"
    );
    assert_ne!(abc, bac, "fixture: the two clean results differ");
    let before = entries(&home).len();

    // When: a plain cut runs, with no `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: the cut is refused, naming P2 in its first line, each distinct
    // result with its count and smallest order, saying `--allow-drop` does
    // not settle it, and recording nothing.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    let with_8_result = format!(
        "file 100644 {} from 3 clean order(s), such as feat/a, feat/b, feat/c",
        git_blob_short(&abc)
    );
    let with_eight_result = format!(
        "file 100644 {} from 3 clean order(s), such as feat/b, feat/a, feat/c",
        git_blob_short(&bac)
    );
    for expected in [
        "give different files",
        "notes.txt",
        with_8_result.as_str(),
        with_eight_result.as_str(),
        "--allow-drop does not settle this",
    ] {
        assert!(out.contains(expected), "{expected}: {out}");
    }
    assert!(refusing_line(&out).contains(p2.short()), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

/// As [`two_unrelated_members_beside_a_fix`] with `feat/b` changing `eight`
/// back to `8`, but without `five and a half` in `feat/a` or P2, so P2's
/// `notes.txt` equals A2's exactly. Returns the lab, its home and
/// `[A1, A2, P2]`.
fn fast_path_release_holding_the_reference(
    b_first: bool,
) -> (Lab, tempfile::TempDir, [CommitId; 3]) {
    let lab = lab::trunk_with(&[("notes.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n")]);
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab::edit_by_hand(
        &lab,
        "integration",
        &[("notes.txt", "1\n2\n3\n4\nfive\n6\n7\n8\n9\n")],
    );
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: five by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the fix: {}",
        both(&adopted)
    );
    let a1 = publish(&lab);
    let delta_notes = "1\n2\n3\n4\n5\n6\n7\neight\n9\n";
    lab.branch("feat/delta", "notes.txt", delta_notes);
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(
        included.status.success(),
        "fixture: include feat/delta: {}",
        both(&included)
    );
    let a2 = recipe_publish(&lab, &home);
    let ref_notes = "1\n2\n3\n4\nfive\n6\n7\neight\n9\n";
    assert_eq!(
        lab::file_at_revision(&lab, a2.as_str(), "notes.txt"),
        ref_notes,
        "fixture: A2's notes.txt holds the fix and feat/delta's `eight`"
    );
    let a = commit_files(
        &lab,
        "feat/a",
        a1.as_str(),
        &[("notes.txt", ref_notes), ("a.txt", "a\n")],
    );
    let b_notes = "1\n2\n3\n4\nfive\n6\n7\n8\n9\n";
    let b = commit_files(
        &lab,
        "feat/b",
        a2.as_str(),
        &[("notes.txt", b_notes), ("b.txt", "b\n")],
    );
    let (members, parents) = if b_first {
        (["feat/b", "feat/a"], [a2.clone(), b, a])
    } else {
        (["feat/a", "feat/b"], [a2.clone(), a, b])
    };
    let p2 = compose(&lab, &[a2.as_str(), members[0], members[1]], |work| {
        std::fs::write(work.join("notes.txt"), ref_notes).expect("write notes.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "notes.txt"),
        lab::file_at_revision(&lab, a2.as_str(), "notes.txt"),
        "fixture: P2's notes.txt equals A2's exactly"
    );
    assert_eq!(
        knives::jj::Repo::open(lab.work_path())
            .expect("open work checkout")
            .parent_commits(p2.as_str())
            .expect("read P2's parents"),
        parents,
        "fixture: P2 merges A2, then {} and {}",
        members[0],
        members[1]
    );
    (lab, home, [a1, a2, p2])
}

#[test]
fn a_fast_path_release_holding_the_reference_reads_its_members_lines_in_both_orders() {
    for b_first in [false, true] {
        // Given: [`fast_path_release_holding_the_reference`] in each parent
        // order: A1's fix changes `5` to `five`; A2 changes `8` to `eight`;
        // `feat/a` on A1 changes `8` to `eight` (with no `five and a half`);
        // `feat/b` on A2 changes `eight` back to `8`; P2 holds A2's exact
        // `notes.txt`. "A then B" is clean and gives `8`; "B then A" is clean
        // and gives `eight`; the two differ.
        let (lab, home, [a1, a2, p2]) = fast_path_release_holding_the_reference(b_first);
        let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
        let reference_notes = lab::file_at_revision(&lab, a2.as_str(), "notes.txt");
        let a_notes = lab::file_at_revision(&lab, "feat/a", "notes.txt");
        let b_notes = lab::file_at_revision(&lab, "feat/b", "notes.txt");
        let (x_code, x) = git_merge_file(&reference_notes, &adopted_notes, &a_notes);
        assert_eq!(x_code, Some(0), "fixture: A then B, feat/a's step: {x}");
        let (a_then_b_code, a_then_b) = git_merge_file(&x, &reference_notes, &b_notes);
        assert_eq!(
            a_then_b_code,
            Some(0),
            "fixture: A then B, feat/b's step: {a_then_b}"
        );
        assert_eq!(
            a_then_b, "1\n2\n3\n4\nfive\n6\n7\n8\n9\n",
            "fixture: A then B gives `8`"
        );
        let (y_code, y) = git_merge_file(&reference_notes, &reference_notes, &b_notes);
        assert_eq!(y_code, Some(0), "fixture: B then A, feat/b's step: {y}");
        assert_eq!(y, b_notes, "fixture: feat/b's step gives feat/b's file");
        let (b_then_a_code, b_then_a) = git_merge_file(&y, &adopted_notes, &a_notes);
        assert_eq!(
            b_then_a_code,
            Some(0),
            "fixture: B then A, feat/a's step: {b_then_a}"
        );
        assert_eq!(
            b_then_a, "1\n2\n3\n4\nfive\n6\n7\neight\n9\n",
            "fixture: B then A gives `eight`"
        );
        assert_ne!(a_then_b, b_then_a, "fixture: the two clean orders differ");
        let before = entries(&home).len();

        // When: a plain cut runs, with no `--allow-drop` and no `--allow-loss`.
        let cut = knives_release(&lab, &home, &["cut"]);

        // Then: P2 holds A2's exact file, the reference's, so A1's fix is
        // carried whatever the members' orders give, and each member's lines
        // are read as for any release: `feat/b`'s `8`, and the `eight` it
        // removed, are lines `feat/a` changed too, so they read unresolved,
        // naming `feat/a`. The cut exits 1, names no fix refusal, and records
        // P2, in either parent order.
        let out = both(&cut);
        let context = format!("b_first {b_first}");
        assert_eq!(cut.status.code(), Some(1), "{context}: {out}");
        for refusal in [
            "leaves undecided the fix",
            "give different files",
            "conflict in every order",
        ] {
            assert!(!out.contains(refusal), "{context}: {refusal}: {out}");
        }
        let unresolved = concat!(
            "  feat/b: unresolved: feat/a changed the lines this release lacks too; ",
            "the member's review judges them\n",
            "      notes.txt:8: added line lost ‹8›\n",
            "      notes.txt:8: removed line put back ‹eight›\n"
        );
        assert!(out.contains(unresolved), "{context}: {out}");
        assert_eq!(
            out.matches("added line lost").count(),
            1,
            "{context}: {out}"
        );
        assert_eq!(
            out.matches("removed line put back").count(),
            1,
            "{context}: {out}"
        );
        assert_recorded_carrying_fix(&cut, &home, &p2);
        assert_eq!(entries(&home).len(), before + 1, "{context}: {out}");
    }
}

/// As [`fast_path_release_holding_the_reference`] up to A2, with `feat/a` on
/// A1 changing `8` to `ate` (and adding `a.txt`), `feat/b` on A2 changing
/// `eight` to `ait` (and adding `b.txt`), and P2, a hand merge of A2, then
/// `feat/a` and `feat/b` (`feat/b` first where `b_first`), whose `notes.txt`
/// equals A2's, published. Returns the lab, its home and `[A1, A2, P2]`.
fn fast_path_release_with_conflicting_members(
    b_first: bool,
) -> (Lab, tempfile::TempDir, [CommitId; 3]) {
    let lab = lab::trunk_with(&[("notes.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n")]);
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab::edit_by_hand(
        &lab,
        "integration",
        &[("notes.txt", "1\n2\n3\n4\nfive\n6\n7\n8\n9\n")],
    );
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: five by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the fix: {}",
        both(&adopted)
    );
    let a1 = publish(&lab);
    let delta_notes = "1\n2\n3\n4\n5\n6\n7\neight\n9\n";
    lab.branch("feat/delta", "notes.txt", delta_notes);
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(
        included.status.success(),
        "fixture: include feat/delta: {}",
        both(&included)
    );
    let a2 = recipe_publish(&lab, &home);
    let ref_notes = "1\n2\n3\n4\nfive\n6\n7\neight\n9\n";
    assert_eq!(
        lab::file_at_revision(&lab, a2.as_str(), "notes.txt"),
        ref_notes,
        "fixture: A2's notes.txt holds the fix and feat/delta's `eight`"
    );
    let a_notes = "1\n2\n3\n4\nfive\n6\n7\nate\n9\n";
    let a = commit_files(
        &lab,
        "feat/a",
        a1.as_str(),
        &[("notes.txt", a_notes), ("a.txt", "a\n")],
    );
    let b_notes = "1\n2\n3\n4\nfive\n6\n7\nait\n9\n";
    let b = commit_files(
        &lab,
        "feat/b",
        a2.as_str(),
        &[("notes.txt", b_notes), ("b.txt", "b\n")],
    );
    let (members, parents) = if b_first {
        (["feat/b", "feat/a"], [a2.clone(), b, a])
    } else {
        (["feat/a", "feat/b"], [a2.clone(), a, b])
    };
    let p2 = compose(&lab, &[a2.as_str(), members[0], members[1]], |work| {
        std::fs::write(work.join("notes.txt"), ref_notes).expect("write notes.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "notes.txt"),
        lab::file_at_revision(&lab, a2.as_str(), "notes.txt"),
        "fixture: P2's notes.txt equals A2's exactly"
    );
    assert_eq!(
        knives::jj::Repo::open(lab.work_path())
            .expect("open work checkout")
            .parent_commits(p2.as_str())
            .expect("read P2's parents"),
        parents,
        "fixture: P2 merges A2, then {} and {}",
        members[0],
        members[1]
    );
    (lab, home, [a1, a2, p2])
}

#[test]
fn a_release_holding_the_reference_whose_members_conflict_in_every_order_carries_the_fix() {
    for b_first in [false, true] {
        // Given: [`fast_path_release_with_conflicting_members`] in each parent
        // order: A1's fix changes `5` to `five`; A2 changes `8` to `eight`;
        // `feat/a` on A1 changes `8` to `ate`; `feat/b` on A2 changes `eight`
        // to `ait`; P2 holds A2's exact `notes.txt`. Both orders ("A then B"
        // and "B then A") conflict.
        let (lab, home, [a1, a2, p2]) = fast_path_release_with_conflicting_members(b_first);
        let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
        let reference_notes = lab::file_at_revision(&lab, a2.as_str(), "notes.txt");
        let a_notes = lab::file_at_revision(&lab, "feat/a", "notes.txt");
        let b_notes = lab::file_at_revision(&lab, "feat/b", "notes.txt");
        let (a_first_code, a_first) = git_merge_file(&reference_notes, &adopted_notes, &a_notes);
        assert_ne!(
            a_first_code,
            Some(0),
            "fixture: A then B, feat/a's step is not clean: {a_first}"
        );
        let (y_code, y) = git_merge_file(&reference_notes, &reference_notes, &b_notes);
        assert_eq!(y_code, Some(0), "fixture: B then A, feat/b's step: {y}");
        assert_eq!(y, b_notes, "fixture: feat/b's step gives feat/b's file");
        let (b_then_a_code, b_then_a) = git_merge_file(&y, &adopted_notes, &a_notes);
        assert_ne!(
            b_then_a_code,
            Some(0),
            "fixture: B then A, feat/a's step is not clean: {b_then_a}"
        );
        let before = entries(&home);
        let (a, b) = (commit_at(&lab, "feat/a"), commit_at(&lab, "feat/b"));
        let refusals = [
            "does not carry the fix by hand",
            "leaves undecided the fix",
            "give different files",
            "conflict in every order",
        ];

        // When: a plain cut runs, with no `--allow-drop` and no `--allow-loss`.
        let cut = knives_release(&lab, &home, &["cut"]);

        // Then: P2 holds A2's exact file, the reference's, so A1's fix is
        // carried whatever the members' orders give; the cut is refused only
        // for the members' own lines P2 lacks, `feat/a`'s `ate`, and
        // `feat/b`'s `ait` and the `eight` it removed, in either parent
        // order. It names no fix refusal, names P2 in its first line, and
        // records nothing.
        let out = both(&cut);
        let context = format!("b_first {b_first}");
        assert_eq!(cut.status.code(), Some(3), "{context}: {out}");
        for refusal in refusals {
            assert!(!out.contains(refusal), "{context}: {refusal}: {out}");
        }
        let a_block = format!(
            concat!(
                "    feat/a@{a}:\n",
                "      notes.txt:8: added line lost ‹ate› (lost in {p2})\n"
            ),
            a = a.short(),
            p2 = p2.short()
        );
        let b_block = format!(
            concat!(
                "    feat/b@{b}:\n",
                "      notes.txt:8: added line lost ‹ait› (lost in {p2})\n",
                "      notes.txt:8: removed line put back ‹eight› (lost in {p2})\n"
            ),
            b = b.short(),
            p2 = p2.short()
        );
        for expected in [
            "lacks lines of 2 member(s)",
            a_block.as_str(),
            b_block.as_str(),
        ] {
            assert!(out.contains(expected), "{context}: {expected}: {out}");
        }
        assert!(refusing_line(&out).contains(p2.short()), "{context}: {out}");
        assert_eq!(entries(&home), before, "{context}: {out}");

        // When: the cut runs again with `--allow-loss`.
        let recorded = knives_release(
            &lab,
            &home,
            &["cut", "--allow-loss", "fixture: losses judged"],
        );

        // Then: it records P2 with the fix carried, each member's lost line
        // recorded as lost with the reason, and names no fix refusal.
        let allowed = format!("{context}, --allow-loss: {}", both(&recorded));
        assert_eq!(recorded.status.code(), Some(1), "{allowed}");
        for refusal in refusals {
            assert!(!allowed.contains(refusal), "{refusal}: {allowed}");
        }
        assert_recorded_carrying_fix(&recorded, &home, &p2);
        assert_eq!(entries(&home).len(), before.len() + 1, "{allowed}");
        let event = newest_event(&home);
        let a_lost = format!(
            "lost: notes.txt:8 (feat/a@{}: 1 line(s), lost in {})",
            a.short(),
            p2.short()
        );
        let b_lost = format!(
            "lost: notes.txt:8, notes.txt:8 (feat/b@{}: 2 line(s), lost in {})",
            b.short(),
            p2.short()
        );
        for expected in [
            a_lost.as_str(),
            b_lost.as_str(),
            "why lost: fixture: losses judged",
        ] {
            assert!(event.text.contains(expected), "{context}: {event:?}");
        }
    }
}

/// The trunk holds `notes.txt` (`1` to `9`, one per line); `feat/alpha` adds
/// `alpha.txt` alone; W0, its cut, pushed; `5` changed to `five` by hand and
/// adopted as A1, pushed; `feat/delta`, a branch on the trunk that replaces
/// `2` with `two` and `extra` and changes `8` to `eight`, included and
/// published by the recipe as A2; `feat/a` on A1 replacing `2` with `two`
/// and changing `8` to `eight` (and adding `a.txt`); `feat/b` on A2 changing
/// `eight` back to `8` (and adding `b.txt`); and P2, a hand merge of A2, then
/// `feat/a` and `feat/b` (`feat/b` first where `b_first`), whose `notes.txt`
/// equals A2's, published. Returns the lab, its home and `[A1, A2, P2]`.
fn fast_path_release_whose_member_reverts_its_change(
    b_first: bool,
) -> (Lab, tempfile::TempDir, [CommitId; 3]) {
    let lab = lab::trunk_with(&[("notes.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n")]);
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab::edit_by_hand(
        &lab,
        "integration",
        &[("notes.txt", "1\n2\n3\n4\nfive\n6\n7\n8\n9\n")],
    );
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: five by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the fix: {}",
        both(&adopted)
    );
    let a1 = publish(&lab);
    let delta_notes = "1\ntwo\nextra\n3\n4\n5\n6\n7\neight\n9\n";
    lab.branch("feat/delta", "notes.txt", delta_notes);
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(
        included.status.success(),
        "fixture: include feat/delta: {}",
        both(&included)
    );
    let a2 = recipe_publish(&lab, &home);
    let ref_notes = "1\ntwo\nextra\n3\n4\nfive\n6\n7\neight\n9\n";
    assert_eq!(
        lab::file_at_revision(&lab, a2.as_str(), "notes.txt"),
        ref_notes,
        "fixture: A2's notes.txt holds the fix and feat/delta's lines"
    );
    let a_notes = "1\ntwo\n3\n4\nfive\n6\n7\neight\n9\n";
    let a = commit_files(
        &lab,
        "feat/a",
        a1.as_str(),
        &[("notes.txt", a_notes), ("a.txt", "a\n")],
    );
    let b_notes = "1\ntwo\nextra\n3\n4\nfive\n6\n7\n8\n9\n";
    let b = commit_files(
        &lab,
        "feat/b",
        a2.as_str(),
        &[("notes.txt", b_notes), ("b.txt", "b\n")],
    );
    let (members, parents) = if b_first {
        (["feat/b", "feat/a"], [a2.clone(), b, a])
    } else {
        (["feat/a", "feat/b"], [a2.clone(), a, b])
    };
    let p2 = compose(&lab, &[a2.as_str(), members[0], members[1]], |work| {
        std::fs::write(work.join("notes.txt"), ref_notes).expect("write notes.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "notes.txt"),
        lab::file_at_revision(&lab, a2.as_str(), "notes.txt"),
        "fixture: P2's notes.txt equals A2's exactly"
    );
    assert_eq!(
        knives::jj::Repo::open(lab.work_path())
            .expect("open work checkout")
            .parent_commits(p2.as_str())
            .expect("read P2's parents"),
        parents,
        "fixture: P2 merges A2, then {} and {}",
        members[0],
        members[1]
    );
    (lab, home, [a1, a2, p2])
}

#[test]
fn a_release_holding_the_reference_whose_member_reverts_its_change_names_it_unresolved() {
    for b_first in [false, true] {
        // Given: [`fast_path_release_whose_member_reverts_its_change`] in each
        // parent order: A1's fix changes `5` to `five`; A2 replaces `2` with
        // `two` and `extra` and changes `8` to `eight`; `feat/a` on A1
        // replaces `2` with `two` and changes `8` to `eight`; `feat/b` on A2
        // changes `eight` back to `8`; P2 holds A2's exact `notes.txt`, so it
        // lacks `feat/b`'s `8`. Both orders ("A then B" and "B then A")
        // conflict at `2`.
        let (lab, home, [a1, a2, p2]) = fast_path_release_whose_member_reverts_its_change(b_first);
        let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
        let reference_notes = lab::file_at_revision(&lab, a2.as_str(), "notes.txt");
        let a_notes = lab::file_at_revision(&lab, "feat/a", "notes.txt");
        let b_notes = lab::file_at_revision(&lab, "feat/b", "notes.txt");
        let (a_first_code, a_first) = git_merge_file(&reference_notes, &adopted_notes, &a_notes);
        assert_ne!(
            a_first_code,
            Some(0),
            "fixture: A then B, feat/a's step is not clean: {a_first}"
        );
        let (y_code, y) = git_merge_file(&reference_notes, &reference_notes, &b_notes);
        assert_eq!(y_code, Some(0), "fixture: B then A, feat/b's step: {y}");
        assert_eq!(y, b_notes, "fixture: feat/b's step gives feat/b's file");
        let (b_then_a_code, b_then_a) = git_merge_file(&y, &adopted_notes, &a_notes);
        assert_ne!(
            b_then_a_code,
            Some(0),
            "fixture: B then A, feat/a's step is not clean: {b_then_a}"
        );
        let before = entries(&home).len();

        // When: a plain cut runs, with no `--allow-drop` and no `--allow-loss`.
        let cut = knives_release(&lab, &home, &["cut"]);

        // Then: P2 holds A2's exact file, the reference's, so A1's fix is
        // carried whatever the members' orders give, and each member's lines
        // are read as for any release: `feat/b`'s `8`, and the `eight` it
        // removed, are lines `feat/a` changed too, so they read unresolved,
        // naming `feat/a`. The cut exits 1, names no fix refusal, and records
        // P2, in either parent order.
        let out = both(&cut);
        let context = format!("b_first {b_first}");
        assert_eq!(cut.status.code(), Some(1), "{context}: {out}");
        for refusal in [
            "leaves undecided the fix",
            "give different files",
            "conflict in every order",
        ] {
            assert!(!out.contains(refusal), "{context}: {refusal}: {out}");
        }
        let unresolved = concat!(
            "  feat/b: unresolved: feat/a changed the lines this release lacks too; ",
            "the member's review judges them\n",
            "      notes.txt:9: added line lost ‹8›\n",
            "      notes.txt:9: removed line put back ‹eight›\n"
        );
        assert!(out.contains(unresolved), "{context}: {out}");
        assert_eq!(
            out.matches("added line lost").count(),
            1,
            "{context}: {out}"
        );
        assert_eq!(
            out.matches("removed line put back").count(),
            1,
            "{context}: {out}"
        );
        assert_recorded_carrying_fix(&cut, &home, &p2);
        assert_eq!(entries(&home).len(), before + 1, "{context}: {out}");
    }
}

/// The trunk holds `notes.txt` (`1` to `9`, one per line); `feat/alpha` adds
/// `alpha.txt` alone; W0, its cut, pushed; `5` changed to `five` by hand and
/// adopted as A1, pushed; `feat/delta`, a branch on the trunk that replaces
/// `2` with `two` and `extra`, included and published by the recipe as A2;
/// `feat/a` on A1 replacing `2` with `two` (and adding `a.txt`); `feat/c` on
/// A2 adding `five and a half` after `five` (and adding `c.txt`); and P2, a
/// hand merge of A2, `feat/a` and `feat/c`, whose `notes.txt` is `feat/c`'s,
/// published. Returns the lab, its home and `[A1, A2, P2]`.
fn release_off_the_fast_paths_with_conflicting_members() -> (Lab, tempfile::TempDir, [CommitId; 3])
{
    let lab = lab::trunk_with(&[("notes.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n")]);
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab::edit_by_hand(
        &lab,
        "integration",
        &[("notes.txt", "1\n2\n3\n4\nfive\n6\n7\n8\n9\n")],
    );
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: five by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the fix: {}",
        both(&adopted)
    );
    let a1 = publish(&lab);
    let delta_notes = "1\ntwo\nextra\n3\n4\n5\n6\n7\n8\n9\n";
    lab.branch("feat/delta", "notes.txt", delta_notes);
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(
        included.status.success(),
        "fixture: include feat/delta: {}",
        both(&included)
    );
    let a2 = recipe_publish(&lab, &home);
    assert_eq!(
        lab::file_at_revision(&lab, a2.as_str(), "notes.txt"),
        "1\ntwo\nextra\n3\n4\nfive\n6\n7\n8\n9\n",
        "fixture: A2's notes.txt holds the fix and feat/delta's lines"
    );
    commit_files(
        &lab,
        "feat/a",
        a1.as_str(),
        &[
            ("notes.txt", "1\ntwo\n3\n4\nfive\n6\n7\n8\n9\n"),
            ("a.txt", "a\n"),
        ],
    );
    let c_notes = "1\ntwo\nextra\n3\n4\nfive\nfive and a half\n6\n7\n8\n9\n";
    commit_files(
        &lab,
        "feat/c",
        a2.as_str(),
        &[("notes.txt", c_notes), ("c.txt", "c\n")],
    );
    let p2 = compose(&lab, &[a2.as_str(), "feat/a", "feat/c"], |work| {
        std::fs::write(work.join("notes.txt"), c_notes).expect("write notes.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "notes.txt"),
        c_notes,
        "fixture: P2's notes.txt is feat/c's"
    );
    (lab, home, [a1, a2, p2])
}

#[test]
fn a_release_off_the_fast_paths_whose_members_conflict_in_every_order_is_undecided() {
    // Given: [`release_off_the_fast_paths_with_conflicting_members`]: A1's
    // fix changes `5` to `five`; A2 replaces `2` with `two` and `extra`;
    // `feat/a` on A1 replaces `2` with `two`; `feat/c` on A2 adds `five and
    // a half`; P2 holds `feat/c`'s `notes.txt`, neither the reference's file
    // nor A2's. Both orders ("A then C" and "C then A") conflict at `2`.
    let (lab, home, [a1, a2, p2]) = release_off_the_fast_paths_with_conflicting_members();
    let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
    let reference_notes = lab::file_at_revision(&lab, a2.as_str(), "notes.txt");
    let a_notes = lab::file_at_revision(&lab, "feat/a", "notes.txt");
    let c_notes = lab::file_at_revision(&lab, "feat/c", "notes.txt");
    let (a_first_code, a_first) = git_merge_file(&reference_notes, &adopted_notes, &a_notes);
    assert_ne!(
        a_first_code,
        Some(0),
        "fixture: A then C, feat/a's step is not clean: {a_first}"
    );
    let (y_code, y) = git_merge_file(&reference_notes, &reference_notes, &c_notes);
    assert_eq!(y_code, Some(0), "fixture: C then A, feat/c's step: {y}");
    assert_eq!(y, c_notes, "fixture: feat/c's step gives feat/c's file");
    let (c_then_a_code, c_then_a) = git_merge_file(&y, &adopted_notes, &a_notes);
    assert_ne!(
        c_then_a_code,
        Some(0),
        "fixture: C then A, feat/a's step is not clean: {c_then_a}"
    );
    let before = entries(&home);

    // When: two cuts run in turn: a plain cut, then a cut naming `notes.txt`
    // with `--allow-drop`.
    for args in [&["cut"][..], &["cut", "--allow-drop", "notes.txt"][..]] {
        let cut = knives_release(&lab, &home, args);

        // Then: P2 holds neither the reference's file nor one the fix replays
        // empty onto, and no order of the members' changes is clean, so
        // knives cannot read whether P2 carries A1's fix: each cut is refused
        // as undecided, naming `notes.txt` and both members, saying that
        // `--allow-drop` does not settle it, naming P2 in its first line, and
        // recording nothing: no cut event records P2 without the fix.
        let out = both(&cut);
        let context = format!("{args:?}");
        assert_eq!(cut.status.code(), Some(3), "{context}: {out}");
        for expected in [
            "conflict in every order",
            "notes.txt",
            "feat/a",
            "feat/c",
            "--allow-drop does not settle this",
        ] {
            assert!(out.contains(expected), "{context}: {expected}: {out}");
        }
        assert!(refusing_line(&out).contains(p2.short()), "{context}: {out}");
        assert_eq!(entries(&home), before, "{context}: {out}");
        let records_p2 = entries(&home).iter().any(|event| {
            event.text.starts_with("cut integration as")
                && event.evidence.first().map(String::as_str) == Some(p2.as_str())
        });
        assert!(!records_p2, "{context}: {out}");
    }
}

/// The trunk holds `notes.txt` (`1` to `9`, one per line); `feat/alpha` adds
/// `alpha.txt` alone; W0, its cut, pushed; `5` changed to `five` by hand and
/// adopted as A1, pushed; `feat/delta`, a branch on the trunk that changes
/// `2` to `two`, included and published by the recipe as A2, the reference.
/// `feat/x`, a commit on the trunk, changes `2` to `deux` (and adds
/// `x.txt`); P2, a hand merge of A2 and `feat/x` whose `notes.txt` is
/// `feat/x`'s, published: W0's file with `feat/x`'s change, without the fix.
/// Returns the lab, its home and `[W0, A2, P2]`.
fn release_without_the_fixs_line_off_the_fast_paths() -> (Lab, tempfile::TempDir, [CommitId; 3]) {
    let lab = lab::trunk_with(&[("notes.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n")]);
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    let w0 = publish(&lab);
    lab::edit_by_hand(
        &lab,
        "integration",
        &[("notes.txt", "1\n2\n3\n4\nfive\n6\n7\n8\n9\n")],
    );
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: five by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the fix: {}",
        both(&adopted)
    );
    publish(&lab);
    lab.branch("feat/delta", "notes.txt", "1\ntwo\n3\n4\n5\n6\n7\n8\n9\n");
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(
        included.status.success(),
        "fixture: include feat/delta: {}",
        both(&included)
    );
    let a2 = recipe_publish(&lab, &home);
    assert_eq!(
        lab::file_at_revision(&lab, a2.as_str(), "notes.txt"),
        "1\ntwo\n3\n4\nfive\n6\n7\n8\n9\n",
        "fixture: A2's notes.txt holds the fix and feat/delta's `two`"
    );
    let x_notes = "1\ndeux\n3\n4\n5\n6\n7\n8\n9\n";
    commit_files(
        &lab,
        "feat/x",
        "main@origin",
        &[("notes.txt", x_notes), ("x.txt", "x\n")],
    );
    let p2 = compose(&lab, &[a2.as_str(), "feat/x"], |work| {
        std::fs::write(work.join("notes.txt"), x_notes).expect("write notes.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "notes.txt"),
        x_notes,
        "fixture: P2's notes.txt is feat/x's"
    );
    (lab, home, [w0, a2, p2])
}

#[test]
fn a_release_whose_members_conflict_in_every_order_and_lacks_the_fixs_line_is_a_waivable_drop() {
    // Given: [`release_without_the_fixs_line_off_the_fast_paths`]: A1's fix
    // changes `5` to `five`; A2, the reference, adds `feat/delta`'s `two`;
    // `feat/x`, built on the trunk, changes `2` to `deux`; P2 holds
    // `feat/x`'s `notes.txt`. `feat/x`'s change does not apply cleanly onto
    // the reference's file, A2's, so no order is clean from the reference;
    // it applies cleanly onto W0's file, the adopt's baseline, and gives
    // P2's file; and `feat/x` does not touch line 5, the fix's line, which
    // P2 holds as the baseline's `5`: P2 is the baseline plus its member,
    // without the fix.
    let (lab, home, [w0, a2, p2]) = release_without_the_fixs_line_off_the_fast_paths();
    let trunk_notes = lab::file_at_revision(&lab, "main@origin", "notes.txt");
    let baseline_notes = lab::file_at_revision(&lab, w0.as_str(), "notes.txt");
    let reference_notes = lab::file_at_revision(&lab, a2.as_str(), "notes.txt");
    let x_notes = lab::file_at_revision(&lab, "feat/x", "notes.txt");
    let p2_notes = lab::file_at_revision(&lab, p2.as_str(), "notes.txt");
    let (ref_code, from_ref) = git_merge_file(&reference_notes, &trunk_notes, &x_notes);
    assert_ne!(
        ref_code,
        Some(0),
        "fixture: feat/x's change onto the reference's file is not clean: {from_ref}"
    );
    let (mirror_code, mirror) = git_merge_file(&baseline_notes, &trunk_notes, &x_notes);
    assert_eq!(
        mirror_code,
        Some(0),
        "fixture: feat/x's change onto W0's file is clean: {mirror}"
    );
    assert_eq!(mirror, p2_notes, "fixture: the mirror gives P2's file");
    assert_eq!(
        p2_notes.lines().nth(4),
        Some("5"),
        "fixture: P2's line 5 is the baseline's `5`"
    );
    assert_ne!(p2_notes, reference_notes, "fixture: P2's file is not A2's");
    let before = entries(&home);
    let delta = commit_at(&lab, "feat/delta");

    // When: a plain cut runs, with no `--allow-drop`.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: no order is clean from the reference, the baseline plus
    // `feat/x`'s change gives P2's exact file, and no member touches the
    // fix's line, so the fix is shown undone and the loss is established:
    // the cut gives the waivable refusal for the fix at `notes.txt`, not the
    // undecided one. It is refused too for `feat/delta`'s `two`, which P2
    // lacks; it names P2 in its first line and records nothing.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    let delta_block = format!(
        "    feat/delta@{}:\n      notes.txt:2: added line lost ‹two› (lost in {})\n",
        delta.short(),
        p2.short()
    );
    for expected in [
        "does not carry the fix by hand",
        "notes.txt",
        "lacks lines of 1 member(s)",
        delta_block.as_str(),
    ] {
        assert!(out.contains(expected), "{expected}: {out}");
    }
    for undecided in ["conflict in every order", "leaves undecided the fix"] {
        assert!(!out.contains(undecided), "{undecided}: {out}");
    }
    assert!(refusing_line(&out).contains(p2.short()), "{out}");
    assert_eq!(entries(&home), before, "{out}");

    // When: the cut runs again, naming `notes.txt` with `--allow-drop` and
    // `feat/delta`'s loss with `--allow-loss`.
    let dropped = knives_release(
        &lab,
        &home,
        &[
            "cut",
            "--allow-drop",
            "notes.txt",
            "--allow-loss",
            "fixture: losses judged",
        ],
    );

    // Then: it goes ahead and records P2, naming the fix as gone and
    // `feat/delta`'s `two` as lost with the reason.
    let dropped_out = both(&dropped);
    assert!(went_ahead(&dropped), "{dropped_out}");
    let event = newest_event(&home);
    assert!(
        event.text.starts_with("cut integration as"),
        "{event:?}\n{dropped_out}"
    );
    assert_eq!(
        event.evidence.first(),
        Some(&p2.as_str().to_owned()),
        "{dropped_out}"
    );
    let delta_lost = format!(
        "lost: notes.txt:2 (feat/delta@{}: 1 line(s), lost in {})",
        delta.short(),
        p2.short()
    );
    for expected in [
        "without the fix by hand",
        delta_lost.as_str(),
        "why lost: fixture: losses judged",
    ] {
        assert!(event.text.contains(expected), "{event:?}\n{dropped_out}");
    }
}

/// The trunk holds `notes.txt` (`1` to `9`, line 5 `dry_run=false
/// retries=1`); `feat/alpha` adds `alpha.txt` alone; W0, its cut, pushed;
/// line 5 changed by hand to `dry_run=true retries=1` and adopted as A1,
/// pushed; `feat/delta`, a branch on the trunk that replaces `2` with `two`
/// and `extra`, included and published by the recipe as A2; `feat/a` on A1
/// replacing `2` with `two` (and adding `a.txt`); `feat/c` on A2 changing
/// `retries=1` to `retries=2` (and adding `c.txt`); and P2, a hand merge of
/// A2, `feat/a` and `feat/c`, whose `notes.txt` is `feat/c`'s, published.
/// Returns the lab, its home and `[W0, A1, A2, P2]`.
fn dry_run_release_off_the_fast_paths() -> (Lab, tempfile::TempDir, [CommitId; 4]) {
    let trunk_notes = "1\n2\n3\n4\ndry_run=false retries=1\n6\n7\n8\n9\n";
    let lab = lab::trunk_with(&[("notes.txt", trunk_notes)]);
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    let w0 = publish(&lab);
    let fixed_notes = "1\n2\n3\n4\ndry_run=true retries=1\n6\n7\n8\n9\n";
    lab::edit_by_hand(&lab, "integration", &[("notes.txt", fixed_notes)]);
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: fix by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the fix: {}",
        both(&adopted)
    );
    let a1 = publish(&lab);
    let delta_notes = "1\ntwo\nextra\n3\n4\ndry_run=false retries=1\n6\n7\n8\n9\n";
    lab.branch("feat/delta", "notes.txt", delta_notes);
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(
        included.status.success(),
        "fixture: include feat/delta: {}",
        both(&included)
    );
    let a2 = recipe_publish(&lab, &home);
    assert_eq!(
        lab::file_at_revision(&lab, a2.as_str(), "notes.txt"),
        "1\ntwo\nextra\n3\n4\ndry_run=true retries=1\n6\n7\n8\n9\n",
        "fixture: A2's notes.txt holds the fix and feat/delta's lines"
    );
    let a_notes = "1\ntwo\n3\n4\ndry_run=true retries=1\n6\n7\n8\n9\n";
    commit_files(
        &lab,
        "feat/a",
        a1.as_str(),
        &[("notes.txt", a_notes), ("a.txt", "a\n")],
    );
    let c_notes = "1\ntwo\nextra\n3\n4\ndry_run=true retries=2\n6\n7\n8\n9\n";
    commit_files(
        &lab,
        "feat/c",
        a2.as_str(),
        &[("notes.txt", c_notes), ("c.txt", "c\n")],
    );
    let p2 = compose(&lab, &[a2.as_str(), "feat/a", "feat/c"], |work| {
        std::fs::write(work.join("notes.txt"), c_notes).expect("write notes.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "notes.txt"),
        c_notes,
        "fixture: P2's notes.txt is feat/c's"
    );
    (lab, home, [w0, a1, a2, p2])
}

#[test]
fn a_release_whose_members_conflict_in_every_order_and_keeps_the_fixs_change_is_undecided() {
    // Given: [`dry_run_release_off_the_fast_paths`]: A1's fix changes
    // `dry_run=false` to `dry_run=true` on line 5; A2 replaces `2` with `two`
    // and `extra`; `feat/a` on A1 replaces `2` with `two`; `feat/c` on A2
    // changes `retries=1` to `retries=2` on that line; P2 holds `feat/c`'s
    // `notes.txt`, so it keeps `dry_run=true`. Both orders ("A then C" and
    // "C then A") conflict at `2`, and reverting the fix (A1's file to W0's)
    // onto P2's file conflicts with `retries=2`.
    let (lab, home, [w0, a1, a2, p2]) = dry_run_release_off_the_fast_paths();
    let baseline_notes = lab::file_at_revision(&lab, w0.as_str(), "notes.txt");
    let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
    let reference_notes = lab::file_at_revision(&lab, a2.as_str(), "notes.txt");
    let a_notes = lab::file_at_revision(&lab, "feat/a", "notes.txt");
    let c_notes = lab::file_at_revision(&lab, "feat/c", "notes.txt");
    let (a_first_code, a_first) = git_merge_file(&reference_notes, &adopted_notes, &a_notes);
    assert_ne!(
        a_first_code,
        Some(0),
        "fixture: A then C, feat/a's step is not clean: {a_first}"
    );
    let (y_code, y) = git_merge_file(&reference_notes, &reference_notes, &c_notes);
    assert_eq!(y_code, Some(0), "fixture: C then A, feat/c's step: {y}");
    assert_eq!(y, c_notes, "fixture: feat/c's step gives feat/c's file");
    let (c_then_a_code, c_then_a) = git_merge_file(&y, &adopted_notes, &a_notes);
    assert_ne!(
        c_then_a_code,
        Some(0),
        "fixture: C then A, feat/a's step is not clean: {c_then_a}"
    );
    let p2_notes = lab::file_at_revision(&lab, p2.as_str(), "notes.txt");
    let (revert_code, reverted) = git_merge_file(&p2_notes, &adopted_notes, &baseline_notes);
    assert_ne!(
        revert_code,
        Some(0),
        "fixture: the revert of the fix onto P2 is not clean: {reverted}"
    );
    let before = entries(&home);

    // When: two cuts run in turn: a plain cut, then a cut naming `notes.txt`
    // with `--allow-drop`.
    for args in [&["cut"][..], &["cut", "--allow-drop", "notes.txt"][..]] {
        let cut = knives_release(&lab, &home, args);

        // Then: no order of the members' changes is clean, and reverting the
        // fix would change P2, which keeps `dry_run=true`, so the fix is not
        // shown undone: each cut is refused as undecided, naming `notes.txt`
        // and both members, saying that `--allow-drop` does not settle it,
        // naming P2 in its first line, and recording nothing: no cut event
        // records P2 without the fix.
        let out = both(&cut);
        let context = format!("{args:?}");
        assert_eq!(cut.status.code(), Some(3), "{context}: {out}");
        for expected in [
            "conflict in every order",
            "notes.txt",
            "feat/a",
            "feat/c",
            "--allow-drop does not settle this",
        ] {
            assert!(out.contains(expected), "{context}: {expected}: {out}");
        }
        assert!(refusing_line(&out).contains(p2.short()), "{context}: {out}");
        assert_eq!(entries(&home), before, "{context}: {out}");
        let records_p2 = entries(&home).iter().any(|event| {
            event.text.starts_with("cut integration as")
                && event.evidence.first().map(String::as_str) == Some(p2.as_str())
        });
        assert!(!records_p2, "{context}: {out}");
    }
}

/// The trunk holds `notes.txt` (`1` to `9`, one per line); `feat/alpha`
/// changes `5` to `alpha` and `feat/beta` changes `5` to `beta`, each adding
/// a file of its own; W0, their cut, leaves `notes.txt` conflicted at line 5;
/// the conflict resolved in place by hand to `alpha`'s side verbatim and
/// adopted as A1, pushed: A1 is the reference and the newest write.
/// `feat/a` and `feat/b`, each on A1, change `8` to `ate` and to `ait` (and
/// add `a.txt` and `b.txt`); P2, a hand merge of A1, `feat/a` and `feat/b`
/// that holds `alpha` and `ate`, published. Returns the lab, its home and
/// `[A1, P2]`.
fn release_holding_the_side_its_resolution_kept() -> (Lab, tempfile::TempDir, [CommitId; 2]) {
    let lab = lab::trunk_with(&[("notes.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n")]);
    let alpha_side = "1\n2\n3\n4\nalpha\n6\n7\n8\n9\n";
    commit_files(
        &lab,
        "feat/alpha",
        "main@origin",
        &[("notes.txt", alpha_side), ("alpha.txt", "alpha\n")],
    );
    let beta_side = "1\n2\n3\n4\nbeta\n6\n7\n8\n9\n";
    commit_files(
        &lab,
        "feat/beta",
        "main@origin",
        &[("notes.txt", beta_side), ("beta.txt", "beta\n")],
    );
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        went_ahead(&first)
            && lab::conflicts_of(&lab, "integration") == vec!["notes.txt".to_owned()],
        "fixture: the first cut leaves notes.txt conflicted: {}",
        both(&first)
    );
    lab::edit_by_hand(&lab, "integration", &[("notes.txt", alpha_side)]);
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: alpha kept"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the resolution: {}",
        both(&adopted)
    );
    let a1 = publish(&lab);
    let a_notes = "1\n2\n3\n4\nalpha\n6\n7\nate\n9\n";
    commit_files(
        &lab,
        "feat/a",
        a1.as_str(),
        &[("notes.txt", a_notes), ("a.txt", "a\n")],
    );
    let b_notes = "1\n2\n3\n4\nalpha\n6\n7\nait\n9\n";
    commit_files(
        &lab,
        "feat/b",
        a1.as_str(),
        &[("notes.txt", b_notes), ("b.txt", "b\n")],
    );
    let p2 = compose(&lab, &[a1.as_str(), "feat/a", "feat/b"], |work| {
        std::fs::write(work.join("notes.txt"), a_notes).expect("write notes.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "notes.txt"),
        a_notes,
        "fixture: P2's notes.txt holds alpha and ate"
    );
    (lab, home, [a1, p2])
}

#[test]
fn a_resolution_that_kept_one_side_verbatim_is_not_shown_undone_by_that_side() {
    // Given: [`release_holding_the_side_its_resolution_kept`]: A1 resolved
    // `feat/alpha`'s `alpha` against `feat/beta`'s `beta` by keeping `alpha`
    // verbatim, and is the reference; `feat/a` and `feat/b`, each on A1,
    // change `8` to `ate` and to `ait`; P2 holds `alpha` and `ate`. No order
    // of the members' changes is clean from the reference, A1, nor from the
    // `beta` side; the `alpha` side equals the adopt's value, so the rule
    // does not use it.
    let (lab, home, [a1, p2]) = release_holding_the_side_its_resolution_kept();
    let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
    let alpha_notes = lab::file_at_revision(&lab, "feat/alpha", "notes.txt");
    let beta_notes = lab::file_at_revision(&lab, "feat/beta", "notes.txt");
    let a_notes = lab::file_at_revision(&lab, "feat/a", "notes.txt");
    let b_notes = lab::file_at_revision(&lab, "feat/b", "notes.txt");
    assert_eq!(
        alpha_notes, adopted_notes,
        "fixture: A1 kept alpha's side verbatim"
    );
    for (start, side) in [("A1", &adopted_notes), ("beta", &beta_notes)] {
        for (first, second, order) in [
            (&a_notes, &b_notes, "A then B"),
            (&b_notes, &a_notes, "B then A"),
        ] {
            let (first_code, after_first) = git_merge_file(side, &adopted_notes, first);
            let (second_code, merged) = git_merge_file(&after_first, &adopted_notes, second);
            assert!(
                first_code != Some(0) || second_code != Some(0),
                "fixture: from {start}, {order} is not clean: {after_first}\n{merged}"
            );
        }
    }
    let before = entries(&home);

    // When: three cuts run in turn: a plain cut, a cut naming `notes.txt`
    // with `--allow-drop`, and that cut with `--allow-loss` too.
    let waived = [
        "cut",
        "--allow-drop",
        "notes.txt",
        "--allow-loss",
        "fixture: losses judged",
    ];
    for args in [
        &["cut"][..],
        &["cut", "--allow-drop", "notes.txt"][..],
        &waived[..],
    ] {
        let cut = knives_release(&lab, &home, args);

        // Then: no order is clean from the reference or from the `beta`
        // side, and the `alpha` side equals the adopt's value, so it is not
        // used: the fix is not shown undone, and each cut is refused as
        // undecided, naming `notes.txt` and both members, saying that
        // `--allow-drop` does not settle it, naming P2 in its first line, and
        // recording nothing: no cut event records P2.
        let out = both(&cut);
        let context = format!("{args:?}");
        assert_eq!(cut.status.code(), Some(3), "{context}: {out}");
        for expected in [
            "conflict in every order",
            "notes.txt",
            "feat/a",
            "feat/b",
            "--allow-drop does not settle this",
        ] {
            assert!(out.contains(expected), "{context}: {expected}: {out}");
        }
        assert!(refusing_line(&out).contains(p2.short()), "{context}: {out}");
        assert_eq!(entries(&home), before, "{context}: {out}");
        let records_p2 = entries(&home).iter().any(|event| {
            event.text.starts_with("cut integration as")
                && event.evidence.first().map(String::as_str) == Some(p2.as_str())
        });
        assert!(!records_p2, "{context}: {out}");
    }
}

/// As [`release_without_the_fixs_line_off_the_fast_paths`], except that
/// `feat/x`, a commit on the trunk, replaces `5` with `five` and `five and a
/// half` (and adds `x.txt`); P2, a hand merge of A1 and `feat/x` whose
/// `notes.txt` is `feat/x`'s, published. Returns the lab, its home and
/// `[W0, A1, P2]`.
fn release_whose_member_holds_the_fixs_line() -> (Lab, tempfile::TempDir, [CommitId; 3]) {
    let lab = lab::trunk_with(&[("notes.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n")]);
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    let w0 = publish(&lab);
    lab::edit_by_hand(
        &lab,
        "integration",
        &[("notes.txt", "1\n2\n3\n4\nfive\n6\n7\n8\n9\n")],
    );
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: five by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the fix: {}",
        both(&adopted)
    );
    let a1 = publish(&lab);
    let x_notes = "1\n2\n3\n4\nfive\nfive and a half\n6\n7\n8\n9\n";
    commit_files(
        &lab,
        "feat/x",
        "main@origin",
        &[("notes.txt", x_notes), ("x.txt", "x\n")],
    );
    let p2 = compose(&lab, &[a1.as_str(), "feat/x"], |work| {
        std::fs::write(work.join("notes.txt"), x_notes).expect("write notes.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "notes.txt"),
        x_notes,
        "fixture: P2's notes.txt is feat/x's"
    );
    (lab, home, [w0, a1, p2])
}

#[test]
fn a_release_whose_member_holds_the_fixs_line_is_not_shown_undone() {
    // Given: [`release_whose_member_holds_the_fixs_line`]: A1's fix changes
    // `5` to `five`; `feat/x`, built on the trunk, replaces `5` with `five`
    // and `five and a half`; P2 holds `feat/x`'s `notes.txt`. `feat/x`'s
    // change does not apply cleanly onto the reference's file, A1's, so no
    // order is clean from the reference; it applies cleanly onto W0's file,
    // the adopt's baseline, and gives P2's file, so the mirror alone would
    // show the fix undone; the fix's change does not replay cleanly onto
    // P2's file, and P2's file is not A1's, so neither fast path holds; and
    // P2's file holds `five`, the line the fix adds.
    let (lab, home, [w0, a1, p2]) = release_whose_member_holds_the_fixs_line();
    let trunk_notes = lab::file_at_revision(&lab, "main@origin", "notes.txt");
    let baseline_notes = lab::file_at_revision(&lab, w0.as_str(), "notes.txt");
    let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
    let x_notes = lab::file_at_revision(&lab, "feat/x", "notes.txt");
    let p2_notes = lab::file_at_revision(&lab, p2.as_str(), "notes.txt");
    let (ref_code, from_ref) = git_merge_file(&adopted_notes, &trunk_notes, &x_notes);
    assert_ne!(
        ref_code,
        Some(0),
        "fixture: feat/x's change onto the reference's file is not clean: {from_ref}"
    );
    let (mirror_code, mirror) = git_merge_file(&baseline_notes, &trunk_notes, &x_notes);
    assert_eq!(
        mirror_code,
        Some(0),
        "fixture: feat/x's change onto W0's file is clean: {mirror}"
    );
    assert_eq!(mirror, p2_notes, "fixture: the mirror gives P2's file");
    let (replay_code, replayed) = git_merge_file(&p2_notes, &baseline_notes, &adopted_notes);
    assert_ne!(
        replay_code,
        Some(0),
        "fixture: the fix's change onto P2's file is not clean: {replayed}"
    );
    assert_ne!(p2_notes, adopted_notes, "fixture: P2's file is not A1's");
    assert!(
        p2_notes.lines().any(|line| line == "five"),
        "fixture: P2's file holds five, the line the fix adds: {p2_notes}"
    );
    let before = entries(&home);

    // When: two cuts run in turn: a plain cut, then a cut naming `notes.txt`
    // with `--allow-drop`.
    for args in [&["cut"][..], &["cut", "--allow-drop", "notes.txt"][..]] {
        let cut = knives_release(&lab, &home, args);

        // Then: no order is clean from the reference, and P2's file holds the
        // fix's change line by line, so the mirror does not show the fix
        // undone: each cut is refused as undecided, naming `notes.txt`,
        // saying that `--allow-drop` does not settle it, never naming the
        // waivable refusal, naming P2 in its first line, and recording
        // nothing: no cut event records P2.
        let out = both(&cut);
        let context = format!("{args:?}");
        assert_eq!(cut.status.code(), Some(3), "{context}: {out}");
        for expected in [
            "conflict in every order",
            "notes.txt",
            "--allow-drop does not settle this",
        ] {
            assert!(out.contains(expected), "{context}: {expected}: {out}");
        }
        assert!(
            !out.contains("does not carry the fix by hand"),
            "{context}: {out}"
        );
        assert!(refusing_line(&out).contains(p2.short()), "{context}: {out}");
        assert_eq!(entries(&home), before, "{context}: {out}");
        let records_p2 = entries(&home).iter().any(|event| {
            event.text.starts_with("cut integration as")
                && event.evidence.first().map(String::as_str) == Some(p2.as_str())
        });
        assert!(!records_p2, "{context}: {out}");
    }
}

/// The trunk holds `notes.txt` as `trunk`; `feat/alpha` adds `alpha.txt`
/// alone; W0, its cut, pushed; `notes.txt` changed by hand to `fixed` and
/// adopted as A1, pushed: A1 is the reference. `member`, a commit on the
/// trunk, writes `notes.txt` as `member_notes` and adds a file of its own;
/// P2, a hand merge of A1 and `member` whose `notes.txt` is `member`'s,
/// published. Returns the lab, its home and `[W0, A1, P2]`.
fn one_member_over_a_fix(
    (trunk, fixed): (&str, &str),
    (member, member_notes): (&str, &str),
) -> (Lab, tempfile::TempDir, [CommitId; 3]) {
    let lab = lab::trunk_with(&[("notes.txt", trunk)]);
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    let w0 = publish(&lab);
    lab::edit_by_hand(&lab, "integration", &[("notes.txt", fixed)]);
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: fix by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the fix: {}",
        both(&adopted)
    );
    let a1 = publish(&lab);
    let own = format!("{}.txt", member.trim_start_matches("feat/"));
    commit_files(
        &lab,
        member,
        "main@origin",
        &[("notes.txt", member_notes), (own.as_str(), "own\n")],
    );
    let p2 = compose(&lab, &[a1.as_str(), member], |work| {
        std::fs::write(work.join("notes.txt"), member_notes).expect("write notes.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "notes.txt"),
        member_notes,
        "fixture: P2's notes.txt is {member}'s"
    );
    (lab, home, [w0, a1, p2])
}

#[test]
fn a_deletion_fix_whose_member_removes_the_same_line_is_undecided() {
    // Given: [`one_member_over_a_fix`]: the trunk's `notes.txt` sets
    // `debug=true` under `[public]` and under `[private]`; A1's fix removes
    // the public `debug=true` (line 2); `feat/y`, built on the trunk, changes
    // line 1 to `[public] v2` and removes line 2 too; P2 holds `feat/y`'s
    // `notes.txt`. `feat/y`'s change does not apply cleanly onto A1's file,
    // the reference's, so no order is clean from the reference; it applies
    // cleanly onto W0's file and gives P2's; the fix's change does not
    // replay cleanly onto P2's file, and P2's file is not A1's, so neither
    // fast path holds; and P2's file still holds a `debug=true` line, the
    // private one.
    let trunk = "[public]\ndebug=true\nport=1\n[private]\ndebug=true\nport=2\n";
    let fixed = "[public]\nport=1\n[private]\ndebug=true\nport=2\n";
    let written = "[public] v2\nport=1\n[private]\ndebug=true\nport=2\n";
    let (lab, home, [w0, a1, p2]) = one_member_over_a_fix((trunk, fixed), ("feat/y", written));
    let trunk_notes = lab::file_at_revision(&lab, "main@origin", "notes.txt");
    let baseline_notes = lab::file_at_revision(&lab, w0.as_str(), "notes.txt");
    let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
    let y_notes = lab::file_at_revision(&lab, "feat/y", "notes.txt");
    let p2_notes = lab::file_at_revision(&lab, p2.as_str(), "notes.txt");
    let (ref_code, from_ref) = git_merge_file(&adopted_notes, &trunk_notes, &y_notes);
    assert_ne!(
        ref_code,
        Some(0),
        "fixture: feat/y's change onto the reference's file is not clean: {from_ref}"
    );
    let (mirror_code, mirror) = git_merge_file(&baseline_notes, &trunk_notes, &y_notes);
    assert_eq!(
        mirror_code,
        Some(0),
        "fixture: feat/y's change onto W0's file is clean: {mirror}"
    );
    assert_eq!(mirror, p2_notes, "fixture: the mirror gives P2's file");
    let (replay_code, replayed) = git_merge_file(&p2_notes, &baseline_notes, &adopted_notes);
    assert_ne!(
        replay_code,
        Some(0),
        "fixture: the fix's change onto P2's file is not clean: {replayed}"
    );
    assert_ne!(p2_notes, adopted_notes, "fixture: P2's file is not A1's");
    assert!(
        p2_notes.lines().any(|line| line == "debug=true"),
        "fixture: P2's file still holds the private debug=true: {p2_notes}"
    );
    let before = entries(&home);

    // When: two cuts run in turn: a plain cut, then a cut naming `notes.txt`
    // with `--allow-drop`.
    for args in [&["cut"][..], &["cut", "--allow-drop", "notes.txt"][..]] {
        let cut = knives_release(&lab, &home, args);

        // Then: no order is clean from the reference, and `feat/y` removes
        // the line the fix removes, so the fix is not shown undone: each cut
        // is refused as undecided, naming `notes.txt`, saying that
        // `--allow-drop` does not settle it, never naming the waivable
        // refusal, naming P2 in its first line, and recording nothing: no
        // cut event records P2.
        let out = both(&cut);
        let context = format!("{args:?}");
        assert_eq!(cut.status.code(), Some(3), "{context}: {out}");
        for expected in [
            "conflict in every order",
            "notes.txt",
            "--allow-drop does not settle this",
        ] {
            assert!(out.contains(expected), "{context}: {expected}: {out}");
        }
        assert!(
            !out.contains("does not carry the fix by hand"),
            "{context}: {out}"
        );
        assert!(refusing_line(&out).contains(p2.short()), "{context}: {out}");
        assert_eq!(entries(&home), before, "{context}: {out}");
        let records_p2 = entries(&home).iter().any(|event| {
            event.text.starts_with("cut integration as")
                && event.evidence.first().map(String::as_str) == Some(p2.as_str())
        });
        assert!(!records_p2, "{context}: {out}");
    }
}

#[test]
fn a_replacement_fix_whose_member_changes_another_field_of_its_line_is_undecided() {
    // Given: [`one_member_over_a_fix`]: the trunk's `notes.txt` line 2 is
    // `dry_run=false retries=1`; A1's fix changes it to `dry_run=true
    // retries=1`; `feat/z`, built on the trunk, changes it to `dry_run=true
    // retries=2`; P2 holds `feat/z`'s `notes.txt`. `feat/z`'s change does
    // not apply cleanly onto A1's file, the reference's, so no order is
    // clean from the reference; it applies cleanly onto W0's file and gives
    // P2's; the fix's change does not replay cleanly onto P2's file, and
    // P2's file is not A1's, so neither fast path holds.
    let trunk = "name=demo\ndry_run=false retries=1\nend\n";
    let fixed = "name=demo\ndry_run=true retries=1\nend\n";
    let written = "name=demo\ndry_run=true retries=2\nend\n";
    let (lab, home, [w0, a1, p2]) = one_member_over_a_fix((trunk, fixed), ("feat/z", written));
    let trunk_notes = lab::file_at_revision(&lab, "main@origin", "notes.txt");
    let baseline_notes = lab::file_at_revision(&lab, w0.as_str(), "notes.txt");
    let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
    let z_notes = lab::file_at_revision(&lab, "feat/z", "notes.txt");
    let p2_notes = lab::file_at_revision(&lab, p2.as_str(), "notes.txt");
    let (ref_code, from_ref) = git_merge_file(&adopted_notes, &trunk_notes, &z_notes);
    assert_ne!(
        ref_code,
        Some(0),
        "fixture: feat/z's change onto the reference's file is not clean: {from_ref}"
    );
    let (mirror_code, mirror) = git_merge_file(&baseline_notes, &trunk_notes, &z_notes);
    assert_eq!(
        mirror_code,
        Some(0),
        "fixture: feat/z's change onto W0's file is clean: {mirror}"
    );
    assert_eq!(mirror, p2_notes, "fixture: the mirror gives P2's file");
    let (replay_code, replayed) = git_merge_file(&p2_notes, &baseline_notes, &adopted_notes);
    assert_ne!(
        replay_code,
        Some(0),
        "fixture: the fix's change onto P2's file is not clean: {replayed}"
    );
    assert_ne!(p2_notes, adopted_notes, "fixture: P2's file is not A1's");
    let before = entries(&home);

    // When: two cuts run in turn: a plain cut, then a cut naming `notes.txt`
    // with `--allow-drop`.
    for args in [&["cut"][..], &["cut", "--allow-drop", "notes.txt"][..]] {
        let cut = knives_release(&lab, &home, args);

        // Then: no order is clean from the reference, and `feat/z` changes
        // the line the fix changes, so the fix is not shown undone: each cut
        // is refused as undecided, naming `notes.txt`, saying that
        // `--allow-drop` does not settle it, never naming the waivable
        // refusal, naming P2 in its first line, and recording nothing: no
        // cut event records P2.
        let out = both(&cut);
        let context = format!("{args:?}");
        assert_eq!(cut.status.code(), Some(3), "{context}: {out}");
        for expected in [
            "conflict in every order",
            "notes.txt",
            "--allow-drop does not settle this",
        ] {
            assert!(out.contains(expected), "{context}: {expected}: {out}");
        }
        assert!(
            !out.contains("does not carry the fix by hand"),
            "{context}: {out}"
        );
        assert!(refusing_line(&out).contains(p2.short()), "{context}: {out}");
        assert_eq!(entries(&home), before, "{context}: {out}");
        let records_p2 = entries(&home).iter().any(|event| {
            event.text.starts_with("cut integration as")
                && event.evidence.first().map(String::as_str) == Some(p2.as_str())
        });
        assert!(!records_p2, "{context}: {out}");
    }
}

/// The trunk holds `notes.txt` (`1` to `9`, one per line); `feat/alpha` adds
/// `alpha.txt` alone; W0, its cut, pushed; `5` changed to `five` by hand and
/// adopted as A1, pushed; `feat/delta`, a branch on the trunk that changes
/// `2` to `two`, included and published by the recipe as A2, the reference.
/// `feat/x`, a commit on the trunk, changes `2` to `deux` and `5` to `five`
/// (and adds `x.txt`); `feat/y`, a commit on `feat/x`, puts `5` back and
/// appends `five` after `9` (and adds `y.txt`); P2, a hand merge of A2,
/// `feat/x` and `feat/y` whose `notes.txt` is `feat/y`'s, published. Returns
/// the lab, its home and `[W0, A1, A2, P2]`.
fn stacked_members_over_the_reference() -> (Lab, tempfile::TempDir, [CommitId; 4]) {
    let lab = lab::trunk_with(&[("notes.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n")]);
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    let w0 = publish(&lab);
    lab::edit_by_hand(
        &lab,
        "integration",
        &[("notes.txt", "1\n2\n3\n4\nfive\n6\n7\n8\n9\n")],
    );
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: five by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the fix: {}",
        both(&adopted)
    );
    let a1 = publish(&lab);
    lab.branch("feat/delta", "notes.txt", "1\ntwo\n3\n4\n5\n6\n7\n8\n9\n");
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(
        included.status.success(),
        "fixture: include feat/delta: {}",
        both(&included)
    );
    let a2 = recipe_publish(&lab, &home);
    assert_eq!(
        lab::file_at_revision(&lab, a2.as_str(), "notes.txt"),
        "1\ntwo\n3\n4\nfive\n6\n7\n8\n9\n",
        "fixture: A2's notes.txt holds the fix and feat/delta's `two`"
    );
    let x_notes = "1\ndeux\n3\n4\nfive\n6\n7\n8\n9\n";
    commit_files(
        &lab,
        "feat/x",
        "main@origin",
        &[("notes.txt", x_notes), ("x.txt", "x\n")],
    );
    let y_notes = "1\ndeux\n3\n4\n5\n6\n7\n8\n9\nfive\n";
    commit_files(
        &lab,
        "feat/y",
        "feat/x",
        &[("notes.txt", y_notes), ("y.txt", "y\n")],
    );
    let p2 = compose(&lab, &[a2.as_str(), "feat/x", "feat/y"], |work| {
        std::fs::write(work.join("notes.txt"), y_notes).expect("write notes.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "notes.txt"),
        y_notes,
        "fixture: P2's notes.txt is feat/y's"
    );
    (lab, home, [w0, a1, a2, p2])
}

#[test]
fn stacked_members_that_both_touch_the_fixs_line_leave_the_file_undecided() {
    // Given: [`stacked_members_over_the_reference`]: A1's fix changes `5` to
    // `five`; A2, the reference, adds `feat/delta`'s `two`; `feat/x`, built
    // on the trunk, changes `2` to `deux` and `5` to `five`; `feat/y`, built
    // on `feat/x`, puts `5` back and appends `five`; P2 holds `feat/y`'s
    // `notes.txt`. `feat/x`'s change does not apply cleanly onto the
    // reference's file, A2's, so no order is clean from the reference. From
    // W0's file, `feat/x` then `feat/y` apply cleanly and give P2's file,
    // whose net change touches line 2 and the end, not line 5, which P2
    // holds as the baseline's `5`; yet both members touched line 5. The
    // fix's change replays cleanly onto P2's file but puts `five` back at
    // line 5, so it does not give P2's file, and P2's file is not A2's:
    // neither fast path holds.
    let (lab, home, [w0, a1, a2, p2]) = stacked_members_over_the_reference();
    let trunk_notes = lab::file_at_revision(&lab, "main@origin", "notes.txt");
    let baseline_notes = lab::file_at_revision(&lab, w0.as_str(), "notes.txt");
    let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
    let reference_notes = lab::file_at_revision(&lab, a2.as_str(), "notes.txt");
    let x_notes = lab::file_at_revision(&lab, "feat/x", "notes.txt");
    let y_notes = lab::file_at_revision(&lab, "feat/y", "notes.txt");
    let p2_notes = lab::file_at_revision(&lab, p2.as_str(), "notes.txt");
    let (ref_code, from_ref) = git_merge_file(&reference_notes, &trunk_notes, &x_notes);
    assert_ne!(
        ref_code,
        Some(0),
        "fixture: feat/x's change onto the reference's file is not clean: {from_ref}"
    );
    let (x_step, with_x) = git_merge_file(&baseline_notes, &trunk_notes, &x_notes);
    let (y_order, from_w0) = git_merge_file(&with_x, &x_notes, &y_notes);
    assert_eq!(
        (x_step, y_order),
        (Some(0), Some(0)),
        "fixture: from W0, feat/x then feat/y is clean: {with_x}\n{from_w0}"
    );
    assert_eq!(
        from_w0, p2_notes,
        "fixture: from W0, feat/x then feat/y gives P2's file"
    );
    assert_eq!(
        p2_notes.lines().nth(4),
        Some("5"),
        "fixture: P2's line 5 is the baseline's `5`"
    );
    let (replay_code, replayed) = git_merge_file(&p2_notes, &baseline_notes, &adopted_notes);
    assert_eq!(
        replay_code,
        Some(0),
        "fixture: the fix's change replays cleanly onto P2's file: {replayed}"
    );
    assert_ne!(
        replayed, p2_notes,
        "fixture: the replay puts `five` back at line 5, so it does not give P2's file"
    );
    assert_ne!(p2_notes, reference_notes, "fixture: P2's file is not A2's");
    let before = entries(&home);

    // When: two cuts run in turn: a plain cut, then a cut naming `notes.txt`
    // with `--allow-drop`.
    for args in [&["cut"][..], &["cut", "--allow-drop", "notes.txt"][..]] {
        let cut = knives_release(&lab, &home, args);

        // Then: no order is clean from the reference, and `feat/y`, which
        // changes `notes.txt`, is built on `feat/x`, which changes it too, so
        // the established loss does not apply: each cut is refused as
        // undecided, naming `notes.txt`, saying that `--allow-drop` does not
        // settle it, never naming the waivable refusal, naming P2 in its
        // first line, and recording nothing: no cut event records P2.
        let out = both(&cut);
        let context = format!("{args:?}");
        assert_eq!(cut.status.code(), Some(3), "{context}: {out}");
        for expected in [
            "conflict in every order",
            "notes.txt",
            "--allow-drop does not settle this",
        ] {
            assert!(out.contains(expected), "{context}: {expected}: {out}");
        }
        assert!(
            !out.contains("does not carry the fix by hand"),
            "{context}: {out}"
        );
        assert!(refusing_line(&out).contains(p2.short()), "{context}: {out}");
        assert_eq!(entries(&home), before, "{context}: {out}");
        let records_p2 = entries(&home).iter().any(|event| {
            event.text.starts_with("cut integration as")
                && event.evidence.first().map(String::as_str) == Some(p2.as_str())
        });
        assert!(!records_p2, "{context}: {out}");
    }
}

/// The trunk holds `link`, a symlink to `a`, and `notes.txt`; `feat/alpha`
/// adds `alpha.txt` alone; W0, its cut, pushed; `link` retargeted by hand to
/// `b` and adopted as A1, a fix by hand at `link`, pushed: A1 is the
/// reference. `feat/l`, a commit on the trunk, retargets `link` to `c` (and
/// adds `l.txt`); P2, a hand merge of A1 and `feat/l` that holds `link` to
/// `c`, published. Returns the lab, its home and `[W0, A1, P2]`.
fn symlink_fix_release() -> (Lab, tempfile::TempDir, [CommitId; 3]) {
    let lab = Lab::new();
    let trunk_link = lab.maintainer.join("link");
    std::os::unix::fs::symlink("a", &trunk_link).expect("link a");
    let added = std::process::Command::new("git")
        .arg("-C")
        .arg(&lab.maintainer)
        .args(["add", "link"])
        .output()
        .expect("run git add link");
    assert!(added.status.success(), "fixture: git add link: {added:?}");
    lab.upstream_trunk_file("notes.txt", "notes\n");
    lab.mirror_upstream_trunk_to_origin();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    let w0 = publish(&lab);
    let relink = |target: &str| {
        let link = lab.work_path().join("link");
        if link.symlink_metadata().is_ok() {
            std::fs::remove_file(&link).expect("remove link");
        }
        std::os::unix::fs::symlink(target, &link).expect("write link");
    };
    lab.jj_work(["edit", "integration"]);
    relink("b");
    lab.jj_work(["new", "main@origin"]);
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: link by hand"],
    );
    let adopted_out = both(&adopted);
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the fix: {adopted_out}"
    );
    let fix_files = newest_event(&home).fix_files;
    assert!(
        fix_files.iter().any(|file| file.path == "link"),
        "fixture: the adopt records a fix at link: {adopted_out}"
    );
    let a1 = publish(&lab);
    lab.jj_work(["new", "-r", "main@origin", "-m", "feat/l"]);
    relink("c");
    std::fs::write(lab.work_path().join("l.txt"), "l\n").expect("write l.txt");
    lab.jj_work(["bookmark", "create", "feat/l", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let p2 = compose(&lab, &[a1.as_str(), "feat/l"], |_| relink("c"));
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    (lab, home, [w0, a1, p2])
}

#[test]
fn a_symlink_fix_whose_member_retargets_the_same_link_is_undecided() {
    // Given: [`symlink_fix_release`]: the trunk's `link` points to `a`; A1's
    // fix retargets it to `b`; `feat/l`, built on the trunk, retargets it to
    // `c`; P2 holds `link` to `c`. jj records `link` as a symlink at W0, A1,
    // `feat/l` and P2, with the targets `a`, `b`, `c` and `c`.
    let (lab, home, [w0, a1, p2]) = symlink_fix_release();
    let l = commit_at(&lab, "feat/l");
    let root = std::process::Command::new("jj")
        .args(["--ignore-working-copy", "git", "root"])
        .current_dir(lab.work_path())
        .output()
        .expect("run jj git root");
    let git_dir = String::from_utf8_lossy(&root.stdout).trim().to_owned();
    let link_at = |commit: &CommitId| {
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("--git-dir")
                .arg(&git_dir)
                .args(args)
                .output()
                .expect("run git");
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        let listed = git(&["ls-tree", commit.as_str(), "--", "link"]);
        let mode = listed.get(..6).unwrap_or("").to_owned();
        let target = git(&["cat-file", "-p", &format!("{}:link", commit.as_str())]);
        (mode, target)
    };
    for (name, commit, target) in [
        ("W0", &w0, "a"),
        ("A1", &a1, "b"),
        ("feat/l", &l, "c"),
        ("P2", &p2, "c"),
    ] {
        assert_eq!(
            link_at(commit),
            ("120000".to_owned(), target.to_owned()),
            "fixture: link at {name} is a symlink to {target}"
        );
    }
    let before = entries(&home);

    // When: two cuts run in turn: a plain cut, then a cut naming `link` with
    // `--allow-drop`.
    for args in [&["cut"][..], &["cut", "--allow-drop", "link"][..]] {
        let cut = knives_release(&lab, &home, args);

        // Then: `feat/l`'s change to `link` conflicts with the reference's,
        // so no order is clean from it, and `feat/l` changes the entry the
        // fix changed, so the fix is not shown undone: each cut is refused as
        // undecided, naming `link`, saying that `--allow-drop` does not
        // settle it, never naming the waivable refusal, naming P2 in its
        // first line, and recording nothing: no cut event records P2.
        let out = both(&cut);
        let context = format!("{args:?}");
        assert_eq!(cut.status.code(), Some(3), "{context}: {out}");
        for expected in [
            "conflict in every order",
            "link",
            "--allow-drop does not settle this",
        ] {
            assert!(out.contains(expected), "{context}: {expected}: {out}");
        }
        assert!(
            !out.contains("does not carry the fix by hand"),
            "{context}: {out}"
        );
        assert!(refusing_line(&out).contains(p2.short()), "{context}: {out}");
        assert_eq!(entries(&home), before, "{context}: {out}");
        let records_p2 = entries(&home).iter().any(|event| {
            event.text.starts_with("cut integration as")
                && event.evidence.first().map(String::as_str) == Some(p2.as_str())
        });
        assert!(!records_p2, "{context}: {out}");
    }
}

/// As [`fast_path_release_holding_the_reference`], except that `feat/a`
/// also adds `a-line` after `1`, a line no later member changes; P2's
/// `notes.txt` is still A2's exactly, so it lacks `a-line`. Returns the lab,
/// its home and `[A2, P2]`.
fn fast_path_release_lacking_a_members_own_line(
    b_first: bool,
) -> (Lab, tempfile::TempDir, [CommitId; 2]) {
    let lab = lab::trunk_with(&[("notes.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n")]);
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab::edit_by_hand(
        &lab,
        "integration",
        &[("notes.txt", "1\n2\n3\n4\nfive\n6\n7\n8\n9\n")],
    );
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: five by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the fix: {}",
        both(&adopted)
    );
    let a1 = publish(&lab);
    let delta_notes = "1\n2\n3\n4\n5\n6\n7\neight\n9\n";
    lab.branch("feat/delta", "notes.txt", delta_notes);
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(
        included.status.success(),
        "fixture: include feat/delta: {}",
        both(&included)
    );
    let a2 = recipe_publish(&lab, &home);
    let ref_notes = "1\n2\n3\n4\nfive\n6\n7\neight\n9\n";
    assert_eq!(
        lab::file_at_revision(&lab, a2.as_str(), "notes.txt"),
        ref_notes,
        "fixture: A2's notes.txt holds the fix and feat/delta's `eight`"
    );
    let a_notes = "1\na-line\n2\n3\n4\nfive\n6\n7\neight\n9\n";
    let a = commit_files(
        &lab,
        "feat/a",
        a1.as_str(),
        &[("notes.txt", a_notes), ("a.txt", "a\n")],
    );
    let b_notes = "1\n2\n3\n4\nfive\n6\n7\n8\n9\n";
    let b = commit_files(
        &lab,
        "feat/b",
        a2.as_str(),
        &[("notes.txt", b_notes), ("b.txt", "b\n")],
    );
    let (members, parents) = if b_first {
        (["feat/b", "feat/a"], [a2.clone(), b, a])
    } else {
        (["feat/a", "feat/b"], [a2.clone(), a, b])
    };
    let p2 = compose(&lab, &[a2.as_str(), members[0], members[1]], |work| {
        std::fs::write(work.join("notes.txt"), ref_notes).expect("write notes.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        knives::jj::Repo::open(lab.work_path())
            .expect("open work checkout")
            .parent_commits(p2.as_str())
            .expect("read P2's parents"),
        parents,
        "fixture: P2 merges A2, then {} and {}",
        members[0],
        members[1]
    );
    (lab, home, [a2, p2])
}

#[test]
fn a_fast_path_release_that_lacks_a_members_own_line_is_refused_in_both_orders() {
    for b_first in [false, true] {
        // Given: [`fast_path_release_lacking_a_members_own_line`] in each
        // parent order: P2 holds A2's exact `notes.txt`, so it is on the fast
        // path and carries A1's fix, and it lacks `a-line`, which `feat/a`
        // adds and no later member changes.
        let (lab, home, [a2, p2]) = fast_path_release_lacking_a_members_own_line(b_first);
        let reference_notes = lab::file_at_revision(&lab, a2.as_str(), "notes.txt");
        let p2_notes = lab::file_at_revision(&lab, p2.as_str(), "notes.txt");
        assert_eq!(
            p2_notes, reference_notes,
            "fixture: P2's notes.txt equals A2's"
        );
        assert!(
            !p2_notes.lines().any(|line| line == "a-line"),
            "fixture: P2's file lacks a-line: {p2_notes}"
        );
        let before = entries(&home);
        let refusals = [
            "does not carry the fix by hand",
            "leaves undecided the fix",
            "give different files",
            "conflict in every order",
        ];

        // When: a plain cut runs, with no `--allow-loss`.
        let cut = knives_release(&lab, &home, &["cut"]);

        // Then: the fix is carried, and the cut is refused for `feat/a`'s
        // own `a-line`, which P2 lacks, in either parent order; it names no
        // fix refusal, names P2 in its first line, and records nothing.
        let out = both(&cut);
        let context = format!("b_first {b_first}");
        assert_eq!(cut.status.code(), Some(3), "{context}: {out}");
        for expected in [
            "lacks lines of",
            "feat/a",
            "notes.txt:2: added line lost ‹a-line›",
        ] {
            assert!(out.contains(expected), "{context}: {expected}: {out}");
        }
        for refusal in refusals {
            assert!(!out.contains(refusal), "{context}: {refusal}: {out}");
        }
        assert!(refusing_line(&out).contains(p2.short()), "{context}: {out}");
        assert_eq!(entries(&home), before, "{context}: {out}");

        // When: the cut runs again with `--allow-loss`.
        let recorded = knives_release(
            &lab,
            &home,
            &["cut", "--allow-loss", "fixture: losses judged"],
        );

        // Then: it goes ahead and records P2, with `a-line` recorded as lost
        // with the reason, and names no fix refusal.
        let allowed = format!("{context}, --allow-loss: {}", both(&recorded));
        assert_eq!(recorded.status.code(), Some(1), "{allowed}");
        for refusal in refusals {
            assert!(!allowed.contains(refusal), "{refusal}: {allowed}");
        }
        let event = newest_event(&home);
        assert!(
            event.text.starts_with("cut integration as"),
            "{event:?}\n{allowed}"
        );
        assert_eq!(
            event.evidence.first(),
            Some(&p2.as_str().to_owned()),
            "{allowed}"
        );
        for expected in [
            "lost: notes.txt:2 (feat/a@",
            "why lost: fixture: losses judged",
        ] {
            assert!(event.text.contains(expected), "{context}: {event:?}");
        }
    }
}

/// The trunk holds `notes.txt` (`1` to `9`, one per line); `feat/alpha` adds
/// `alpha.txt` alone; W0, its cut, pushed; `5` changed to `five` by hand and
/// adopted as A1, pushed; `feat/delta`, a branch on the trunk that changes
/// `2` to `two`, included and published by the recipe as A2, an earlier
/// recorded write holding `(two, five)` at lines 2 and 5; then `feat/delta`
/// extended to change `two` to `TWO`, `advance feat/delta`, and the recipe
/// again, as A3, the reference, holding `(TWO, five)`. `feat/x`, a commit on
/// the trunk, writes `(two, five)` (and adds `x.txt`); `feat/y`, a commit on
/// A2 and not on `feat/x`, writes `(deux, 5)` (and adds `y.txt`); P2, a hand
/// merge of A3, `feat/x` and `feat/y` holding `(deux, 5)`, published.
/// Returns the lab, its home and `[W0, A2, A3, P2]`.
fn unrelated_members_cancelling_a_touch() -> (Lab, tempfile::TempDir, [CommitId; 4]) {
    let lab = lab::trunk_with(&[("notes.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n")]);
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    let w0 = publish(&lab);
    lab::edit_by_hand(
        &lab,
        "integration",
        &[("notes.txt", "1\n2\n3\n4\nfive\n6\n7\n8\n9\n")],
    );
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: five by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the fix: {}",
        both(&adopted)
    );
    publish(&lab);
    lab.branch("feat/delta", "notes.txt", "1\ntwo\n3\n4\n5\n6\n7\n8\n9\n");
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(
        included.status.success(),
        "fixture: include feat/delta: {}",
        both(&included)
    );
    let a2 = recipe_publish(&lab, &home);
    assert_eq!(
        lab::file_at_revision(&lab, a2.as_str(), "notes.txt"),
        "1\ntwo\n3\n4\nfive\n6\n7\n8\n9\n",
        "fixture: A2 holds (two, five)"
    );
    lab::extend_branch(
        &lab,
        "feat/delta",
        "notes.txt",
        "1\nTWO\n3\n4\n5\n6\n7\n8\n9\n",
    );
    let advanced = knives_release(
        &lab,
        &home,
        &[
            "advance",
            "feat/delta",
            "--allow-loss",
            "fixture: feat/delta's own commit rewrites two as TWO",
        ],
    );
    assert!(
        went_ahead(&advanced),
        "fixture: advance feat/delta: {}",
        both(&advanced)
    );
    let a3 = recipe_publish(&lab, &home);
    assert_eq!(
        lab::file_at_revision(&lab, a3.as_str(), "notes.txt"),
        "1\nTWO\n3\n4\nfive\n6\n7\n8\n9\n",
        "fixture: A3 holds (TWO, five)"
    );
    let x_notes = "1\ntwo\n3\n4\nfive\n6\n7\n8\n9\n";
    commit_files(
        &lab,
        "feat/x",
        "main@origin",
        &[("notes.txt", x_notes), ("x.txt", "x\n")],
    );
    let y_notes = "1\ndeux\n3\n4\n5\n6\n7\n8\n9\n";
    commit_files(
        &lab,
        "feat/y",
        a2.as_str(),
        &[("notes.txt", y_notes), ("y.txt", "y\n")],
    );
    let p2 = compose(&lab, &[a3.as_str(), "feat/x", "feat/y"], |work| {
        std::fs::write(work.join("notes.txt"), y_notes).expect("write notes.txt");
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "notes.txt"),
        y_notes,
        "fixture: P2 holds (deux, 5)"
    );
    (lab, home, [w0, a2, a3, p2])
}

#[test]
fn unrelated_members_whose_touches_of_the_fixs_line_cancel_leave_the_file_undecided() {
    // Given: [`unrelated_members_cancelling_a_touch`]: W0's file holds `(2,
    // 5)` at lines 2 and 5; A1's fix changes `5` to `five`; A2, an earlier
    // recorded write, holds `(two, five)`; A3, the reference, holds `(TWO,
    // five)`; `feat/x`, built on the trunk, changes `(2, 5)` to `(two,
    // five)`; `feat/y`, built on A2 and not on `feat/x`, changes `(two, five)`
    // to `(deux, 5)`; P2 holds `(deux, 5)`. From A3's file, `feat/x`'s change
    // and `feat/y`'s change each conflict at line 2, so no order is clean
    // from the reference. From W0's file, `feat/x` then `feat/y` is clean and
    // gives P2's file, and `feat/y` then `feat/x` conflicts at line 2: the
    // net change touches line 2 only, yet both members touched line 5.
    let (lab, home, [w0, a2, a3, p2]) = unrelated_members_cancelling_a_touch();
    let baseline_notes = lab::file_at_revision(&lab, w0.as_str(), "notes.txt");
    let earlier_notes = lab::file_at_revision(&lab, a2.as_str(), "notes.txt");
    let reference_notes = lab::file_at_revision(&lab, a3.as_str(), "notes.txt");
    let x_notes = lab::file_at_revision(&lab, "feat/x", "notes.txt");
    let y_notes = lab::file_at_revision(&lab, "feat/y", "notes.txt");
    let p2_notes = lab::file_at_revision(&lab, p2.as_str(), "notes.txt");
    let (x_onto_ref, x_conflict) = git_merge_file(&reference_notes, &baseline_notes, &x_notes);
    assert!(
        x_onto_ref != Some(0) && x_conflict.starts_with("1\n<<<<<<<"),
        "fixture: feat/x's change onto A3's file conflicts at line 2: {x_conflict}"
    );
    let (y_onto_ref, y_conflict) = git_merge_file(&reference_notes, &earlier_notes, &y_notes);
    assert!(
        y_onto_ref != Some(0) && y_conflict.starts_with("1\n<<<<<<<"),
        "fixture: feat/y's change onto A3's file conflicts at line 2: {y_conflict}"
    );
    let (x_step, with_x) = git_merge_file(&baseline_notes, &baseline_notes, &x_notes);
    let (y_order, x_then_y) = git_merge_file(&with_x, &earlier_notes, &y_notes);
    assert_eq!(
        (x_step, y_order),
        (Some(0), Some(0)),
        "fixture: from W0, feat/x then feat/y is clean: {with_x}\n{x_then_y}"
    );
    assert_eq!(
        x_then_y, p2_notes,
        "fixture: from W0, feat/x then feat/y gives P2's file"
    );
    let (y_first, from_y) = git_merge_file(&baseline_notes, &earlier_notes, &y_notes);
    assert!(
        y_first != Some(0) && from_y.starts_with("1\n<<<<<<<"),
        "fixture: from W0, feat/y then feat/x conflicts at line 2: {from_y}"
    );
    assert_eq!(
        p2_notes.lines().nth(4),
        Some("5"),
        "fixture: P2's line 5 is the baseline's `5`"
    );
    assert_ne!(p2_notes, reference_notes, "fixture: P2's file is not A3's");
    let before = entries(&home);

    // When: two cuts run in turn: a plain cut, then a cut naming `notes.txt`
    // with `--allow-drop`.
    for args in [&["cut"][..], &["cut", "--allow-drop", "notes.txt"][..]] {
        let cut = knives_release(&lab, &home, args);

        // Then: no order is clean from the reference, and two members that
        // the reference does not hold change `notes.txt`, so the
        // established loss does not apply: each cut is refused as
        // undecided, naming `notes.txt`, saying that `--allow-drop` does not
        // settle it, never naming the waivable refusal, naming P2 in its
        // first line, and recording nothing: no cut event records P2.
        let out = both(&cut);
        let context = format!("{args:?}");
        assert_eq!(cut.status.code(), Some(3), "{context}: {out}");
        for expected in [
            "conflict in every order",
            "notes.txt",
            "--allow-drop does not settle this",
        ] {
            assert!(out.contains(expected), "{context}: {expected}: {out}");
        }
        assert!(
            !out.contains("does not carry the fix by hand"),
            "{context}: {out}"
        );
        assert!(refusing_line(&out).contains(p2.short()), "{context}: {out}");
        assert_eq!(entries(&home), before, "{context}: {out}");
        let records_p2 = entries(&home).iter().any(|event| {
            event.text.starts_with("cut integration as")
                && event.evidence.first().map(String::as_str) == Some(p2.as_str())
        });
        assert!(!records_p2, "{context}: {out}");
    }
}

#[test]
fn a_member_that_inserts_where_the_fix_inserts_leaves_the_file_undecided() {
    // Given: [`one_member_over_a_fix`]: the trunk's `notes.txt` is
    // `begin()`, `prepare()`, `send()`, `end()`; A1's fix inserts `guard()`
    // between `prepare()` and `send()`; `feat/v`, built on the trunk, the one
    // member that changes the file, replaces `prepare()` with `prepare_v2()`
    // and `guard()`; P2 holds `feat/v`'s `notes.txt`. Read against W0's file,
    // `feat/v`'s hunk ends where the fix's insertion is. By `git merge-file`,
    // `feat/v`'s change onto A1's file conflicts, `prepare()` against
    // `prepare_v2()`; onto W0's file it is clean and gives P2's file; the
    // fix's change replayed onto P2's file conflicts, `prepare_v2()` against
    // `prepare()`; and P2's file is not A1's.
    let trunk = "begin()\nprepare()\nsend()\nend()\n";
    let fixed = "begin()\nprepare()\nguard()\nsend()\nend()\n";
    let written = "begin()\nprepare_v2()\nguard()\nsend()\nend()\n";
    let (lab, home, [w0, a1, p2]) = one_member_over_a_fix((trunk, fixed), ("feat/v", written));
    let baseline_notes = lab::file_at_revision(&lab, w0.as_str(), "notes.txt");
    let adopted_notes = lab::file_at_revision(&lab, a1.as_str(), "notes.txt");
    let v_notes = lab::file_at_revision(&lab, "feat/v", "notes.txt");
    let p2_notes = lab::file_at_revision(&lab, p2.as_str(), "notes.txt");
    let (ref_code, from_ref) = git_merge_file(&adopted_notes, &baseline_notes, &v_notes);
    assert_eq!(
        ref_code,
        Some(1),
        "fixture: feat/v's change onto A1's file conflicts once: {from_ref}"
    );
    assert!(
        from_ref.starts_with("begin()\n<<<<<<<")
            && from_ref.contains("prepare()\n=======\nprepare_v2()\n")
            && from_ref.ends_with("\nguard()\nsend()\nend()\n"),
        "fixture: the conflict is prepare() against prepare_v2(): {from_ref}"
    );
    let (mirror_code, mirror) = git_merge_file(&baseline_notes, &baseline_notes, &v_notes);
    assert_eq!(
        mirror_code,
        Some(0),
        "fixture: feat/v's change onto W0's file is clean: {mirror}"
    );
    assert_eq!(mirror, p2_notes, "fixture: the mirror gives P2's file");
    let (replay_code, replayed) = git_merge_file(&p2_notes, &baseline_notes, &adopted_notes);
    assert_eq!(
        replay_code,
        Some(1),
        "fixture: the fix's change onto P2's file conflicts once: {replayed}"
    );
    assert!(
        replayed.starts_with("begin()\n<<<<<<<")
            && replayed.contains("prepare_v2()\n=======\nprepare()\n")
            && replayed.ends_with("\nguard()\nsend()\nend()\n"),
        "fixture: the conflict is prepare_v2() against prepare(): {replayed}"
    );
    assert_ne!(p2_notes, adopted_notes, "fixture: P2's file is not A1's");
    let before = entries(&home);

    // When: two cuts run in turn: a plain cut, then a cut naming `notes.txt`
    // with `--allow-drop`.
    for args in [&["cut"][..], &["cut", "--allow-drop", "notes.txt"][..]] {
        let cut = knives_release(&lab, &home, args);

        // Then: no order is clean from the reference, and `feat/v`'s hunk
        // meets the fix's hunk at an end, so it touches the fix: the fix is
        // not shown undone, and each cut is refused as undecided, naming
        // `notes.txt`, saying that `--allow-drop` does not settle it, never
        // naming the waivable refusal, naming P2 in its first line, and
        // recording nothing: no cut event records P2.
        let out = both(&cut);
        let context = format!("{args:?}");
        assert_eq!(cut.status.code(), Some(3), "{context}: {out}");
        for expected in [
            "conflict in every order",
            "notes.txt",
            "--allow-drop does not settle this",
        ] {
            assert!(out.contains(expected), "{context}: {expected}: {out}");
        }
        assert!(
            !out.contains("does not carry the fix by hand"),
            "{context}: {out}"
        );
        assert!(refusing_line(&out).contains(p2.short()), "{context}: {out}");
        assert_eq!(entries(&home), before, "{context}: {out}");
        let records_p2 = entries(&home).iter().any(|event| {
            event.text.starts_with("cut integration as")
                && event.evidence.first().map(String::as_str) == Some(p2.as_str())
        });
        assert!(!records_p2, "{context}: {out}");
    }
}

/// [`alpha_and_k_kept_through_the_carrier`]: W0 cuts `feat/alpha` (A) and
/// K on the trunk T0, and P, published by hand as a merge of W0 and
/// `feat/gamma`, is recorded by a plain cut that keeps A and K. Then upstream
/// lands K by a merge commit as pull request #7, so the upstream trunk
/// reaches K and T0 does not. Then, in the second clone, as another
/// session's machine, W2: a merge of A, K and `feat/y` (Y, a new member off
/// T0, pushed), fixed by hand in place, recorded as an adopt that replaces
/// P's recorded cut and lists A, K and Y, and pushed as `release-candidate`,
/// never published. Then P2, published by hand as a merge of P, its carrier,
/// and `feat/z`, a new member off T0 that does not hold K, with `resolution`
/// run on its working copy first, which no event records. Last, the work
/// checkout fetches W2, forgets `release-candidate` and abandons W2, so
/// nothing keeps it visible. Returns the lab, its home and `[W2, P2, K, Y]`.
fn corrects_over_a_kept_member_upstream_merged(
    resolution: impl FnOnce(&std::path::Path),
) -> (Lab, tempfile::TempDir, [CommitId; 4]) {
    let (lab, home, t0, p, [alpha, k]) = alpha_and_k_kept_through_the_carrier();
    lab.publish_pull("feat/k", 7);
    lab.merge_pull_with_merge_commit(7);
    assert!(
        reaches(&lab, "main@upstream", &k),
        "fixture: the upstream trunk reaches K"
    );
    assert!(
        !reaches(&lab, t0.as_str(), &k),
        "fixture: T0 does not reach K"
    );
    let y = commit_files(&lab, "feat/y", t0.as_str(), &[("y.txt", "y\n")]);
    lab.push_branch("feat/y");
    let members = [
        ("feat/alpha", alpha),
        ("feat/k", k.clone()),
        ("feat/y", y.clone()),
    ];
    let other = lab.second.as_path();
    lab.jj_at(other, ["git", "fetch", "--remote", "origin"]);
    let mut merge_args = vec!["new"];
    for (_, member) in &members {
        merge_args.extend(["-r", member.as_str()]);
    }
    merge_args.extend(["-m", "integration, fixed by hand in another clone"]);
    lab::jj_in(other, &merge_args);
    std::fs::write(other.join("fix.txt"), "fixed by hand\n").expect("fix by hand");
    lab.jj_at(
        other,
        ["bookmark", "create", "release-candidate", "-r", "@"],
    );
    lab.jj_at(other, ["new", "-r", "main@origin"]);
    lab.jj_at(
        other,
        [
            "git",
            "push",
            "--remote",
            "origin",
            "--bookmark",
            "release-candidate",
        ],
    );
    let w2 = knives::jj::Repo::open(other)
        .expect("open the other clone")
        .resolve_commit("release-candidate")
        .expect("resolve release-candidate");
    let delta = format!(
        "adopted: replaces the recorded cut {0}; measured against the recorded cut {0}; \
         changed beyond the baseline's conflicts: fix.txt (why: a fix by hand)",
        p.short()
    );
    lab::record_integration_edit_event((other, &home), (&w2, &delta), &members);
    // P2 is published first: publishing fetches `origin`, which holds
    // `release-candidate`, so W2 is hidden after it, as in a clone where
    // nothing keeps it visible.
    let z = commit_files(&lab, "feat/z", t0.as_str(), &[("z.txt", "z\n")]);
    assert!(
        !reaches(&lab, z.as_str(), &k),
        "fixture: `feat/z` does not hold K"
    );
    let p2 = compose(&lab, &[p.as_str(), "feat/z"], resolution);
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    assert_eq!(
        release_parents(&lab, "integration"),
        [p, z],
        "fixture: P2's parents are P and `feat/z`"
    );
    let p2_recorded = entries(&home)
        .iter()
        .any(|entry| entry.evidence.contains(&p2.as_str().to_owned()));
    assert!(!p2_recorded, "fixture: no event records P2");
    lab.fetch_work();
    assert_eq!(
        commit_at(&lab, "release-candidate@origin"),
        w2,
        "fixture: this clone fetched W2"
    );
    lab.jj_work([
        "bookmark",
        "forget",
        "--include-remotes",
        "release-candidate",
    ]);
    lab.jj_work(["abandon", w2.as_str()]);
    let work = knives::jj::Repo::open(lab.work_path()).expect("open the work checkout");
    assert!(
        !work.is_visible(&w2).expect("read what is visible"),
        "fixture: nothing keeps W2 visible"
    );
    let recorded = entries(&home);
    let mut writes = knives::release_model::recorded_write_events(&recorded, "integration");
    assert_eq!(
        writes.next().map(|(_, write)| write.commit),
        Some(w2.clone()),
        "fixture: W2 is integration's newest recorded write"
    );
    (lab, home, [w2, p2, k, y])
}

#[test]
fn a_corrects_withdrawal_reads_a_kept_member_upstream_merged_as_the_gate_does() {
    // Given: [`corrects_over_a_kept_member_upstream_merged`]: W2, an
    // unpublished adopt this clone does not keep visible, is the newest
    // recorded write and lists A, K and Y; P2, published, merges P, its
    // carrier, and `feat/z`, so it holds K only through its carrier and does
    // not hold Y; upstream merged K after P's base, T0.
    let (lab, home, [w2, p2, k, y]) = corrects_over_a_kept_member_upstream_merged(|_| {});
    let before = entries(&home).len();

    // When: the cut runs with `--corrects` naming W2.
    let corrected = knives_release(&lab, &home, &["cut", "--corrects", w2.as_str()]);
    let out = both(&corrected);

    // Then: it is not refused, and records P2 as the cut.
    assert_ne!(corrected.status.code(), Some(3), "{out}");
    let recorded = format!(
        "recorded published composition integration@origin ({}) as the cut",
        p2.short()
    );
    assert!(out.contains(&recorded), "{out}");
    // And: the withdrawal of W2 reads K as the gate does, a member P2 keeps
    // through its carrier: it names Y as the one member P2 does not carry,
    // and no withdrawal names K.
    let withdrew_lines: Vec<&str> = out
        .lines()
        .filter(|line| line.contains("withdrew integration's recorded write"))
        .collect();
    let w2_line = withdrew_lines
        .iter()
        .find(|line| line.contains(w2.short()))
        .unwrap_or_else(|| panic!("no withdrawal of W2: {out}"));
    let uncarried = format!("does not carry 1 member(s) of it: feat/y@{}", y.short());
    assert!(w2_line.contains(&uncarried), "{w2_line}\n{out}");
    assert!(
        withdrew_lines.iter().all(|line| !line.contains("feat/k")),
        "{out}"
    );
    // And: the ledger's withdrawal of W2, evidence W2 then P2, names Y and
    // not K.
    let after = entries(&home);
    let evidence = [w2.as_str().to_owned(), p2.as_str().to_owned()];
    let w2_entry = after
        .iter()
        .skip(before)
        .find(|entry| entry.evidence == evidence)
        .unwrap_or_else(|| panic!("no withdrawal entry of W2: {out}"));
    assert!(
        w2_entry.text.contains("feat/y") && !w2_entry.text.contains("feat/k"),
        "{w2_entry:?}"
    );
    // And: the cut event that follows keeps K as a member, and names K
    // neither dropped nor lost.
    let event = newest_event(&home);
    assert!(
        event.text.starts_with("cut integration as"),
        "{event:?}\n{out}"
    );
    assert_eq!(
        event.evidence.first(),
        Some(&p2.as_str().to_owned()),
        "{out}"
    );
    assert!(records_member(&event, &k), "{event:?}");
    assert!(!records_dropped(&event, &k), "{event:?}");
    assert!(!records_lost(&event, &k), "{event:?}");
    // And: read again, integration's recorded writes hold no W2.
    let w2_recorded = knives::release_model::recorded_write_events(&after, "integration")
        .any(|(_, write)| write.commit == w2);
    assert!(!w2_recorded, "{out}");
}

#[test]
fn a_corrects_withdrawal_names_no_kept_member_whose_line_the_published_commit_lost() {
    // Given: [`corrects_over_a_kept_member_upstream_merged`], with P2's hand
    // resolution dropping `alpha two` from `alpha.txt`: P2 keeps A only
    // through its carrier and lacks `alpha two`, a line of A that W2 held.
    let (lab, home, [w2, p2, k, y]) = corrects_over_a_kept_member_upstream_merged(|work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("write alpha.txt");
    });
    let alpha = commit_at(&lab, "feat/alpha");
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "alpha.txt"),
        "alpha one\n",
        "fixture: P2's alpha.txt lacks alpha two"
    );
    let shown = std::process::Command::new("jj")
        .args(["--ignore-working-copy", "file", "show", "-r", w2.as_str()])
        .arg("root:alpha.txt")
        .current_dir(&lab.second)
        .output()
        .expect("run jj file show in the other clone");
    let w2_alpha = String::from_utf8_lossy(&shown.stdout);
    assert!(
        w2_alpha.lines().any(|line| line == "alpha two"),
        "fixture: W2's alpha.txt holds alpha two: {w2_alpha}"
    );
    let before = entries(&home).len();

    // When: the cut runs with `--corrects` naming W2, and `--allow-loss`.
    let corrected = knives_release(
        &lab,
        &home,
        &[
            "cut",
            "--corrects",
            w2.as_str(),
            "--allow-loss",
            "fixture: losses judged",
        ],
    );
    let out = both(&corrected);

    // Then: it is not refused, and records P2 as the cut.
    assert_ne!(corrected.status.code(), Some(3), "{out}");
    let recorded = format!(
        "recorded published composition integration@origin ({}) as the cut",
        p2.short()
    );
    assert!(out.contains(&recorded), "{out}");
    // And: the withdrawal of W2 reads A as the cut event does, a member P2
    // keeps through its carrier whose line P2 lost: it names Y as the one
    // member P2 does not carry, and no withdrawal names A.
    let withdrew_lines: Vec<&str> = out
        .lines()
        .filter(|line| line.contains("withdrew integration's recorded write"))
        .collect();
    let w2_line = withdrew_lines
        .iter()
        .find(|line| line.contains(w2.short()))
        .unwrap_or_else(|| panic!("no withdrawal of W2: {out}"));
    let uncarried = format!("does not carry 1 member(s) of it: feat/y@{}", y.short());
    assert!(w2_line.contains(&uncarried), "{w2_line}\n{out}");
    assert!(
        withdrew_lines
            .iter()
            .all(|line| !line.contains("feat/alpha")),
        "{out}"
    );
    // And: the ledger's withdrawal of W2, evidence W2 then P2, names Y and
    // not A.
    let after = entries(&home);
    let evidence = [w2.as_str().to_owned(), p2.as_str().to_owned()];
    let w2_entry = after
        .iter()
        .skip(before)
        .find(|entry| entry.evidence == evidence)
        .unwrap_or_else(|| panic!("no withdrawal entry of W2: {out}"));
    assert!(
        w2_entry.text.contains("feat/y") && !w2_entry.text.contains("feat/alpha"),
        "{w2_entry:?}"
    );
    // And: the cut event that follows keeps A as a member and records its
    // line as lost, not A as dropped, and keeps K as a member.
    let event = newest_event(&home);
    assert!(
        event.text.starts_with("cut integration as"),
        "{event:?}\n{out}"
    );
    assert_eq!(
        event.evidence.first(),
        Some(&p2.as_str().to_owned()),
        "{out}"
    );
    assert!(records_member(&event, &alpha), "{event:?}");
    assert!(records_lost(&event, &alpha), "{event:?}");
    assert!(!records_dropped(&event, &alpha), "{event:?}");
    assert!(records_member(&event, &k), "{event:?}");
    // And: read again, integration's recorded writes hold no W2.
    let w2_recorded = knives::release_model::recorded_write_events(&after, "integration")
        .any(|(_, write)| write.commit == w2);
    assert!(!w2_recorded, "{out}");
}

#[derive(Clone, Copy, Debug)]
enum SupersessionPublication {
    Ref,
    Tag,
    Note(usize),
    None,
}

struct SupersessionLab {
    lab: Lab,
    home: tempfile::TempDir,
    reader: std::path::PathBuf,
    release: &'static str,
    next: &'static str,
    series: bool,
    writes: Vec<CommitId>,
    held: CommitId,
    published: CommitId,
    member: CommitId,
    replacement: CommitId,
}

fn supersession_output(argv: &[&str], output: &std::process::Output) {
    println!(
        "argv: {argv:?}\nexit: {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

fn supersession_release(
    (lab, home): (&Lab, &tempfile::TempDir),
    directory: &std::path::Path,
    series: bool,
    args: &[&str],
) -> std::process::Output {
    let mut selected = Vec::new();
    if series {
        selected.extend(["--series", "same-name"]);
    }
    selected.extend_from_slice(args);
    let mut command = lab::release_command(lab, home, lab::ReleaseOutput::Text, &selected);
    command.current_dir(directory);
    let output = command.output().expect("run native supersession CLI");
    supersession_output(&selected, &output);
    output
}

fn supersession_tool(
    directory: &std::path::Path,
    tool: &str,
    args: &[&str],
) -> std::process::Output {
    let output = std::process::Command::new(tool)
        .current_dir(directory)
        .args(args)
        .output()
        .expect("run native fixture observation");
    let mut command_line = vec![tool];
    command_line.extend_from_slice(args);
    supersession_output(&command_line, &output);
    output
}

fn supersession_event(home: &tempfile::TempDir, commit: &CommitId) -> knives::ledger::Entry {
    entries(home)
        .into_iter()
        .find(|event| {
            event.kind.is_event()
                && event
                    .evidence
                    .first()
                    .is_some_and(|id| id == commit.as_str())
        })
        .expect("native write has a ledger event")
}

/// No synthetic writes: Cut W1 -> include W2 -> adopt W3, then an advance
/// to a different change and an adopt P. Only the advance's loss-reference
/// fields are restored to the pre-retention ledger format, as in `AbsentCutLab`.
/// The reader has an independent jj index and the producing checkout is removed.
#[allow(
    clippy::too_many_lines,
    reason = "the native producer, independent reader and publication proofs form one fixture"
)]
fn supersession_lab(
    series: bool,
    publication: SupersessionPublication,
    keep_cut_in_hand: bool,
) -> SupersessionLab {
    let lab = Lab::new();
    for tool in ["jj", "git"] {
        let version = supersession_tool(lab.temp_path(), tool, &["--version"]);
        assert!(version.status.success(), "{}", both(&version));
    }
    if series {
        // Give the two series distinct fork points before creating members,
        // as two_base_lab and branch_on do in release_series.
        lab.upstream_branch("other-main", "other-main.txt", "another series base\n");
        lab.advance_upstream("same-name series main base\n");
    }
    let make_member = |name: &str, path: &str, content: &str| {
        if series {
            commit_files(&lab, name, "main@upstream", &[(path, content)]);
        } else {
            lab.branch(name, path, content);
        }
    };
    make_member("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    make_member("feat/beta", "beta.txt", "beta\n");
    let member = commit_at(&lab, "feat/alpha");
    let (home, _) = release_test_home(&lab);
    if series {
        let registry = home.path().join("repos.toml");
        let mut config = std::fs::read_to_string(&registry).expect("read registry");
        config
            .push_str("base = \"other-main\"\n\n[repos.demo.series.same-name]\nbase = \"main\"\n");
        std::fs::write(registry, config).expect("configure named series");
    }
    let (older, release, next) = if series {
        (
            "release/same-name/2026-08-04",
            "release/same-name/2026-08-05",
            "release/same-name/2026-08-06",
        )
    } else {
        (EVIDENCE_RELEASE, ABSENT_RELEASE, EVIDENCE_NEXT)
    };
    let run = |args: &[&str]| supersession_release((&lab, &home), lab.work_path(), series, args);
    let first = run(&["cut", older]);
    assert!(first.status.success(), "fixture H: {}", both(&first));
    let held = publish_dated(&lab, &home, older);
    let cut = run(&["cut", release]);
    assert!(cut.status.success(), "fixture W1: {}", both(&cut));
    let w1 = commit_at(&lab, release);
    make_member("feat/gamma", "gamma.txt", "gamma\n");
    let edit = run(&["include", "feat/gamma"]);
    assert!(edit.status.success(), "fixture W2: {}", both(&edit));
    let w2 = commit_at(&lab, release);
    lab.jj_work(["describe", "-r", release, "-m", "prepublication metadata"]);
    let adopt = run(&["adopt", release]);
    assert!(adopt.status.success(), "fixture W3: {}", both(&adopt));
    let w3 = commit_at(&lab, release);
    lab::extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha one\nalpha TWO\n");
    let replacement = commit_at(&lab, "feat/alpha");
    let advance = run(&[
        "advance",
        "feat/alpha",
        "--allow-loss",
        "replace alpha two before publication",
    ]);
    assert!(
        advance.status.success(),
        "fixture replacement: {}",
        both(&advance)
    );
    let advanced = commit_at(&lab, release);
    legacy_advance_event(&home, &advanced);
    lab.jj_work([
        "describe",
        "-r",
        release,
        "-m",
        "final publication metadata",
    ]);
    let final_adopt = run(&["adopt", release]);
    assert!(
        final_adopt.status.success(),
        "fixture P: {}",
        both(&final_adopt)
    );
    let published = commit_at(&lab, release);
    for branch in ["feat/alpha", "feat/beta", "feat/gamma"] {
        lab.push_branch(branch);
    }
    match publication {
        SupersessionPublication::Ref => lab.push_branch(release),
        SupersessionPublication::Tag => {
            lab.jj_work([
                "tag",
                "set",
                "same-name-published",
                "-r",
                published.as_str(),
            ]);
            let pushed = supersession_tool(
                lab.work_path(),
                "git",
                &["push", "origin", "refs/tags/same-name-published"],
            );
            assert!(pushed.status.success(), "fixture tag: {}", both(&pushed));
        }
        SupersessionPublication::Note(length) => {
            let note = lab::knives(
                &lab,
                &home,
                &[
                    "notch",
                    release,
                    "-m",
                    "record: published fixture",
                    "--evidence",
                    &published.as_str()[..length],
                    "--repo",
                    "demo",
                ],
            );
            supersession_output(
                &[
                    "notch",
                    release,
                    "--evidence",
                    &published.as_str()[..length],
                ],
                &note,
            );
            assert!(note.status.success(), "fixture note: {}", both(&note));
        }
        SupersessionPublication::None => {}
    }
    // No later retained write descends from these sibling compositions.
    // Remove only test-owned retention roots, modelling pre-retention history.
    let absent = if keep_cut_in_hand {
        vec![w2.clone(), w3.clone()]
    } else {
        vec![w1.clone(), w2.clone(), w3.clone()]
    };
    for write in absent.iter().chain([&advanced]) {
        lab::unpublish(&lab, write);
    }
    let reader = fresh_clone(&lab, "same-name-reader");
    // Note-only publication still needs P's real object; knives' own fetch
    // imports its retained adopt root, never the deleted W roots.
    let sync = lab::knives_sync(&lab, &home, &reader);
    supersession_output(&["sync", "demo", "--no-github"], &sync);
    assert!(
        matches!(sync.status.code(), Some(0 | 1)),
        "fixture sync: {}",
        both(&sync)
    );
    for branch in ["feat/alpha", "feat/beta", "feat/gamma"] {
        let remote = format!("{branch}@origin");
        lab.jj_at(&reader, ["bookmark", "track", &remote]);
    }
    lab.jj_at(
        &reader,
        ["bookmark", "set", release, "-r", published.as_str()],
    );
    let opened = knives::jj::Repo::open(&reader).expect("open independent reader");
    assert_ne!(
        opened.change_id_of(member.as_str()).expect("old change"),
        opened
            .change_id_of(replacement.as_str())
            .expect("replacement change"),
        "the replacement is not ordinary same-change succession"
    );
    assert!(
        opened
            .is_ancestor(&member, &replacement)
            .expect("replacement history")
    );
    for write in &absent {
        assert!(
            opened.resolve_commit(write.as_str()).is_err(),
            "fixture holds W {write}"
        );
        let observed = supersession_tool(
            &reader,
            "jj",
            &["log", "--no-graph", "-r", write.as_str(), "-T", "commit_id"],
        );
        assert!(
            !observed.status.success(),
            "fixture indexed absent W: {}",
            both(&observed)
        );
    }
    for commit in [&member, &replacement, &held, &published] {
        assert_eq!(
            opened
                .resolve_commit(commit.as_str())
                .expect("fixture held object"),
            *commit
        );
        let observed = supersession_tool(
            &reader,
            "jj",
            &[
                "log",
                "--no-graph",
                "-r",
                commit.as_str(),
                "-T",
                "commit_id",
            ],
        );
        assert!(observed.status.success(), "{}", both(&observed));
        assert_eq!(
            String::from_utf8_lossy(&observed.stdout).trim(),
            commit.as_str()
        );
    }
    let all = entries(&home);
    let config: knives::config::Registry =
        toml::from_str(&std::fs::read_to_string(home.path().join("repos.toml")).expect("registry"))
            .expect("parse registry");
    let mut entry = config.repos["demo"].clone();
    if series {
        entry = entry.for_series("same-name").expect("select named series");
    }
    let baseline = knives::release_model::CompositionBaseline::read(&all, &entry, None);
    assert_eq!(
        baseline.previous_cut.as_ref().expect("previous Cut").commit,
        w1
    );
    assert_eq!(
        baseline.newest_write.as_ref().expect("newest write").commit,
        published
    );
    assert_eq!(
        baseline.listing_write(&member).expect("listing M").commit,
        w3
    );
    for write in &absent {
        let recorded = baseline
            .writes
            .iter()
            .find(|recorded| recorded.commit == *write)
            .expect("recorded W");
        assert_eq!(recorded.name, release);
        assert!(
            baseline
                .stand_in(&opened, recorded)
                .expect("stand-in read")
                .is_none(),
            "fixture must reach supersession, not stand-in"
        );
    }
    assert!(supersession_event(&home, &w1).text.starts_with("cut "));
    assert!(supersession_event(&home, &w2).text.starts_with("edited "));
    assert!(supersession_event(&home, &w3).text.contains("adopted:"));
    assert_eq!(
        supersession_event(&home, &published).loss_references,
        [] as [String; 0]
    );
    let published_notes = knives::commands::release::PublishedNotes::read(&all, release);
    let ref_name = format!("{release}@origin");
    match publication {
        SupersessionPublication::Ref => {
            assert_eq!(
                opened
                    .resolve_commit(&ref_name)
                    .expect("exact R publish ref"),
                published
            );
            assert!(!published_notes.note_publishes(&published));
        }
        SupersessionPublication::Tag => {
            assert!(
                opened.resolve_commit(&ref_name).is_err(),
                "tag-only must have no R publish ref"
            );
            assert_ne!(
                opened.tags_on(&published).expect("native tags"),
                [] as [String; 0]
            );
            assert!(!published_notes.note_publishes(&published));
        }
        SupersessionPublication::Note(length) => {
            assert!(
                opened.resolve_commit(&ref_name).is_err(),
                "note-only must have no R publish ref"
            );
            assert_eq!(
                opened.tags_on(&published).expect("native tags"),
                [] as [String; 0]
            );
            assert!(published_notes.note_publishes(&published));
            assert!(
                all.iter()
                    .any(|event| event.subject.as_deref() == Some(release)
                        && event.kind == knives::ledger::Kind::Note
                        && event.evidence == [published.as_str()[..length].to_owned()])
            );
        }
        SupersessionPublication::None => {
            assert!(opened.resolve_commit(&ref_name).is_err());
            assert_eq!(
                opened.tags_on(&published).expect("native tags"),
                [] as [String; 0]
            );
            assert!(!published_notes.note_publishes(&published));
        }
    }
    let refs = supersession_tool(&reader, "git", &["show-ref", "--heads", "--tags"]);
    assert!(
        refs.status.success(),
        "fixture ref capture: {}",
        both(&refs)
    );
    for (path, event) in knives::ledger::Ledger::at(lab::ledger_path(home.path()))
        .entry_reads()
        .expect("ledger files")
    {
        event.expect("parse fixture event");
        println!(
            "ledger {}:\n{}",
            path.display(),
            std::fs::read_to_string(&path).expect("encoded ledger bytes")
        );
    }
    assert_ne!(
        std::fs::canonicalize(reader.join(".jj/repo/op_store")).expect("reader operation store"),
        std::fs::canonicalize(lab.work_path().join(".jj/repo/op_store"))
            .expect("producer operation store")
    );
    drop(opened);
    lab::historical_capture::record_before_removal(lab.work_path(), "supersession producer");
    std::fs::remove_dir_all(lab.work_path()).expect("remove the producer and its operation log");
    assert!(
        !lab.work_path().exists(),
        "the dead producer is unavailable"
    );
    SupersessionLab {
        lab,
        home,
        reader,
        release,
        next,
        series,
        writes: absent,
        held: if keep_cut_in_hand { w1 } else { held },
        published,
        member,
        replacement,
    }
}

fn assert_supersession_evidence(out: &str, fixture: &SupersessionLab) {
    for write in &fixture.writes {
        assert!(
            out.lines().any(|line| line.contains(write.short())
                && line.contains(fixture.release)
                && line.contains(fixture.published.short())
                && line.to_ascii_lowercase().contains("supersed")),
            "missing W/R/P evidence for {write}: {out}"
        );
    }
    assert!(
        out.lines().any(|line| line.contains(fixture.held.short())
            && (line.contains("reference") || line.contains("read against"))),
        "missing effective H evidence: {out}"
    );
    assert!(
        !out.contains("parents in order"),
        "must not substitute stand-in: {out}"
    );
}

/// A ref-only publication remains editable under the existing policy. Add
/// a neutral member after P so its next cut is not an identical re-cut of
/// R@origin. Do not add a tag or publication note merely to pass that gate.
#[allow(
    clippy::too_many_lines,
    reason = "the neutral edit and the retained exact-name publication require separate native proofs"
)]
fn supersession_distinct_candidate(fixture: &SupersessionLab) -> CommitId {
    let reader = &fixture.reader;
    fixture.lab.jj_at(
        reader,
        ["new", "-r", "main@origin", "-m", "neutral next-cut member"],
    );
    std::fs::write(reader.join("neutral.txt"), "neutral next-cut content\n")
        .expect("write neutral next-cut member");
    fixture
        .lab
        .jj_at(reader, ["bookmark", "create", "feat/neutral", "-r", "@"]);
    fixture.lab.jj_at(reader, ["new", "-r", "main@origin"]);
    let included = supersession_release(
        (&fixture.lab, &fixture.home),
        reader,
        fixture.series,
        &["include", "feat/neutral"],
    );
    assert!(
        included.status.success(),
        "fixture neutral include: {}",
        both(&included)
    );
    let opened = knives::jj::Repo::open(reader).expect("open distinct candidate");
    let candidate = opened
        .resolve_commit(fixture.release)
        .expect("in-hand candidate");
    assert_ne!(candidate, fixture.published);
    assert_eq!(
        lab::file_at_revision_in(reader, candidate.as_str(), "neutral.txt"),
        "neutral next-cut content\n"
    );
    assert_eq!(
        lab::file_at_revision_in(reader, candidate.as_str(), "alpha.txt"),
        "alpha one\nalpha TWO\n"
    );
    assert_eq!(
        opened
            .resolve_commit(&format!("{}@origin", fixture.release))
            .expect("unchanged exact R publication"),
        fixture.published
    );
    let all = entries(&fixture.home);
    let notes = knives::commands::release::PublishedNotes::read(&all, fixture.release);
    assert!(!notes.note_publishes(&fixture.published));
    assert_eq!(
        opened
            .tags_on(&fixture.published)
            .expect("native publication tags"),
        [] as [String; 0]
    );
    let registry: knives::config::Registry = toml::from_str(
        &std::fs::read_to_string(fixture.home.path().join("repos.toml")).expect("registry"),
    )
    .expect("parse registry");
    let entry = &registry.repos["demo"];
    let baseline = knives::release_model::CompositionBaseline::read(&all, entry, None);
    assert_eq!(
        baseline
            .newest_write
            .as_ref()
            .expect("neutral newest write")
            .commit,
        candidate
    );
    let position = |commit: &CommitId| {
        baseline
            .writes
            .iter()
            .position(|write| write.commit == *commit)
            .expect("active recorded write")
    };
    assert!(position(&candidate) < position(&fixture.published));
    for write in &fixture.writes {
        assert!(position(&fixture.published) < position(write));
    }
    assert_eq!(
        baseline
            .listing_write(&fixture.member)
            .expect("unchanged absent listing")
            .commit,
        *fixture.writes.last().expect("absent listing")
    );
    assert!(!notes.note_publishes(&candidate));
    assert_eq!(
        opened.tags_on(&candidate).expect("native follow-up tags"),
        [] as [String; 0]
    );
    assert!(
        !knives::commands::release::publish_remote_holds(
            &opened,
            &candidate,
            Some(&fixture.published)
        )
        .expect("follow-up is not published")
    );
    candidate
}

/// Prove setup reaches an ordinary lost line, not an unresolved path or an
/// added-file ambiguity that the edit readers deliberately leave alone.
fn assert_supersession_alpha_loss(
    opened: &knives::jj::Repo,
    member: &CommitId,
    subject: &CommitId,
) {
    let trunk = opened.resolve_commit("main@upstream").expect("alpha trunk");
    let base = opened
        .fork_point_of(std::slice::from_ref(member), &trunk)
        .expect("alpha base");
    let lines = opened
        .member_lines("feat/alpha", (&base, member), subject)
        .expect("native alpha loss");
    assert_eq!(lines.lost.len(), 1, "{lines:?}");
    let lost = &lines.lost[0];
    assert_eq!(lost.path, "alpha.txt");
    assert_eq!(lost.kind, knives::own_lines::LostKind::Added);
    assert_eq!(lost.line, Some(2));
    assert_eq!(lost.text.as_deref(), Some("alpha two"));
    assert!(!lost.carried_forward);
    println!(
        "native alpha loss: {}",
        serde_json::to_string(&lines).expect("encode native loss")
    );
}

#[allow(
    clippy::too_many_lines,
    reason = "all four publication variants assert the native refusal, successful event and exact references"
)]
#[test]
fn a_dated_cut_supersedes_unreachable_prepublish_writes_on_a_published_release_without_oplog() {
    let variants = [
        ("dated-publish-ref", false, SupersessionPublication::Ref),
        ("series-tag-only", true, SupersessionPublication::Tag),
        ("dated-note-7", false, SupersessionPublication::Note(7)),
        ("series-note-8", true, SupersessionPublication::Note(8)),
    ];
    for (id, series, publication) in variants {
        let fixture = supersession_lab(series, publication, false);
        let in_hand = if matches!(publication, SupersessionPublication::Ref) {
            Some(supersession_distinct_candidate(&fixture))
        } else {
            None
        };
        let before = entries(&fixture.home);
        let before_names = lab::visible_commits_and_bookmarks(&fixture.reader).1;
        let refused = supersession_release(
            (&fixture.lab, &fixture.home),
            &fixture.reader,
            fixture.series,
            &["cut", fixture.next],
        );
        assert_eq!(entries(&fixture.home), before, "{}", both(&refused));
        assert_eq!(
            lab::visible_commits_and_bookmarks(&fixture.reader).1,
            before_names
        );
        let cut = supersession_release(
            (&fixture.lab, &fixture.home),
            &fixture.reader,
            fixture.series,
            &[
                "cut",
                fixture.next,
                "--allow-loss",
                "the published replacement deliberately rewrote alpha two",
            ],
        );
        let out = both(&cut);
        // At the base this is the first behavior assertion that fails:
        // valid native setup, exit 3, naming the genuinely absent W.
        if cut.status.code() == Some(3) {
            assert!(
                out.contains("this repository does not hold that commit")
                    && out.contains("fetch ")
                    && fixture
                        .writes
                        .iter()
                        .any(|write| out.contains(write.short())),
                "BET2661_R1_FIXTURE expected the absent listing's unread cause, not another refusal\n{out}"
            );
        }
        assert!(
            matches!(cut.status.code(), Some(0 | 1)),
            "BET2661_R1_CANDIDATE {id}\n{out}"
        );
        if let Some(in_hand) = in_hand {
            // The neutral include leaves R@origin at P. Existing DoubleCut
            // accounting reports that real local edit as a finding, not a
            // refusal; the complete successful cut event is checked below.
            assert_eq!(cut.status.code(), Some(1), "{out}");
            assert!(
                out.lines().any(|line| {
                    line.contains(&format!("{} names both ", fixture.release))
                        && line.contains(in_hand.short())
                        && line.contains(fixture.published.short())
                        && line.contains("and their trees differ (1 files)")
                }),
                "{out}"
            );
        } else {
            assert_eq!(cut.status.code(), Some(0), "{out}");
        }
        assert_eq!(refused.status.code(), Some(3), "{}", both(&refused));
        assert!(
            both(&refused).contains("alpha two") && both(&refused).contains("--allow-loss"),
            "{}",
            both(&refused)
        );
        assert_supersession_evidence(&both(&refused), &fixture);
        assert_supersession_evidence(&out, &fixture);
        assert!(!out.contains("unread") && !out.contains("fetch "), "{out}");
        let after = entries(&fixture.home);
        assert_eq!(
            &after[..before.len()],
            before.as_slice(),
            "historical ledger changed"
        );
        assert_eq!(after.len(), before.len() + 1, "{out}");
        let event = after.last().expect("appended candidate cut");
        assert_eq!(event.subject.as_deref(), Some(fixture.next));
        assert_eq!(
            event.loss_references,
            [fixture.member.as_str()],
            "{event:?}"
        );
        assert!(records_lost(event, &fixture.member), "{event:?}");
        assert!(!records_dropped(event, &fixture.member), "{event:?}");
        assert!(
            event
                .parents
                .iter()
                .any(|parent| parent.commit == fixture.replacement.as_str()),
            "{event:?}"
        );
        assert!(
            !event
                .parents
                .iter()
                .any(|parent| parent.commit == fixture.member.as_str()),
            "{event:?}"
        );
        assert!(
            event.text.contains("; lost: ") && event.text.contains("; why lost: "),
            "{event:?}"
        );
        println!("PASS S1 {id}");
    }
}

/// Put a real commit with these parents and files under `name`, then step
/// off it. This is the same hand-composition recipe as `compose`.
fn supersession_on(lab: &Lab, name: &str, parents: &[&str], files: &[(&str, &str)]) -> CommitId {
    let mut args = vec!["new"];
    for parent in parents {
        args.extend(["-r", *parent]);
    }
    args.extend(["-m", name]);
    lab::jj_in(lab.work_path(), &args);
    for (path, content) in files {
        std::fs::write(lab.work_path().join(path), content).expect("write native composition");
    }
    lab.jj_work(["bookmark", "set", name, "-r", "@", "--allow-backwards"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    commit_at(lab, name)
}

/// Historical H keeps alpha in evidence, not as a Git parent. Three later
/// native writes still list alpha; P deliberately drops its redundant
/// membership while m1 and m2 retain its history. No event is edited.
#[allow(
    clippy::too_many_lines,
    reason = "the Historical predecessor and absent native writes are one ordered fixture"
)]
fn inherited_supersession_lab(qualifying: bool) -> SupersessionLab {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let member = commit_at(&lab, "feat/alpha");
    let home = fixed_home(&lab);
    let run = |args: &[&str]| supersession_release((&lab, &home), lab.work_path(), false, args);
    let first = run(&["cut"]);
    assert!(
        first.status.success(),
        "fixture initial fixed cut: {}",
        both(&first)
    );
    let w0 = publish(&lab);
    let predecessor = supersession_on(
        &lab,
        "integration",
        &[w0.as_str()],
        &[("fix.txt", "predecessor fix\n")],
    );
    publish(&lab);
    record_publication(&lab, &home, ("integration", &predecessor));
    let first_record = run(&["cut", "--at", predecessor.as_str()]);
    assert!(
        first_record.status.success(),
        "fixture predecessor: {}",
        both(&first_record)
    );
    let m1 = supersession_on(
        &lab,
        "feat/m1",
        &[predecessor.as_str()],
        &[("m1.txt", "m1\n")],
    );
    let m2 = supersession_on(
        &lab,
        "feat/m2",
        &[predecessor.as_str()],
        &[("m2.txt", "m2\n")],
    );
    let held = supersession_on(&lab, "integration", &[m1.as_str(), m2.as_str()], &[]);
    publish(&lab);
    record_publication(&lab, &home, ("integration", &held));
    let tree_revision = format!("{}^{{tree}}", held.as_str());
    let tree = lab::git_output(&lab.temp_origin(), ["rev-parse", &tree_revision]);
    let historical = run(&[
        "cut",
        "--at",
        held.as_str(),
        "--predecessor",
        predecessor.as_str(),
        "--member",
        m1.as_str(),
        "--member",
        m2.as_str(),
        "--tree",
        &tree,
    ]);
    assert!(
        historical.status.success(),
        "fixture Historical H: {}",
        both(&historical)
    );
    let event = supersession_event(&home, &held);
    assert_eq!(event.kind, knives::ledger::Kind::Historical);
    assert!(
        event.evidence.iter().any(|id| id == member.as_str()),
        "{event:?}"
    );
    assert!(
        !event
            .parents
            .iter()
            .any(|parent| parent.commit == member.as_str()),
        "{event:?}"
    );
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let included = run(&["include", "feat/gamma"]);
    assert!(included.status.success(), "fixture W1: {}", both(&included));
    let w1 = commit_at(&lab, "integration");
    lab.jj_work([
        "describe",
        "-r",
        "integration",
        "-m",
        "native intermediate metadata",
    ]);
    let adopted = run(&["adopt", "integration"]);
    assert!(adopted.status.success(), "fixture W2: {}", both(&adopted));
    let w2 = commit_at(&lab, "integration");
    lab.branch("feat/delta", "delta.txt", "delta\n");
    let included = run(&["include", "feat/delta"]);
    assert!(included.status.success(), "fixture W3: {}", both(&included));
    let w3 = commit_at(&lab, "integration");
    let dropped = run(&[
        "drop",
        "feat/alpha",
        "--why",
        "m1 and m2 retain alpha through the predecessor",
    ]);
    assert!(dropped.status.success(), "fixture P: {}", both(&dropped));
    let published = commit_at(&lab, "integration");
    if qualifying {
        record_publication(&lab, &home, ("integration", &published));
    }
    let last = supersession_event(&home, &published);
    assert!(
        !last.evidence.iter().any(|id| id == member.as_str()),
        "{last:?}"
    );
    assert!(
        !last.loss_references.iter().any(|id| id == member.as_str()),
        "{last:?}"
    );
    for branch in [
        "feat/alpha",
        "feat/m1",
        "feat/m2",
        "feat/gamma",
        "feat/delta",
    ] {
        lab.push_branch(branch);
    }
    lab.branch("feat/incoming", "incoming.txt", "incoming\n");
    lab.push_branch("feat/incoming");
    for write in [&w1, &w2, &w3] {
        lab::unpublish(&lab, write);
    }
    let reader = fresh_clone(&lab, "inherited-supersession-reader");
    let sync = lab::knives_sync(&lab, &home, &reader);
    supersession_output(&["sync", "demo", "--no-github"], &sync);
    assert!(matches!(sync.status.code(), Some(0 | 1)), "{}", both(&sync));
    for branch in [
        "feat/alpha",
        "feat/m1",
        "feat/m2",
        "feat/gamma",
        "feat/delta",
        "feat/incoming",
    ] {
        let remote = format!("{branch}@origin");
        lab.jj_at(&reader, ["bookmark", "track", &remote]);
    }
    // H, not P, is the in-hand composition. Its stored Historical evidence
    // supplies inherited alpha; the *newest* listing is still absent W3.
    lab.jj_at(
        &reader,
        [
            "bookmark",
            "set",
            "integration",
            "-r",
            held.as_str(),
            "--allow-backwards",
        ],
    );
    assert_eq!(
        lab::file_at_revision_in(&reader, "feat/m1", "alpha.txt"),
        "alpha one\nalpha two\n"
    );
    lab.jj_at(&reader, ["edit", "feat/m1", "--ignore-immutable"]);
    std::fs::write(reader.join("alpha.txt"), "alpha one\n")
        .expect("rewrite member over inherited alpha");
    // This command snapshots the changed working copy. The flag on `edit`
    // does not carry across invocations: without it here, m1 is immutable
    // through integration@origin, so jj puts the edit in a new child instead
    // of rewriting m1 and rebasing the local Historical H.
    lab.jj_at(&reader, ["new", "-r", "main@origin", "--ignore-immutable"]);
    let opened = knives::jj::Repo::open(&reader).expect("open Historical reader");
    let replacement = opened.resolve_commit("feat/m1").expect("rewritten member");
    assert_ne!(replacement, m1);
    assert_eq!(
        opened
            .change_id_of(m1.as_str())
            .expect("original member change"),
        opened
            .change_id_of(replacement.as_str())
            .expect("rewritten member change")
    );
    let current = opened
        .resolve_commit("integration")
        .expect("rewritten H in hand");
    assert_ne!(current, held);
    let all = entries(&home);
    let config: knives::config::Registry =
        toml::from_str(&std::fs::read_to_string(home.path().join("repos.toml")).expect("registry"))
            .expect("parse registry");
    let baseline =
        knives::release_model::CompositionBaseline::read(&all, &config.repos["demo"], None);
    assert_eq!(
        baseline
            .newest_write
            .as_ref()
            .expect("newest fixed write")
            .commit,
        published
    );
    assert_eq!(
        baseline
            .listing_write_before(&member, &w1)
            .expect("older Historical listing")
            .commit,
        held
    );
    assert_eq!(
        opened
            .resolve_commit("integration@origin")
            .expect("fixed publish ref"),
        held
    );
    assert_eq!(
        opened.tags_on(&published).expect("native publication tags"),
        [] as [String; 0]
    );
    assert!(
        !knives::commands::release::publish_remote_holds(&opened, &published, Some(&held))
            .expect("P has no publish-ref proof")
    );
    assert_eq!(
        baseline
            .listing_write(&member)
            .expect("absent kept-member listing")
            .commit,
        w3
    );
    let writes =
        knives::release_model::EarlierWrites::read(&opened, "integration", &all, Some(&held))
            .expect("read real writes");
    let trunk = opened.resolve_commit("main@upstream").expect("trunk");
    let base =
        knives::commands::release::members_base(&opened, &current, &trunk).expect("members base");
    let reading = knives::release_model::read_release_in_hand(
        &opened,
        (&all, "integration"),
        (&writes, &current),
        Some(&base),
    )
    .expect("real Historical reading");
    assert_eq!(reading.inherited_predecessor, Some(predecessor));
    assert!(
        reading.unmerged().contains(&member),
        "must reach inherited reader: {reading:?}"
    );
    assert_supersession_alpha_loss(&opened, &member, &current);
    assert_eq!(
        lab::file_at_revision_in(&reader, "integration", "alpha.txt"),
        "alpha one\n"
    );
    for write in [&w1, &w2, &w3] {
        let listing = baseline
            .writes
            .iter()
            .find(|listing| listing.commit == *write)
            .expect("recorded fixed listing");
        assert_eq!(listing.name, "integration");
        assert!(
            baseline
                .stand_in(&opened, listing)
                .expect("stand-in read")
                .is_none()
        );
        assert!(
            opened
                .held_commit(write.as_str())
                .expect("native absence")
                .is_none()
        );
    }
    for commit in [&member, &held, &published] {
        assert_eq!(
            opened.held_commit(commit.as_str()).expect("native object"),
            Some(commit.clone())
        );
    }
    assert_eq!(
        knives::commands::release::PublishedNotes::read(&all, "integration")
            .note_publishes(&published),
        qualifying
    );
    println!(
        "native inherited reference R=integration W={w3} P={published} H={held} qualifying={qualifying}; baseline={:?}",
        baseline
            .writes
            .iter()
            .map(|write| &write.commit)
            .collect::<Vec<_>>()
    );
    drop(opened);
    lab::historical_capture::record_before_removal(
        lab.work_path(),
        "Historical supersession producer",
    );
    std::fs::remove_dir_all(lab.work_path()).expect("remove Historical producer");
    SupersessionLab {
        lab,
        home,
        reader,
        release: "integration",
        next: "integration",
        series: false,
        writes: vec![w1, w2, w3],
        held,
        published,
        member,
        replacement,
    }
}

/// C is a held, actually conflicted advance retaining its old tip. P is a
/// later include with a different member set and no old-tip reference.
/// Adopting C's resolution must therefore match C, not P, and ask
/// `listing_write_before(C)`, whose answer is the absent W3.
#[allow(
    clippy::too_many_lines,
    reason = "the earlier accepted loss and native conflict sides establish one reference-reading fixture"
)]
fn conflicted_supersession_lab(qualifying: bool) -> SupersessionLab {
    let (lab, home) = lab::adopted_release(lab::Resolution::DVersion);
    let member = commit_at(&lab, "feat/d");
    // Same native recipe as old_line_absent_from_every_conflict_side(true):
    // H already records D's line 6 absent, and the later advance leaves no
    // added conflict side holding it. Only the earlier-reference read can
    // distinguish carry-forward from a newly stated loss.
    lab::edit_by_hand(
        &lab,
        EVIDENCE_RELEASE,
        &[("f", &lab::f_with(&[(5, "compare_fix ()")]))],
    );
    lab::adopt(&lab, &home, EVIDENCE_RELEASE, "review: retire d809_only");
    let held = publish_dated(&lab, &home, EVIDENCE_RELEASE);
    let run = |args: &[&str]| supersession_release((&lab, &home), lab.work_path(), false, args);
    let cut = run(&["cut", ABSENT_RELEASE]);
    assert!(cut.status.success(), "fixture W1: {}", both(&cut));
    let w1 = commit_at(&lab, ABSENT_RELEASE);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let include = run(&["include", "feat/gamma"]);
    assert!(include.status.success(), "fixture W2: {}", both(&include));
    let w2 = commit_at(&lab, ABSENT_RELEASE);
    lab.jj_work([
        "describe",
        "-r",
        ABSENT_RELEASE,
        "-m",
        "native intermediate metadata",
    ]);
    let adopt = run(&["adopt", ABSENT_RELEASE, "--why", "native intermediate"]);
    assert!(adopt.status.success(), "fixture W3: {}", both(&adopt));
    let w3 = commit_at(&lab, ABSENT_RELEASE);
    lab::extend_branch(
        &lab,
        "feat/d",
        "f",
        &lab::f_with(&[(5, "other_fix ()"), (6, "new_six ()")]),
    );
    let replacement = commit_at(&lab, "feat/d");
    let advance = run(&["advance", "feat/d"]);
    assert!(
        advance.status.success(),
        "fixture conflicted C: {}",
        both(&advance)
    );
    let conflict = commit_at(&lab, ABSENT_RELEASE);
    assert_eq!(lab::conflicts_of(&lab, ABSENT_RELEASE), ["f"]);
    assert_eq!(
        supersession_event(&home, &conflict).loss_references,
        [member.as_str()]
    );
    lab.branch("feat/delta", "delta.txt", "delta\n");
    let include = run(&["include", "feat/delta"]);
    assert!(
        include.status.success(),
        "fixture later P: {}",
        both(&include)
    );
    let published = commit_at(&lab, ABSENT_RELEASE);
    assert_eq!(
        supersession_event(&home, &published).loss_references,
        [] as [String; 0]
    );
    if qualifying {
        record_publication(&lab, &home, (ABSENT_RELEASE, &published));
    }
    for branch in ["feat/d", "feat/a", "feat/m", "feat/gamma", "feat/delta"] {
        lab.push_branch(branch);
    }
    for write in [&w1, &w2, &w3] {
        lab::unpublish(&lab, write);
    }
    let reader = fresh_clone(&lab, "conflicted-supersession-reader");
    let sync = lab::knives_sync(&lab, &home, &reader);
    supersession_output(&["sync", "demo", "--no-github"], &sync);
    assert!(matches!(sync.status.code(), Some(0 | 1)), "{}", both(&sync));
    for branch in ["feat/d", "feat/a", "feat/m", "feat/gamma", "feat/delta"] {
        let remote = format!("{branch}@origin");
        lab.jj_at(&reader, ["bookmark", "track", &remote]);
    }
    let opened = knives::jj::Repo::open(&reader).expect("open conflict reader");
    let all = entries(&home);
    let entry = lab::lab_entry(&lab);
    let baseline = knives::release_model::CompositionBaseline::read(&all, &entry, None);
    assert_eq!(
        baseline
            .listing_write_before(&member, &conflict)
            .expect("C's older listing")
            .commit,
        w3
    );
    for (write, earlier) in [(&w3, &w2), (&w2, &w1), (&w1, &held)] {
        let listing = baseline
            .listing_write_before(&member, write)
            .expect("older listing");
        assert_eq!(listing.commit, *earlier);
    }
    assert!(
        opened
            .resolve_commit(&format!("{ABSENT_RELEASE}@origin"))
            .is_err()
    );
    assert_eq!(
        opened.tags_on(&published).expect("native tags"),
        [] as [String; 0]
    );
    let trunk = opened
        .resolve_commit("main@upstream")
        .expect("conflict trunk");
    let parents = opened
        .parent_commits(conflict.as_str())
        .expect("C's real parents");
    let base = opened
        .unpinned_member_base(&member, &trunk, &parents)
        .expect("old-tip base");
    let before = opened
        .member_lines("feat/d", (&base, &member), &held)
        .expect("H's old-tip lines");
    let lost_six = |line: &knives::own_lines::Lost| {
        line.path == "f"
            && line.kind == knives::own_lines::LostKind::Added
            && line.line == Some(6)
            && line.text.as_deref() == Some("let l6 = d809_only ()")
    };
    assert!(
        before.lost.iter().any(lost_six),
        "H must already lack line 6: {before:?}"
    );
    let sides = opened
        .member_lines_by_side("feat/d", (&base, &member), (&conflict, "f"))
        .expect("native conflict sides")
        .expect("readable conflict sides");
    assert_ne!(sides, [] as [knives::own_lines::MemberLines; 0]);
    assert!(
        sides.iter().all(|side| side.lost.iter().any(lost_six)),
        "every added side must lack line 6: {sides:?}"
    );
    println!(
        "native old-tip evidence R={ABSENT_RELEASE} W={} P={} H={} C={}: H={} sides={}",
        w3,
        published,
        held,
        conflict,
        serde_json::to_string(&before).expect("encode H reading"),
        serde_json::to_string(&sides).expect("encode conflict sides")
    );
    assert_eq!(
        opened
            .conflicted_files(conflict.as_str())
            .expect("actual C conflict"),
        ["f"]
    );
    for write in [&w1, &w2, &w3] {
        let listing = baseline
            .writes
            .iter()
            .find(|listing| listing.commit == *write)
            .expect("recorded conflict listing");
        assert_eq!(listing.name, ABSENT_RELEASE);
        assert!(
            baseline
                .stand_in(&opened, listing)
                .expect("stand-in read")
                .is_none()
        );
        assert!(
            opened
                .held_commit(write.as_str())
                .expect("native absence")
                .is_none()
        );
    }
    for commit in [&member, &held, &published, &conflict] {
        assert_eq!(
            opened.held_commit(commit.as_str()).expect("native object"),
            Some(commit.clone())
        );
    }
    assert_eq!(
        knives::commands::release::PublishedNotes::read(&all, ABSENT_RELEASE)
            .note_publishes(&published),
        qualifying
    );
    drop(opened);
    lab.jj_at(
        &reader,
        ["bookmark", "set", ABSENT_RELEASE, "-r", conflict.as_str()],
    );
    lab.jj_at(&reader, ["edit", ABSENT_RELEASE]);
    let resolution = lab::f_with(&[(5, "other_fix ()"), (6, "new_six ()")]).replacen(
        "let l5 = other_fix ()\n",
        "let l5 = compare_fix ()\nlet l5 = other_fix ()\n",
        1,
    );
    std::fs::write(reader.join("f"), resolution).expect("resolve C's actual conflict");
    lab.jj_at(&reader, ["new", "-r", "main@origin"]);
    let opened = knives::jj::Repo::open(&reader).expect("open resolved conflict reader");
    let resolved = opened.resolve_commit(ABSENT_RELEASE).expect("resolved C");
    let lines = opened
        .member_lines("feat/d", (&base, &member), &resolved)
        .expect("resolved old-tip lines");
    assert_eq!(lines.lost.len(), 1, "{lines:?}");
    assert!(lines.lost.iter().any(lost_six), "{lines:?}");
    assert!(!lines.lost[0].carried_forward);
    println!(
        "native resolved old-tip lines: {}",
        serde_json::to_string(&lines).expect("encode resolved reading")
    );
    drop(opened);
    lab::historical_capture::record_before_removal(
        lab.work_path(),
        "conflicted supersession producer",
    );
    std::fs::remove_dir_all(lab.work_path()).expect("remove conflicted producer");
    SupersessionLab {
        lab,
        home,
        reader,
        release: ABSENT_RELEASE,
        next: EVIDENCE_NEXT,
        series: false,
        writes: vec![w1, w2, w3],
        held,
        published,
        member,
        replacement,
    }
}

fn supersession_audit(fixture: &SupersessionLab, qualifying: bool) {
    use knives::commands::release::{AuditContext, CutSubject, audit_cut};
    let all = entries(&fixture.home);
    let entry = lab::lab_entry(&fixture.lab);
    let baseline = knives::release_model::CompositionBaseline::read(&all, &entry, None);
    let opened = knives::jj::Repo::open(&fixture.reader).expect("open audit reader");
    let trunk = opened.resolve_commit("main@upstream").expect("audit trunk");
    let pins = knives::release_pins::Pins::default();
    let audit = audit_cut(
        &fixture.reader,
        &[("feat/alpha".to_owned(), fixture.member.clone())],
        CutSubject::Committed(&fixture.published),
        AuditContext {
            previous: None,
            forward_members: Some(&baseline),
            pins: &pins,
            upstream_trunk: &trunk,
            trunk_parents: &[],
            trunk_parent_base: None,
            drift_trunk: &trunk,
            drift_from: None,
            releases: &[],
            concealed: None,
        },
    )
    .expect("native constructor audit");
    let observed = serde_json::to_value(&audit).expect("serialize actual audit");
    println!("constructor audit_cut: {observed}");
    assert!(
        !audit.passed(),
        "real lost content must reach reference read: {observed}"
    );
    assert_eq!(audit.members.len(), 1, "{observed}");
    assert_eq!(audit.members[0].commit, fixture.member, "{observed}");
    assert!(
        audit.members[0]
            .lost
            .iter()
            .any(|line| !line.carried_forward && line.path == "alpha.txt"),
        "{observed}"
    );
    if qualifying {
        assert!(audit.unread.is_empty(), "{observed}");
        assert_eq!(audit.missing, ["feat/alpha"], "{observed}");
        assert_supersession_evidence(&observed.to_string(), fixture);
    } else {
        assert_eq!(
            audit.unread,
            [(
                "feat/alpha".to_owned(),
                fixture.writes.last().expect("absent listing").clone()
            )],
            "{observed}"
        );
        assert!(!observed.to_string().contains("superseded"), "{observed}");
    }
    assert_eq!(
        entries(&fixture.home),
        all,
        "constructor must append nothing"
    );
}

#[allow(
    clippy::too_many_lines,
    reason = "the seven native consumers retain their distinct command and loss assertions"
)]
fn supersession_consumer(consumer: &str, qualifying: bool) {
    let fixture = match consumer {
        "include-inherited" | "drop-inherited" | "adopt-kept-member" => {
            inherited_supersession_lab(qualifying)
        }
        "adopt-superseded-tip" => conflicted_supersession_lab(qualifying),
        _ => supersession_lab(
            false,
            if qualifying {
                SupersessionPublication::Ref
            } else {
                SupersessionPublication::None
            },
            consumer == "advance-old-tip",
        ),
    };
    if consumer == "audit-cut" {
        supersession_audit(&fixture, qualifying);
        return;
    }
    if consumer == "cut" && qualifying {
        supersession_distinct_candidate(&fixture);
    }
    if consumer == "advance-old-tip" {
        // A held, recorded Cut of this exact R is valid in hand even though
        // newer listing writes W2 and W3 are absent. H from a different R
        // would merely match absent W1's parents and leave it unchecked.
        fixture.lab.jj_at(
            &fixture.reader,
            [
                "bookmark",
                "set",
                fixture.release,
                "-r",
                fixture.held.as_str(),
                "--allow-backwards",
            ],
        );
        assert_eq!(
            knives::jj::Repo::open(&fixture.reader)
                .expect("advance reader")
                .parent_commits(fixture.release)
                .expect("in-hand member parents"),
            supersession_event(&fixture.home, &fixture.held)
                .parents
                .iter()
                .map(|parent| CommitId::new(&parent.commit))
                .collect::<Vec<_>>()
        );
        let opened = knives::jj::Repo::open(&fixture.reader).expect("advance in-hand reader");
        let all = entries(&fixture.home);
        let writes = knives::release_model::EarlierWrites::read(
            &opened,
            fixture.release,
            &all,
            Some(&fixture.published),
        )
        .expect("same-name recorded writes");
        assert_eq!(
            knives::commands::release::in_hand_write(&knives::commands::release::InHand {
                repo: &opened,
                ledger: &all,
                name: fixture.release,
                commit: &fixture.held,
                writes: &writes,
                published: qualifying.then_some(&fixture.published),
            })
            .expect("recorded old in-hand write"),
            knives::commands::release::InHandWrite::Recorded
        );
        assert_supersession_alpha_loss(&opened, &fixture.member, &fixture.replacement);
    }
    if consumer == "adopt-kept-member" {
        fixture
            .lab
            .jj_at(&fixture.reader, ["edit", fixture.release]);
        std::fs::write(
            fixture.reader.join("adopt.txt"),
            "adopt the actual rewritten member\n",
        )
        .expect("hand edit");
        fixture
            .lab
            .jj_at(&fixture.reader, ["new", "-r", "main@origin"]);
    }
    let args = match consumer {
        "cut" => vec![
            "cut",
            fixture.next,
            "--allow-loss",
            "reviewed old alpha loss",
        ],
        "advance-old-tip" => vec![
            "advance",
            "feat/alpha",
            "--allow-loss",
            "reviewed old alpha loss",
        ],
        "include-inherited" => vec![
            "include",
            "feat/incoming",
            "--allow-loss",
            "reviewed inherited alpha loss",
        ],
        "drop-inherited" => vec![
            "drop",
            "feat/m2",
            "--why",
            "m1 retains its history",
            "--allow-loss",
            "reviewed inherited alpha loss",
        ],
        "adopt-kept-member" | "adopt-superseded-tip" => vec![
            "adopt",
            fixture.release,
            "--why",
            "reviewed real hand resolution",
            "--allow-loss",
            "reviewed old member loss",
        ],
        _ => panic!("the native consumer inventory is closed"),
    };
    let before = entries(&fixture.home);
    let names = lab::visible_commits_and_bookmarks(&fixture.reader).1;
    let output = supersession_release((&fixture.lab, &fixture.home), &fixture.reader, false, &args);
    let out = both(&output);
    if consumer == "adopt-superseded-tip" {
        // An absent earlier listing at a conflict carries nothing today;
        // it is not an unread refusal. Both labs may record with the stated
        // reason. The distinguishing result is the exact charged line.
        assert!(matches!(output.status.code(), Some(0 | 1)), "{out}");
        let after = entries(&fixture.home);
        assert_eq!(&after[..before.len()], before.as_slice(), "{out}");
        assert_eq!(after.len(), before.len() + 1, "{out}");
        let event = after.last().expect("native old-tip adopt");
        assert_eq!(
            event.loss_references,
            [fixture.member.as_str()],
            "{event:?}"
        );
        assert!(
            !event
                .evidence
                .iter()
                .any(|id| id == fixture.member.as_str()),
            "{event:?}"
        );
        assert!(
            !event
                .parents
                .iter()
                .any(|parent| parent.commit == fixture.member.as_str()),
            "{event:?}"
        );
        let charged: Vec<_> = out
            .lines()
            .filter(|line| line.contains("added line lost"))
            .collect();
        if qualifying {
            assert!(
                charged.is_empty(),
                "H's accepted absence must carry forward: {out}"
            );
            assert!(!event.text.contains("; lost: "), "{event:?}");
            assert_supersession_evidence(&out, &fixture);
        } else {
            assert_eq!(charged.len(), 1, "{out}");
            assert!(
                charged[0].contains("f:6: added line lost ‹let l6 = d809_only ()›"),
                "{out}"
            );
            assert!(
                event.text.contains(&format!(
                    "; lost: f (feat/d@{}: 1 line(s)); why lost: reviewed old member loss",
                    fixture.member.short()
                )),
                "{event:?}"
            );
            assert!(!out.to_ascii_lowercase().contains("supersed"), "{out}");
        }
        return;
    }
    if qualifying {
        assert!(
            matches!(output.status.code(), Some(0 | 1)),
            "{consumer}: qualified native read must record\n{out}"
        );
        assert_supersession_evidence(&out, &fixture);
        let after = entries(&fixture.home);
        assert_eq!(&after[..before.len()], before.as_slice(), "{out}");
        assert_eq!(after.len(), before.len() + 1, "{out}");
        let event = after.last().expect("one native event");
        assert!(
            event
                .loss_references
                .iter()
                .any(|id| id == fixture.member.as_str()),
            "{event:?}"
        );
        assert_eq!(
            event
                .loss_references
                .iter()
                .filter(|id| *id == fixture.member.as_str())
                .count(),
            1,
            "{event:?}"
        );
        assert!(!records_dropped(event, &fixture.member), "{event:?}");
        assert!(
            out.contains("alpha two") || out.contains("d809_only"),
            "must read real lost content: {out}"
        );
    } else {
        assert!(
            !output.status.success(),
            "{consumer}: unqualified W must refuse\n{out}"
        );
        assert!(
            out.contains(fixture.writes.last().expect("absent listing").short()),
            "must reach the actual absent listing: {out}"
        );
        assert!(
            out.contains(fixture.member.short()),
            "must identify the member: {out}"
        );
        assert!(
            out.contains("does not hold") || out.contains("fetch"),
            "{out}"
        );
        assert_eq!(
            entries(&fixture.home),
            before,
            "unqualified read recorded an event: {out}"
        );
        assert_eq!(
            lab::visible_commits_and_bookmarks(&fixture.reader).1,
            names,
            "{out}"
        );
    }
}

#[test]
fn every_reference_resolution_consumer_shares_same_name_supersession_rule() {
    let mut failures = Vec::new();
    for consumer in [
        "cut",
        "advance-old-tip",
        "include-inherited",
        "drop-inherited",
        "adopt-kept-member",
        "adopt-superseded-tip",
        "audit-cut",
    ] {
        for qualifying in [true, false] {
            let id = format!(
                "{consumer}-{}",
                if qualifying {
                    "qualifying"
                } else {
                    "nonqualifying"
                }
            );
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                supersession_consumer(consumer, qualifying);
            }));
            match result {
                Ok(()) => println!("PASS S15 {id}"),
                Err(error) => {
                    let message = error
                        .downcast_ref::<String>()
                        .map(String::as_str)
                        .or_else(|| error.downcast_ref::<&str>().copied())
                        .unwrap_or("native variant panicked without a string");
                    failures.push(format!("{id}: {message}"));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "native consumer failures:\n{}",
        failures.join("\n")
    );
}

// ---- BET-2661 S2 S3 S4 S5 S12 S16 ----

fn s02_variants(scenario: &str, variants: &[&str], run: impl Fn(&str)) {
    let mut failures = Vec::new();
    for &id in variants {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run(id);
        }));
        match result {
            Ok(()) => println!("PASS {scenario} {id}"),
            Err(error) => {
                let message = error
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| error.downcast_ref::<&str>().copied())
                    .unwrap_or("native variant panicked without a string");
                failures.push(format!("{id}: {message}"));
            }
        }
    }
    assert_eq!(
        failures,
        [] as [String; 0],
        "native scenario failures:\n{}",
        failures.join("\n")
    );
}

fn s02_entry(home: &tempfile::TempDir) -> knives::config::RepoEntry {
    let registry: knives::config::Registry = toml::from_str(
        &std::fs::read_to_string(home.path().join("repos.toml")).expect("read native registry"),
    )
    .expect("parse native registry");
    registry.repos["demo"].clone()
}

fn s02_capture(
    lab: &Lab,
    home: &tempfile::TempDir,
    directory: &std::path::Path,
    identities: &[&CommitId],
) {
    for tool in ["git", "jj"] {
        let version = supersession_tool(directory, tool, &["--version"]);
        assert!(version.status.success(), "{}", both(&version));
    }
    for identity in identities {
        let _observation = supersession_tool(
            directory,
            "jj",
            &["--ignore-working-copy", "log", "--no-graph", "-r", identity.as_str(), "-T", "commit_id"],
        );
    }
    let refs = supersession_tool(directory, "git", &["show-ref", "--heads", "--tags"]);
    assert!(refs.status.success(), "{}", both(&refs));
    for (path, event) in knives::ledger::Ledger::at(lab::ledger_path(home.path()))
        .entry_reads().expect("native ledger receipt")
    {
        event.expect("receipt event parses");
        println!("ledger {}:\n{}", path.display(),
            std::fs::read_to_string(&path).expect("ordinary encoded event bytes"));
    }
    assert!(directory.starts_with(lab.temp_path()), "capture only this native lab");
}

fn s02_remove_producer(lab: &Lab, reader: &std::path::Path) {
    assert_ne!(
        std::fs::canonicalize(reader.join(".jj/repo/op_store")).expect("reader operation store"),
        std::fs::canonicalize(lab.work_path().join(".jj/repo/op_store"))
            .expect("producer operation store")
    );
    lab::historical_capture::record_before_removal(lab.work_path(), "S2 dead producer");
    std::fs::remove_dir_all(lab.work_path()).expect("remove only this lab's producer");
    assert!(!lab.work_path().exists());
}

#[allow(
    clippy::too_many_lines,
    reason = "the fixed native writes and independent dead-producer reader form one fixture"
)]
fn s02_fixed_lab() -> SupersessionLab {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let member = commit_at(&lab, "feat/alpha");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture H: {}", both(&first));
    let held = publish(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let included = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(included.status.success(), "fixture W: {}", both(&included));
    let listing = commit_at(&lab, "integration");
    lab::extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha one\nalpha TWO\n");
    let replacement = commit_at(&lab, "feat/alpha");
    let advanced = knives_release(
        &lab,
        &home,
        &["advance", "feat/alpha", "--allow-loss", "the old advance rewrote alpha two"],
    );
    assert!(advanced.status.success(), "fixture P: {}", both(&advanced));
    let published = commit_at(&lab, "integration");
    legacy_advance_event(&home, &published);
    assert_eq!(publish(&lab), published);
    for branch in ["feat/alpha", "feat/beta", "feat/gamma"] {
        lab.push_branch(branch);
    }
    lab::unpublish(&lab, &listing);
    let reader = fresh_clone(&lab, "s02-fixed-reader");
    let sync = lab::knives_sync(&lab, &home, &reader);
    assert!(matches!(sync.status.code(), Some(0 | 1)), "{}", both(&sync));
    let opened = knives::jj::Repo::open(&reader).expect("open fixed reader");
    assert_eq!(opened.held_commit(listing.as_str()).expect("W presence"), None);
    for commit in [&held, &published, &member, &replacement] {
        assert_eq!(
            opened.held_commit(commit.as_str()).expect("held fixture object"),
            Some(commit.clone())
        );
    }
    assert_eq!(opened.resolve_commit("integration@origin").expect("published R"), published);
    assert_supersession_alpha_loss(&opened, &member, &published);
    let mut all = entries(&home);
    let entry = s02_entry(&home);
    knives::release_model::order_writes_by_history(&opened, &entry.release_scheme(), &mut all)
        .expect("native fixed write order");
    let baseline = knives::release_model::CompositionBaseline::read(&all, &entry, None);
    let write = baseline.listing_write(&member).expect("M's listing");
    assert_eq!(write.commit, listing);
    assert_eq!(write.kind, knives::release_model::RecordedWriteKind::Edit);
    assert_eq!(baseline.previous_cut.as_ref().expect("H cut").commit, held);
    assert_eq!(baseline.newest_write.as_ref().expect("P newest").commit, published);
    assert!(baseline.stand_in(&opened, write).expect("fixed stand-in").is_none());
    assert!(
        !knives::commands::release::PublishedNotes::read(&all, "integration")
            .note_publishes(&listing)
    );
    drop(opened);
    s02_remove_producer(&lab, &reader);
    SupersessionLab {
        lab,
        home,
        reader,
        release: "integration",
        next: "integration",
        series: false,
        writes: vec![listing],
        held,
        published,
        member,
        replacement,
    }
}

fn s02_fixed_cut() {
    let fixture = s02_fixed_lab();
    let before = entries(&fixture.home);
    let names = lab::visible_commits_and_bookmarks(&fixture.reader).1;
    s02_capture(&fixture.lab, &fixture.home, &fixture.reader,
        &[&fixture.writes[0], &fixture.held, &fixture.published, &fixture.member]);
    let refused = supersession_release(
        (&fixture.lab, &fixture.home), &fixture.reader, false, &["cut"],
    );
    let refusal = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{refusal}");
    assert_eq!(entries(&fixture.home), before);
    assert_eq!(lab::visible_commits_and_bookmarks(&fixture.reader).1, names);
    let cut = supersession_release(
        (&fixture.lab, &fixture.home),
        &fixture.reader,
        false,
        &["cut", "--allow-loss", "reviewed alpha two on the published fixed branch"],
    );
    let out = both(&cut);
    if cut.status.code() == Some(3) {
        assert!(
            out.contains("this repository does not hold that commit")
                && out.contains("fetch ")
                && out.contains(fixture.writes[0].short()),
            "S2 must reach the absent Edit, not a setup refusal: {out}"
        );
    }
    assert_eq!(cut.status.code(), Some(0), "{out}");
    assert_supersession_evidence(&out, &fixture);
    assert_supersession_evidence(&refusal, &fixture);
    assert!(refusal.contains("--allow-loss"), "{refusal}");
    for text in [&out, &refusal] {
        let lost: Vec<_> = text.lines().filter(|line| line.contains("added line lost")).collect();
        assert_eq!(lost.len(), 1, "{text}");
        assert!(lost[0].contains("alpha.txt:2: added line lost ‹alpha two›"), "{text}");
        assert!(!text.contains("fetch "), "{text}");
    }
    s02_assert_fixed_event(&fixture, &before, &names, &out);
}

fn s02_assert_fixed_event(
    fixture: &SupersessionLab,
    before: &[knives::ledger::Entry],
    names: &str,
    out: &str,
) {
    let after = entries(&fixture.home);
    s02_capture(&fixture.lab, &fixture.home, &fixture.reader,
        &[&fixture.published]);
    assert_eq!(&after[..before.len()], before);
    assert_eq!(after.len(), before.len() + 1, "{out}");
    let event = after.last().expect("fixed cut event");
    assert_eq!(event.kind, knives::ledger::Kind::Event);
    assert_eq!(event.subject.as_deref(), Some("integration"));
    assert_eq!(event.evidence.first().map(String::as_str), Some(fixture.published.as_str()));
    assert_eq!(event.loss_references, [fixture.member.as_str()]);
    assert!(records_member(event, &fixture.member), "{event:?}");
    assert!(event.parents.iter().any(|parent| parent.commit == fixture.replacement.as_str()));
    assert!(
        after.iter().skip(before.len()).all(|event|
            knives::release_model::withdrawn_write(event, "integration").is_none())
    );
    assert_eq!(lab::visible_commits_and_bookmarks(&fixture.reader).1, names);
}

struct S02Correction {
    lab: Lab,
    home: tempfile::TempDir,
    reader: std::path::PathBuf,
    cut: CommitId,
    listing: CommitId,
    bridge: CommitId,
    published: CommitId,
    newest: CommitId,
}

#[allow(
    clippy::too_many_lines,
    reason = "the native adopt must skip P by naming E before E's compose-afresh step reaches absent W"
)]
fn s02_correction_lab() -> S02Correction {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture H: {}", both(&first));
    let cut = publish(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let include = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(include.status.success(), "fixture W: {}", both(&include));
    let listing = commit_at(&lab, "integration");
    lab.branch("feat/delta", "delta.txt", "delta\n");
    let include = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(include.status.success(), "fixture E: {}", both(&include));
    let bridge = commit_at(&lab, "integration");
    lab.branch("feat/epsilon", "epsilon.txt", "epsilon\n");
    let include = knives_release(&lab, &home, &["include", "feat/epsilon"]);
    assert!(include.status.success(), "fixture P: {}", both(&include));
    let published = publish(&lab);
    for branch in ["feat/alpha", "feat/beta", "feat/gamma", "feat/delta", "feat/epsilon"] {
        lab.push_branch(branch);
    }
    lab::unpublish(&lab, &listing);
    let reader = fresh_clone(&lab, "s02-correction-reader");
    let sync = lab::knives_sync(&lab, &home, &reader);
    assert!(matches!(sync.status.code(), Some(0 | 1)), "{}", both(&sync));
    let opened = knives::jj::Repo::open(&reader).expect("open chain reader");
    assert_eq!(opened.held_commit(listing.as_str()).expect("absent W"), None);
    assert_eq!(opened.held_commit(bridge.as_str()).expect("held E"), Some(bridge.clone()));
    assert_eq!(opened.held_commit(published.as_str()).expect("held P"), Some(published.clone()));
    drop(opened);
    s02_remove_producer(&lab, &reader);
    // E is made visible in this reader, then metadata-rewritten and adopted.
    // Native adopt names E, skipping P; E's next older write is absent W.
    lab.jj_at(&reader, ["bookmark", "set", "integration", "-r", bridge.as_str(), "--allow-backwards"]);
    lab.jj_at(&reader, ["describe", "-r", "integration", "-m", "an older composition reviewed again"]);
    let adopted = supersession_release((&lab, &home), &reader, false, &["adopt", "integration"]);
    assert!(adopted.status.success(), "fixture newest adopt: {}", both(&adopted));
    let opened = knives::jj::Repo::open(&reader).expect("adopted reader");
    let newest = opened.resolve_commit("integration").expect("N adopted here");
    assert_ne!(newest, bridge);
    let event = supersession_event(&home, &newest);
    assert_eq!(knives::release_model::adopt_replaces(&event, "integration"), Some(bridge.short()));
    drop(opened);
    lab.jj_at(&reader, ["bookmark", "set", "integration", "-r", published.as_str(), "--allow-backwards"]);
    lab.jj_at(&reader, ["abandon", newest.as_str()]);
    let opened = knives::jj::Repo::open(&reader).expect("abandoned newest reader");
    assert_eq!(opened.local_abandonment(&newest).expect("N history"), knives::jj::LocalAbandonment::Abandoned);
    assert_eq!(opened.local_abandonment(&bridge).expect("E history"), knives::jj::LocalAbandonment::Abandoned);
    assert_eq!(opened.held_commit(listing.as_str()).expect("W stays absent"), None);
    assert_eq!(opened.resolve_commit("integration@origin").expect("P on exact R"), published);
    let mut all = entries(&home);
    let entry = s02_entry(&home);
    knives::release_model::order_writes_by_history(&opened, &entry.release_scheme(), &mut all)
        .expect("chain native order");
    let ordered: Vec<_> = knives::release_model::recorded_writes(&all, "integration")
        .map(|write| write.commit).collect();
    assert_eq!(ordered, [newest.clone(), published.clone(), bridge.clone(), listing.clone(), cut.clone()]);
    assert!(knives::release_model::composes_afresh(&supersession_event(&home, &bridge)));
    assert!(knives::release_model::composes_afresh(&supersession_event(&home, &listing)));
    let notes = knives::commands::release::PublishedNotes::read(&all, "integration");
    assert!(!notes.note_publishes(&listing));
    assert!(!notes.note_publishes(&bridge));
    assert_eq!(opened.tags_on(&bridge).expect("E tags"), [] as [String; 0]);
    S02Correction { lab, home, reader, cut, listing, bridge, published, newest }
}

fn s02_correction_chain() {
    let fixture = s02_correction_lab();
    let before = entries(&fixture.home);
    let names = lab::visible_commits_and_bookmarks(&fixture.reader).1;
    s02_capture(&fixture.lab, &fixture.home, &fixture.reader,
        &[&fixture.listing, &fixture.bridge, &fixture.newest, &fixture.published]);
    let corrected = supersession_release(
        (&fixture.lab, &fixture.home), &fixture.reader, false,
        &["cut", "--corrects", fixture.newest.as_str()],
    );
    let out = both(&corrected);
    assert_eq!(corrected.status.code(), Some(0), "{out}");
    s02_assert_correction(&fixture, &before, &names, &out);
}

fn s02_assert_correction(
    fixture: &S02Correction,
    before: &[knives::ledger::Entry],
    names: &str,
    out: &str,
) {
    assert!(
        out.lines().any(|line| {
            line.to_ascii_lowercase().contains("supersed")
                && line.contains("integration")
                && line.contains(fixture.listing.short())
                && line.contains(fixture.published.short())
        }),
        "missing the qualified absent W/R/P supersession fact: {out}"
    );
    let after = entries(&fixture.home);
    s02_capture(&fixture.lab, &fixture.home, &fixture.reader,
        &[&fixture.published]);
    assert_eq!(&after[..before.len()], before);
    let appended = &after[before.len()..];
    let withdrawn: Vec<_> = appended.iter()
        .filter_map(|event| knives::release_model::withdrawn_write(event, "integration"))
        .collect();
    assert_eq!(
        withdrawn,
        [fixture.newest.clone(), fixture.bridge.clone(), fixture.listing.clone()],
        "the compose-afresh step must cross W without its object or op log: {out}"
    );
    assert_eq!(appended.len(), 4, "{out}");
    for (event, write) in appended.iter().take(3).zip(&withdrawn) {
        assert_eq!(event.kind, knives::ledger::Kind::Event);
        assert_eq!(event.subject.as_deref(), Some("integration"));
        assert!(
            out.lines().any(|line| line.contains(write.short())
                && line.contains("integration")
                && line.contains(fixture.published.short())),
            "the ordinary withdrawal reports W/R/P: {out}"
        );
        assert_eq!(event.evidence, [write.as_str(), fixture.published.as_str()]);
        assert_eq!(event.parents, [] as [knives::ledger::RecordedParent; 0]);
        assert_eq!(event.loss_references, [] as [String; 0]);
    }
    let recorded = appended.last().expect("cut after the three withdrawals");
    assert!(recorded.text.starts_with("cut integration as "), "{recorded:?}");
    assert_eq!(recorded.evidence.first().map(String::as_str), Some(fixture.published.as_str()));
    assert_eq!(recorded.loss_references, [] as [String; 0]);
    let active: Vec<_> = knives::release_model::recorded_writes(&after, "integration")
        .map(|write| write.commit).collect();
    assert!(active.contains(&fixture.published));
    assert!(active.contains(&fixture.cut));
    assert!(!active.contains(&fixture.listing));
    assert!(!active.contains(&fixture.bridge));
    assert!(!active.contains(&fixture.newest));
    assert_eq!(lab::visible_commits_and_bookmarks(&fixture.reader).1, names);
}

#[test]
fn same_name_supersession_s02_fixed_and_correction() {
    s02_variants("S2", &["fixed-cut", "correction-chain"], |id| match id {
        "fixed-cut" => s02_fixed_cut(),
        "correction-chain" => s02_correction_chain(),
        _ => panic!("unknown S2 variant"),
    });
}

fn s03_traced(
    lab: &Lab,
    home: &tempfile::TempDir,
    binary: &std::path::Path,
    directory: &std::path::Path,
) -> (std::process::Output, Vec<Vec<String>>) {
    use std::os::unix::fs::PermissionsExt as _;
    let trace = tempfile::Builder::new().prefix("s03-argv-").tempdir_in(lab.temp_path())
        .expect("private argv capture");
    let log = trace.path().join("argv");
    std::fs::write(&log, []).expect("empty measured argv log");
    for tool in ["git", "jj"] {
        let real = lab::on_path(tool);
        let script = trace.path().join(tool);
        std::fs::write(&script, format!(
            "#!/bin/sh\nprintf '%s\\000' '{tool}' \"$@\" '' >> \"$S03_ARGV_LOG\"\nexec '{}' \"$@\"\n",
            real.display(),
        )).expect("write forwarding argv logger");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("executable argv logger");
    }
    let path = std::env::join_paths(std::iter::once(trace.path().to_path_buf())
        .chain(std::env::split_paths(&std::env::var_os("PATH").expect("native PATH"))))
        .expect("prepend measured wrappers");
    let mut command = lab::release_command_with_binary(
        (lab, home), lab::ReleaseOutput::Text, &["cut", EVIDENCE_NEXT], binary,
    );
    command.current_dir(directory).env("PATH", path).env("S03_ARGV_LOG", &log);
    let output = command.output().expect("measure only the knives invocation");
    supersession_output(&["cut", EVIDENCE_NEXT], &output);
    let bytes = std::fs::read(log).expect("captured argv bytes");
    let mut calls = Vec::new();
    let mut call = Vec::new();
    for argument in bytes.split(|byte| *byte == 0) {
        if argument.is_empty() {
            if !call.is_empty() {
                calls.push(std::mem::take(&mut call));
            }
        } else {
            call.push(String::from_utf8(argument.to_vec()).expect("fixture argv is UTF-8"));
        }
    }
    assert_eq!(call, [] as [String; 0], "complete NUL-delimited argv receipt");
    (output, calls)
}

fn s03_normalized(
    calls: &[Vec<String>],
    lab: &Lab,
    identities: &[(String, CommitId)],
) -> Vec<Vec<String>> {
    calls.iter().map(|call| call.iter().map(|argument| {
        let mut normalized = argument.replace(&lab.temp_path().display().to_string(), "$LAB");
        for (name, commit) in identities {
            normalized = normalized.replace(commit.as_str(), name);
            normalized = normalized.replace(commit.short(), name);
        }
        normalized
    }).collect()).collect()
}

fn s03_held_reference(fixture: &AbsentCutLab) -> CommitId {
    let directory = fixture.lab.work_path();
    let before = entries(&fixture.home);
    let entry = s02_entry(&fixture.home);
    let baseline = knives::release_model::CompositionBaseline::read(&before, &entry, None);
    let opened = knives::jj::Repo::open(directory).expect("held-listing control");
    for write in &baseline.writes {
        assert_eq!(opened.held_commit(write.commit.as_str()).expect("every listing held"), Some(write.commit.clone()));
    }
    let listing = baseline.listing_write(&fixture.old).expect("old alpha listing");
    assert_eq!(listing.commit, fixture.listing);
    let subject = opened.resolve_commit(ABSENT_RELEASE).expect("held subject");
    let trunk = opened.resolve_commit("main@upstream").expect("held trunk");
    let base = opened.fork_point_of(std::slice::from_ref(&fixture.old), &trunk).expect("member base");
    let mut lines = opened.member_lines("feat/alpha", (&base, &fixture.old), &subject)
        .expect("ordinary held member reading");
    let reference = knives::commands::release::read_against_reference(
        &opened, &baseline, (&fixture.old, &base), &mut lines,
    ).expect("ordinary held reference");
    assert!(matches!(reference, knives::commands::release::MemberReference::Held(write)
        if write.commit == fixture.listing));
    assert_eq!(lines.reading, knives::own_lines::Reading::Missing);
    assert_eq!(lines.lost.len(), 1, "{lines:?}");
    assert_eq!(lines.lost[0].path, "alpha.txt");
    assert_eq!(lines.lost[0].line, Some(2));
    assert_eq!(lines.lost[0].text.as_deref(), Some("alpha two"));
    assert!(!lines.lost[0].carried_forward);
    println!("S3_HELD_READING {}", serde_json::to_string(&lines).expect("reading receipt"));
    subject
}

fn s03_held_listing() {
    let fixture = absent_cut_lab(false);
    let subject = s03_held_reference(&fixture);
    let directory = fixture.lab.work_path();
    let before = entries(&fixture.home);
    let names = lab::visible_commits_and_bookmarks(directory).1;
    let identities = s03_identities(&fixture, &subject);
    s02_capture(&fixture.lab, &fixture.home, directory,
        &[&fixture.listing, &fixture.held, &fixture.old, &subject]);
    let control = std::env::var_os("KNIVES_BASE_BIN").map(|binary| {
        let (output, calls) = s03_traced(&fixture.lab, &fixture.home, std::path::Path::new(&binary), directory);
        assert_eq!(output.status.code(), Some(3), "{}", both(&output));
        assert_eq!(entries(&fixture.home), before);
        (output, s03_normalized(&calls, &fixture.lab, &identities))
    });
    let (output, calls) = s03_traced(&fixture.lab, &fixture.home, &lab::knives_binary(), directory);
    let out = both(&output);
    let normalized = s03_normalized(&calls, &fixture.lab, &identities);
    println!("S3_ARGV_RECEIPT_BEGIN\n{}\nS3_ARGV_RECEIPT_END",
        serde_json::to_string(&normalized).expect("stable measured argv receipt"));
    s03_assert_no_publication(&calls);
    if let Some((base_output, base_calls)) = control {
        assert_eq!(normalized, base_calls, "candidate adds no git/jj subprocess or argv");
        assert_eq!(output.status.code(), base_output.status.code());
        assert_eq!(output.stdout, base_output.stdout);
        assert_eq!(output.stderr, base_output.stderr);
    }
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains("alpha.txt:2: added line lost ‹alpha two›") && out.contains("--allow-loss"), "{out}");
    assert!(!out.contains("fetch ") && !out.to_ascii_lowercase().contains("supersed"), "{out}");
    assert_eq!(entries(&fixture.home), before);
    assert_eq!(lab::visible_commits_and_bookmarks(directory).1, names);
}

#[test]
fn same_name_supersession_s03_held_listing_unchanged() {
    s02_variants("S3", &["held-no-extra-process"], |_| s03_held_listing());
}

#[allow(
    clippy::too_many_lines,
    reason = "a native stand-in needs its exact adopt, duplicate cut and unpublished descendant"
)]
fn s04_unpublished_stand_in() -> AbsentCutLab {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", EVIDENCE_RELEASE]);
    assert!(first.status.success(), "fixture first cut: {}", both(&first));
    let old = commit_at(&lab, "feat/alpha");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let include = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(include.status.success(), "fixture include: {}", both(&include));
    lab::edit_by_hand(&lab, EVIDENCE_RELEASE, &[("fix.txt", "fixed by hand\n")]);
    let adopt = knives_release(&lab, &home, &["adopt", EVIDENCE_RELEASE, "--why", "preserve the hand fix"]);
    assert!(adopt.status.success(), "fixture H: {}", both(&adopt));
    let held = publish_dated(&lab, &home, EVIDENCE_RELEASE);
    lab::extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha one\nalpha TWO\n");
    let cut = knives_release(&lab, &home, &["cut", ABSENT_RELEASE]);
    assert!(matches!(cut.status.code(), Some(0 | 1)), "fixture W: {}", both(&cut));
    let listing = commit_at(&lab, ABSENT_RELEASE);
    let advance = knives_release(&lab, &home, &["advance", "feat/alpha", "--allow-loss", "alpha two rewritten"]);
    assert!(advance.status.success(), "fixture unpublished P: {}", both(&advance));
    let newest = commit_at(&lab, ABSENT_RELEASE);
    legacy_advance_event(&home, &newest);
    for branch in ["feat/alpha", "feat/beta", "feat/gamma"] {
        lab.push_branch(branch);
    }
    lab::unpublish(&lab, &listing);
    let clone = fresh_clone(&lab, "s04-unpublished-reader");
    let sync = lab::knives_sync(&lab, &home, &clone);
    assert!(matches!(sync.status.code(), Some(0 | 1)), "{}", both(&sync));
    lab.jj_at(&clone, ["bookmark", "set", ABSENT_RELEASE, "-r", newest.as_str()]);
    AbsentCutLab { lab, home, clone, listing, held, old }
}

fn s04_lab(published: bool) -> AbsentCutLab {
    let fixture = if published { absent_cut_lab(false) } else { s04_unpublished_stand_in() };
    let before = entries(&fixture.home);
    let opened = knives::jj::Repo::open(&fixture.clone).expect("stand-in reader");
    let entry = s02_entry(&fixture.home);
    let baseline = knives::release_model::CompositionBaseline::read(&before, &entry, None);
    let listing = baseline.listing_write(&fixture.old).expect("M's absent W");
    assert_eq!(listing.commit, fixture.listing);
    assert_eq!(opened.held_commit(fixture.listing.as_str()).expect("W absent"), None);
    let stand_in = baseline.stand_in(&opened, listing).expect("seven-condition stand-in").expect("valid H");
    assert_eq!(stand_in.held.commit, fixture.held);
    assert!(stand_in.fix_checked);
    let newest = &baseline.newest_write.as_ref().expect("later P").commit;
    assert_eq!(opened.held_commit(newest.as_str()).expect("held P"), Some(newest.clone()));
    let notes = knives::commands::release::PublishedNotes::read(&before, ABSENT_RELEASE);
    assert_eq!(notes.note_publishes(newest), published);
    assert_eq!(
        opened.resolve_commit(&format!("{ABSENT_RELEASE}@origin")).ok(),
        published.then(|| newest.clone())
    );
    assert_eq!(opened.tags_on(newest).expect("P tags"), [] as [String; 0]);
    s02_capture(&fixture.lab, &fixture.home, &fixture.clone,
        &[&fixture.listing, &fixture.held, &fixture.old, newest]);
    fixture
}

fn s04_stand_in(published: bool) {
    let fixture = s04_lab(published);
    let before = entries(&fixture.home);
    let names = lab::visible_commits_and_bookmarks(&fixture.clone).1;
    let cut = supersession_release(
        (&fixture.lab, &fixture.home), &fixture.clone, false, &["cut", EVIDENCE_NEXT],
    );
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    asserts_stand_in(&out, &fixture);
    assert!(!out.to_ascii_lowercase().contains("supersed"), "{out}");
    assert!(!out.contains("fetch ") && !out.contains("unread"), "{out}");
    assert!(out.contains("--allow-loss"), "{out}");
    let lost: Vec<_> = out.lines().filter(|line| line.contains("added line lost")).collect();
    assert_eq!(lost.len(), 1, "{out}");
    assert!(lost[0].contains("alpha.txt:2: added line lost ‹alpha two›"), "{out}");
    assert_eq!(entries(&fixture.home), before);
    assert_eq!(lab::visible_commits_and_bookmarks(&fixture.clone).1, names);
}

#[test]
fn same_name_supersession_s04_stand_in_first() {
    s02_variants("S4", &["stand-in-unpublished", "stand-in-published-overlap"], |id| {
        s04_stand_in(id == "stand-in-published-overlap");
    });
}

struct S05Live {
    lab: Lab,
    home: tempfile::TempDir,
    published: CommitId,
    newest: CommitId,
}

fn s05_live_lab() -> S05Live {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let cut = knives_release(&lab, &home, &["cut"]);
    assert!(cut.status.success(), "fixture cut: {}", both(&cut));
    let published = publish(&lab);
    record_publication(&lab, &home, ("integration", &published));
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let included = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(included.status.success(), "fixture live W: {}", both(&included));
    let newest = commit_at(&lab, "integration");
    lab.jj_work(["bookmark", "set", "integration", "-r", published.as_str(), "--allow-backwards"]);
    assert!(lab::is_visible(&lab, &newest), "the producer still owns a live newest W");
    S05Live { lab, home, published, newest }
}

fn s05_refuses(fixture: &S05Live, directory: &std::path::Path, cause: &str) {
    let before = entries(&fixture.home);
    let names = lab::visible_commits_and_bookmarks(directory).1;
    s02_capture(&fixture.lab, &fixture.home, directory,
        &[&fixture.newest, &fixture.published]);
    let opened = knives::jj::Repo::open(directory).expect("live-write reader");
    let entry = s02_entry(&fixture.home);
    let baseline = knives::release_model::CompositionBaseline::read(&before, &entry, None);
    assert_eq!(baseline.newest_write.as_ref().expect("newest W").commit, fixture.newest);
    assert_eq!(opened.resolve_commit("integration@origin").expect("older publication"), fixture.published);
    assert!(
        !knives::commands::release::PublishedNotes::read(&before, "integration")
            .note_publishes(&fixture.newest)
    );
    match cause {
        "absent" => assert_eq!(opened.held_commit(fixture.newest.as_str()).expect("absent W"), None),
        "visible" => assert_eq!(opened.local_abandonment(&fixture.newest).expect("live W"), knives::jj::LocalAbandonment::Visible),
        "import" => assert_eq!(opened.local_abandonment(&fixture.newest).expect("hidden import"), knives::jj::LocalAbandonment::NeverVisible),
        _ => panic!("unknown live-write cause"),
    }
    for allowances in [false, true] {
        let mut args = vec!["cut", "--corrects", fixture.newest.as_str()];
        if allowances {
            args.extend(["--allow-loss", "a reason cannot withdraw live work", "--allow-drop", fixture.newest.as_str()]);
        }
        let output = supersession_release((&fixture.lab, &fixture.home), directory, false, &args);
        let out = both(&output);
        assert_eq!(output.status.code(), Some(3), "{out}");
        assert!(out.contains(fixture.newest.short()) && out.contains("nothing was written"), "{out}");
        s05_assert_cause(&out, cause);
        assert!(!out.to_ascii_lowercase().contains("supersed"), "{out}");
        assert_eq!(entries(&fixture.home), before);
        assert_eq!(lab::visible_commits_and_bookmarks(directory).1, names);
    }
}

#[test]
fn same_name_supersession_s05_live_newest_refuses() {
    s02_variants("S5", &["absent-live-newest", "held-live-newest"], |id| {
        let fixture = s05_live_lab();
        if id == "held-live-newest" {
            s05_refuses(&fixture, fixture.lab.work_path(), "visible");
        } else {
            let reader = fresh_clone(&fixture.lab, "s05-absent-live-reader");
            s05_refuses(&fixture, &reader, "absent");
            let sync = lab::knives_sync(&fixture.lab, &fixture.home, &reader);
            assert!(matches!(sync.status.code(), Some(0 | 1)), "{}", both(&sync));
            assert!(lab::is_visible(&fixture.lab, &fixture.newest));
            s05_refuses(&fixture, &reader, "import");
        }
    });
}

fn s12_absent_newest() {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", EVIDENCE_RELEASE]);
    assert!(cut.status.success(), "fixture older cut: {}", both(&cut));
    let published = publish_dated(&lab, &home, EVIDENCE_RELEASE);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    // A dated publication cannot be edited. Its next dated name supplies
    // an unpublished cut followed by the newest unpublished include.
    let next = knives_release(&lab, &home, &["cut", ABSENT_RELEASE]);
    assert!(next.status.success(), "fixture next cut: {}", both(&next));
    let older = commit_at(&lab, ABSENT_RELEASE);
    lab.push_branch(ABSENT_RELEASE);
    let include = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(include.status.success(), "fixture absent newest: {}", both(&include));
    let newest = commit_at(&lab, ABSENT_RELEASE);
    record_publication(&lab, &home, (ABSENT_RELEASE, &older));
    lab::unpublish(&lab, &newest);
    let reader = fresh_clone(&lab, "s12-absent-newest-reader");
    let opened = knives::jj::Repo::open(&reader).expect("absent-newest reader");
    assert_eq!(opened.held_commit(newest.as_str()).expect("newest absent"), None);
    assert_eq!(opened.held_commit(older.as_str()).expect("older same-name held"), Some(older.clone()));
    assert_eq!(opened.held_commit(published.as_str()).expect("older series held"), Some(published));
    let before = entries(&home);
    let entry = s02_entry(&home);
    let baseline = knives::release_model::CompositionBaseline::read(&before, &entry, None);
    assert_eq!(baseline.newest_write.as_ref().expect("absent newest").commit, newest);
    let notes = knives::commands::release::PublishedNotes::read(&before, ABSENT_RELEASE);
    assert!(notes.note_publishes(&older));
    assert!(!notes.note_publishes(&newest));
    let names = lab::visible_commits_and_bookmarks(&reader).1;
    s02_capture(&lab, &home, &reader, &[&newest, &older]);
    let output = supersession_release((&lab, &home), &reader, false, &["cut", EVIDENCE_NEXT]);
    s12_assert_refusal(&output, &newest, (&home, &before), (&reader, &names));
}

fn s12_assert_refusal(
    output: &std::process::Output,
    newest: &CommitId,
    (home, before): (&tempfile::TempDir, &[knives::ledger::Entry]),
    snapshot: (&std::path::Path, &str),
) {
    let out = both(output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains(newest.short()) && out.contains("cannot be held against"), "{out}");
    assert!(out.contains("this repository does not hold that commit") && out.contains("knives sync"), "{out}");
    assert!(!out.to_ascii_lowercase().contains("supersed"), "{out}");
    assert_eq!(entries(home).as_slice(), before);
    assert_eq!(lab::visible_commits_and_bookmarks(snapshot.0).1, snapshot.1);
}

#[test]
fn same_name_supersession_s12_absent_newest_refuses() {
    s02_variants("S12", &["absent-newest"], |_| s12_absent_newest());
}

#[allow(
    clippy::too_many_lines,
    reason = "native dated writes separate a missing exact listing from held descendant-only releases"
)]
fn s16_descendant_only() {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let member = commit_at(&lab, "feat/alpha");
    let (home, _) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", EVIDENCE_RELEASE]);
    assert!(first.status.success(), "fixture H: {}", both(&first));
    let held = commit_at(&lab, EVIDENCE_RELEASE);
    lab.push_branch(EVIDENCE_RELEASE);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let include = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(include.status.success(), "fixture W: {}", both(&include));
    let listing = commit_at(&lab, EVIDENCE_RELEASE);
    lab::extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha one\nalpha two\nalpha three\n");
    let descendant = commit_at(&lab, "feat/alpha");
    let advance = knives_release(&lab, &home, &["advance", "feat/alpha"]);
    assert!(advance.status.success(), "fixture unpublished descendant: {}", both(&advance));
    let unpublished = commit_at(&lab, EVIDENCE_RELEASE);
    legacy_advance_event(&home, &unpublished);
    let next = knives_release(&lab, &home, &["cut", ABSENT_RELEASE]);
    assert!(matches!(next.status.code(), Some(0 | 1)), "fixture other release: {}", both(&next));
    let other = commit_at(&lab, ABSENT_RELEASE);
    publish_dated(&lab, &home, ABSENT_RELEASE);
    lab::extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha one\nalpha TWO\nalpha three\n");
    let replacement = commit_at(&lab, "feat/alpha");
    for branch in ["feat/alpha", "feat/beta", "feat/gamma"] {
        lab.push_branch(branch);
    }
    lab::unpublish(&lab, &listing);
    let reader = fresh_clone(&lab, "s16-descendant-only-reader");
    let sync = lab::knives_sync(&lab, &home, &reader);
    assert!(matches!(sync.status.code(), Some(0 | 1)), "{}", both(&sync));
    // Read an old member through the ordinary advance consumer, while the
    // ledger still knows the newer release's descendant-only composition.
    lab.jj_at(&reader, ["bookmark", "forget", "--include-remotes", ABSENT_RELEASE]);
    lab.jj_at(&reader, ["bookmark", "set", EVIDENCE_RELEASE, "-r", held.as_str(), "--allow-backwards"]);
    lab.jj_at(&reader, ["bookmark", "track", "feat/alpha@origin"]);
    let opened = knives::jj::Repo::open(&reader).expect("descendant-only reader");
    assert_eq!(opened.held_commit(listing.as_str()).expect("W absent"), None);
    for commit in [&held, &other, &member, &descendant, &replacement, &unpublished] {
        assert_eq!(opened.held_commit(commit.as_str()).expect("native held object"), Some(commit.clone()));
    }
    assert!(opened.is_ancestor(&member, &descendant).expect("descendant history"));
    assert_eq!(opened.resolve_commit(&format!("{EVIDENCE_RELEASE}@origin")).expect("R publication"), held);
    let before = entries(&home);
    let entry = s02_entry(&home);
    let baseline = knives::release_model::CompositionBaseline::read(&before, &entry, None);
    let write = baseline.listing_write(&member).expect("exact M listing");
    assert_eq!(write.commit, listing);
    assert_eq!(write.name, EVIDENCE_RELEASE);
    assert!(baseline.stand_in(&opened, write).expect("no stand-in").is_none());
    assert_eq!(baseline.listing_write(&descendant).expect("descendant listing").name, ABSENT_RELEASE);
    let notes = knives::commands::release::PublishedNotes::read(&before, EVIDENCE_RELEASE);
    assert!(!notes.note_publishes(&unpublished));
    assert_eq!(opened.tags_on(&unpublished).expect("unpublished tags"), [] as [String; 0]);
    assert_supersession_alpha_loss(&opened, &member, &replacement);
    let names = lab::visible_commits_and_bookmarks(&reader).1;
    s02_capture(&lab, &home, &reader,
        &[&listing, &held, &other, &member, &descendant, &replacement]);
    let output = supersession_release(
        (&lab, &home), &reader, false,
        &["advance", "feat/alpha", "--allow-loss", "a descendant is not an exact listing reference"],
    );
    let out = both(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains(listing.short()) && out.contains(member.short()), "{out}");
    assert!(out.contains("this repository does not hold that commit") && out.contains("fetch "), "{out}");
    assert!(!out.to_ascii_lowercase().contains("supersed"), "{out}");
    assert!(!out.contains("parents in order"), "{out}");
    assert!(out.contains("alpha.txt:2: added line lost ‹alpha two›"), "{out}");
    assert_eq!(entries(&home), before);
    assert_eq!(lab::visible_commits_and_bookmarks(&reader).1, names);
}

#[test]
fn same_name_supersession_s16_descendant_only_stays_unread() {
    s02_variants("S16", &["descendant-only"], |_| s16_descendant_only());
}

fn s03_assert_no_publication(calls: &[Vec<String>]) {
    for call in calls {
        assert!(
            !call.iter().any(|arg| matches!(arg.as_str(), "ls-remote" | "for-each-ref" | "tag" | "notes")),
            "held reads must add no publication subprocess: {call:?}"
        );
        assert!(
            call.first().is_some_and(|tool| tool == "git" || tool == "jj"),
            "the measured wrappers forward only their own native binary: {call:?}"
        );
    }
}

fn s05_assert_cause(out: &str, cause: &str) {
    match cause {
        "absent" => assert!(out.contains("this repository does not hold") && out.contains("knives sync"), "{out}"),
        "visible" => assert!(out.contains("visible") && out.contains("not abandoned"), "{out}"),
        "import" => assert!(out.contains("another clone's write") && out.contains("never kept visible"), "{out}"),
        _ => panic!("unknown live-write cause"),
    }
}

fn s03_identities(fixture: &AbsentCutLab, subject: &CommitId) -> Vec<(String, CommitId)> {
    let opened = knives::jj::Repo::open(fixture.lab.work_path()).expect("receipt identities");
    let mut identities = vec![
        ("$W".to_owned(), fixture.listing.clone()),
        ("$H".to_owned(), fixture.held.clone()),
        ("$M".to_owned(), fixture.old.clone()),
        ("$P".to_owned(), subject.clone()),
        ("$TRUNK".to_owned(), opened.resolve_commit("main@upstream").expect("receipt trunk")),
    ];
    for (event_index, event) in entries(&fixture.home).iter().enumerate() {
        for (identity_index, identity) in event.evidence.iter()
            .chain(event.parents.iter().map(|parent| &parent.commit))
            .chain(&event.loss_references)
            .enumerate()
        {
            if identity.len() == 40 && identity.bytes().all(|byte| byte.is_ascii_hexdigit())
                && !identities.iter().any(|(_, known)| known.as_str() == identity)
            {
                identities.push((
                    format!("$EVENT_{event_index}_IDENTITY_{identity_index}"),
                    CommitId::new(identity),
                ));
            }
        }
    }
    identities
}

// ---- BET-2661 S11 ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum S11Shape {
    Native,
    Adopt,
    Edit,
    MissingParents,
    EmptyParents,
    Historical,
    Inherited,
    Plain,
    Outside,
    Carrier,
    ShortParent,
    HistoricalField,
}

struct S11Lab {
    lab: Lab,
    home: tempfile::TempDir,
    reader: std::path::PathBuf,
    held: CommitId,
    cut: CommitId,
    parent: CommitId,
    bridge: CommitId,
    omitting: CommitId,
    published: CommitId,
    member: CommitId,
    parents: Vec<CommitId>,
    qualified: bool,
    parent_held: bool,
}

fn s11_entry(home: &tempfile::TempDir) -> knives::config::RepoEntry {
    let registry: knives::config::Registry = toml::from_str(
        &std::fs::read_to_string(home.path().join("repos.toml")).expect("S11 registry"),
    )
    .expect("parse S11 registry");
    registry.repos["demo"].clone()
}

fn s11_event_file(home: &tempfile::TempDir, commit: &CommitId) -> std::path::PathBuf {
    knives::ledger::Ledger::at(lab::ledger_path(home.path()))
        .entry_reads()
        .expect("S11 ledger files")
        .into_iter()
        .find_map(|(path, event)| {
            let event = event.expect("parse S11 event");
            (event.kind.is_event()
                && event.evidence.first().is_some_and(|id| id == commit.as_str()))
            .then_some(path)
        })
        .expect("S11 canonical CLI event file")
}

fn s11_header(raw: &str) -> &str {
    raw.strip_prefix("+++\n")
        .expect("S11 opening frontmatter")
        .split_once("+++\n")
        .expect("S11 closing frontmatter")
        .0
}

fn s11_explicit_empty_parents(home: &tempfile::TempDir, commit: &CommitId, explicit: bool) {
    let path = s11_event_file(home, commit);
    let missing = std::fs::read_to_string(&path).expect("read encoded S11 missing parents");
    let empty = missing.replacen("+++\n", "+++\nparents = []\n", 1);
    let missing_header: toml::Value =
        toml::from_str(s11_header(&missing)).expect("parse missing-parent header");
    let empty_header: toml::Value =
        toml::from_str(s11_header(&empty)).expect("parse explicit-empty-parent header");
    assert!(missing_header.get("parents").is_none(), "{missing}");
    assert_eq!(
        empty_header.get("parents").and_then(toml::Value::as_array),
        Some(&Vec::<toml::Value>::new()),
        "{empty}"
    );
    assert_ne!(s11_header(&missing), s11_header(&empty));
    assert_eq!(empty.replacen("parents = []\n", "", 1), missing);
    println!(
        "S11 distinct raw headers before CLI:\nmissing:\n{}\nexplicit empty:\n{}",
        s11_header(&missing),
        s11_header(&empty)
    );
    if explicit {
        std::fs::write(&path, &empty).expect("insert explicit empty parents after encoding");
    }
    let selected = std::fs::read_to_string(path).expect("read selected S11 parent shape");
    assert_eq!(selected, if explicit { empty } else { missing });
}

fn s11_exclude_shape(
    (lab, home): (&Lab, &tempfile::TempDir),
    (parent, held): (&CommitId, &CommitId),
    shape: S11Shape,
) {
    change_evidence_event(home, parent, |event| match shape {
        S11Shape::MissingParents | S11Shape::EmptyParents => event.parents.clear(),
        S11Shape::Historical | S11Shape::HistoricalField => {
            let tree = lab::git_output(
                &lab.temp_origin(),
                ["rev-parse", &format!("{}^{{tree}}", parent.as_str())],
            );
            event.historical = Some(knives::ledger::Historical {
                predecessor: held.as_str().to_owned(),
                tree,
            });
            if shape == S11Shape::Historical {
                event.kind = knives::ledger::Kind::Historical;
            }
        }
        S11Shape::Inherited => {
            event.inherited_predecessor = Some(held.as_str().to_owned());
        }
        S11Shape::Plain => {
            event.parents = vec![knives::ledger::RecordedParent {
                commit: held.as_str().to_owned(),
                branches: vec![knives::release_model::carrier_label(ABSENT_RELEASE)],
            }];
        }
        S11Shape::Outside => event.text.push_str(knives::release_model::RECORDED_OUTSIDE),
        S11Shape::Carrier => {
            event.parents.last_mut().expect("second native parent").branches =
                vec![knives::release_model::carrier_label(ABSENT_RELEASE)];
        }
        S11Shape::ShortParent => {
            event.parents.last_mut().expect("second native parent").commit.truncate(12);
        }
        S11Shape::Native | S11Shape::Adopt | S11Shape::Edit => {
            panic!("S11 native events must not be synthesized");
        }
    });
    if matches!(shape, S11Shape::MissingParents | S11Shape::EmptyParents) {
        s11_explicit_empty_parents(home, parent, shape == S11Shape::EmptyParents);
    }
    let event = supersession_event(home, parent);
    assert!(event.evidence.len() >= 3, "usable evidence-only members: {event:?}");
    if shape == S11Shape::Plain {
        assert_eq!(
            knives::release_model::plain_commits_carrier(&event, ABSENT_RELEASE),
            Some(held.clone())
        );
    }
    let path = s11_event_file(home, parent);
    println!(
        "S11 canonical excluded event {}:\n{}",
        path.display(),
        std::fs::read_to_string(&path).expect("capture S11 excluded event bytes")
    );
}

/// H is published on the older name. W is the sole native Cut on R, or a
/// native adopt/edit after that Cut. An advance explicitly replaces M by W
/// while the other members remain, and records W without a carrier label.
/// P drops W and has no Git path to it. Only test-owned retention refs are
/// removed; the reader has its own object store.
#[allow(
    clippy::too_many_lines,
    reason = "the native Cut, member-parent advance, publication and independent clone are one fixture"
)]
fn s11_lab(shape: S11Shape, nested: bool, qualified: bool, parent_held: bool) -> S11Lab {
    let lab = Lab::new();
    for tool in ["jj", "git"] {
        let version = supersession_tool(lab.temp_path(), tool, &["--version"]);
        assert!(version.status.success(), "{}", both(&version));
    }
    lab.branch("feat/s11-m", "m.txt", "m one\nm two\n");
    lab.branch("feat/s11-n", "n.txt", "n\n");
    let member = commit_at(&lab, "feat/s11-m");
    let (home, _) = release_test_home(&lab);
    let run = |args: &[&str]| supersession_release((&lab, &home), lab.work_path(), false, args);
    let first = run(&["cut", EVIDENCE_RELEASE]);
    assert_eq!(first.status.code(), Some(0), "fixture H: {}", both(&first));
    let held = publish_dated(&lab, &home, EVIDENCE_RELEASE);
    let made = run(&["cut", ABSENT_RELEASE]);
    assert_eq!(made.status.code(), Some(0), "fixture Cut W: {}", both(&made));
    let cut = commit_at(&lab, ABSENT_RELEASE);
    if shape == S11Shape::Adopt {
        lab.jj_work(["describe", "-r", "feat/s11-n", "-m", "rewritten n metadata"]);
        let adopted = run(&["adopt", ABSENT_RELEASE]);
        assert_eq!(
            adopted.status.code(),
            Some(0),
            "fixture native adopt W: {}",
            both(&adopted)
        );
    } else if shape == S11Shape::Edit {
        lab.branch("feat/s11-extra", "extra.txt", "extra\n");
        let included = run(&["include", "feat/s11-extra"]);
        assert_eq!(included.status.code(), Some(0), "{}", both(&included));
        lab.push_branch("feat/s11-extra");
    }
    let parent = commit_at(&lab, ABSENT_RELEASE);
    let parent_event = supersession_event(&home, &parent);
    let actual = knives::jj::Repo::open(lab.work_path())
        .expect("S11 producer")
        .parent_commits(parent.as_str())
        .expect("W actual Git parents");
    let stored: Vec<_> = parent_event
        .parents
        .iter()
        .map(|recorded| CommitId::new(&recorded.commit))
        .collect();
    if shape == S11Shape::Adopt {
        assert!(parent_event.text.contains("adopted:"), "{parent_event:?}");
        assert_ne!(stored, actual, "adopt must copy the replaced parents");
    } else {
        assert_eq!(stored, actual, "native W must store its actual parents");
    }
    assert!(
        knives::jj::Repo::open(lab.work_path())
            .expect("S11 producer ancestry")
            .is_ancestor(&member, &parent)
            .expect("W holds M through its actual parents")
    );
    if nested {
        // A release tip that still joins two lines past upstream is not a
        // legal member. Land W's other parents first, leaving only M past
        // upstream, so the real --from advance can admit this native W.
        lab.publish_pull("feat/s11-n", 11);
        lab.merge_pull_with_merge_commit(11);
        if shape == S11Shape::Edit {
            lab.publish_pull("feat/s11-extra", 12);
            lab.merge_pull_with_merge_commit(12);
        }
        let opened = knives::jj::Repo::open(lab.work_path()).expect("S11 landed parents");
        let trunk = opened.resolve_commit("main@upstream").expect("S11 advanced upstream");
        assert_eq!(
            opened.merges_between(&[trunk], &parent).expect("W's remaining member line"),
            [] as [CommitId; 0]
        );
    }
    lab.jj_work(["bookmark", "create", "feat/s11-parent", "-r", parent.as_str()]);
    lab.branch("feat/s11-x", "x.txt", "x\n");
    let included = run(&["include", "feat/s11-x"]);
    assert_eq!(included.status.code(), Some(0), "fixture later edit: {}", both(&included));
    let bridge = if nested {
        let advanced = run(&[
            "advance",
            "feat/s11-parent",
            "--from",
            member.as_str(),
        ]);
        assert_eq!(
            advanced.status.code(),
            Some(0),
            "fixture W as a member parent: {}",
            both(&advanced)
        );
        let bridge = commit_at(&lab, ABSENT_RELEASE);
        let event = supersession_event(&home, &bridge);
        assert!(
            event.parents.iter().any(|recorded| {
                recorded.commit == parent.as_str()
                    && !recorded
                        .branches
                        .contains(&knives::release_model::carrier_label(ABSENT_RELEASE))
            }),
            "the later write needs W as an unlabelled member parent: {event:?}"
        );
        bridge
    } else {
        commit_at(&lab, ABSENT_RELEASE)
    };
    let target = if nested { parent.as_str() } else { member.as_str() };
    let dropped = run(&["drop", target, "--why", "S11 deliberate composition drop"]);
    assert_eq!(dropped.status.code(), Some(0), "fixture P: {}", both(&dropped));
    let omitting = commit_at(&lab, ABSENT_RELEASE);
    if nested {
        // W is a native carrier of the bridge in hand, even though that
        // bridge's event records it as an unlabelled member parent. The
        // ordinary edit preserves the carrier's tree delta. Finish P by
        // recording its deliberate removal, not by fabricating an event.
        lab.jj_work(["edit", ABSENT_RELEASE]);
        std::fs::remove_file(lab.work_path().join("m.txt"))
            .expect("remove the content the carrier delta preserved");
        lab.jj_work(["new", "-r", "main@origin"]);
        let adopted = run(&[
            "adopt",
            ABSENT_RELEASE,
            "--why",
            "S11 remove the content preserved from the dropped carrier",
        ]);
        assert_eq!(
            adopted.status.code(),
            Some(0),
            "fixture final P: {}",
            both(&adopted)
        );
    }
    let published = commit_at(&lab, ABSENT_RELEASE);
    let parents = release_parents(&lab, ABSENT_RELEASE);
    let opened = knives::jj::Repo::open(lab.work_path()).expect("S11 final producer");
    assert!(!opened.is_ancestor(&parent, &published).expect("P excludes W"));
    assert!(!opened.is_ancestor(&member, &published).expect("P excludes M"));
    drop(opened);
    for branch in ["feat/s11-n", "feat/s11-x"] {
        lab.push_branch(branch);
    }
    if qualified {
        assert_eq!(publish_dated(&lab, &home, ABSENT_RELEASE), published);
    }
    if !matches!(shape, S11Shape::Native | S11Shape::Adopt | S11Shape::Edit) {
        s11_exclude_shape((&lab, &home), (&parent, &held), shape);
    }
    for event in entries(&home) {
        if event.kind.is_event()
            && event.subject.as_deref() == Some(ABSENT_RELEASE)
            && let Some(id) = event.evidence.first()
            && id != published.as_str()
            && id != omitting.as_str()
            && (!parent_held || id != parent.as_str())
        {
            lab::unpublish(&lab, &CommitId::new(id));
        }
    }
    let reader = fresh_clone(&lab, "s11-reader");
    let sync = lab::knives_sync(&lab, &home, &reader);
    supersession_output(&["sync", "demo", "--no-github"], &sync);
    assert!(matches!(sync.status.code(), Some(0 | 1)), "{}", both(&sync));
    for branch in ["feat/s11-n", "feat/s11-x"] {
        lab.jj_at(&reader, ["bookmark", "track", &format!("{branch}@origin")]);
    }
    lab.jj_at(&reader, ["bookmark", "set", ABSENT_RELEASE, "-r", published.as_str()]);
    assert_ne!(
        std::fs::canonicalize(reader.join(".jj/repo/op_store")).expect("reader op store"),
        std::fs::canonicalize(lab.work_path().join(".jj/repo/op_store"))
            .expect("producer op store")
    );
    lab::historical_capture::record_before_removal(lab.work_path(), "S11 producer");
    std::fs::remove_dir_all(lab.work_path()).expect("remove S11 producer operation log");
    let fixture = S11Lab {
        lab,
        home,
        reader,
        held,
        cut,
        parent,
        bridge,
        omitting,
        published,
        member,
        parents,
        qualified,
        parent_held,
    };
    s11_capture(&fixture);
    fixture
}

fn s11_capture(fixture: &S11Lab) {
    for commit in [
        &fixture.parent,
        &fixture.held,
        &fixture.published,
        &fixture.member,
    ] {
        let output = supersession_tool(
            &fixture.reader,
            "jj",
            &["log", "--no-graph", "-r", commit.as_str(), "-T", "commit_id"],
        );
        let held = commit != &fixture.parent || fixture.parent_held;
        assert_eq!(output.status.success(), held, "{}", both(&output));
        if held {
            assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), commit.as_str());
        }
    }
    let refs = supersession_tool(&fixture.reader, "git", &["show-ref", "--heads", "--tags"]);
    assert!(refs.status.success(), "{}", both(&refs));
    for (path, event) in knives::ledger::Ledger::at(lab::ledger_path(fixture.home.path()))
        .entry_reads()
        .expect("S11 encoded ledger")
    {
        event.expect("S11 readable canonical event");
        println!(
            "S11 ledger {}:\n{}",
            path.display(),
            std::fs::read_to_string(&path).expect("capture S11 entry bytes")
        );
    }
}

fn s11_assert_omitted_lines(opened: &knives::jj::Repo, fixture: &S11Lab) {
    let trunk = opened.resolve_commit("main@upstream").expect("S11 member trunk");
    let base = opened
        .fork_point_of(std::slice::from_ref(&fixture.member), &trunk)
        .expect("S11 member base");
    let lines = opened
        .member_lines("feat/s11-m", (&base, &fixture.member), &fixture.published)
        .expect("native omitted member lines");
    let lost: Vec<_> = lines
        .lost
        .iter()
        .map(|line| {
            (
                line.path.as_str(),
                line.line,
                line.text.as_deref(),
                line.carried_forward,
            )
        })
        .collect();
    assert_eq!(
        lost,
        [
            ("m.txt", Some(1), Some("m one"), false),
            ("m.txt", Some(2), Some("m two"), false),
        ]
    );
}

fn s11_assert_fixture(fixture: &S11Lab) {
    let opened = knives::jj::Repo::open(&fixture.reader).expect("S11 reader");
    assert_eq!(
        opened.held_commit(fixture.parent.as_str()).expect("read W presence"),
        fixture.parent_held.then(|| fixture.parent.clone())
    );
    for commit in [&fixture.member, &fixture.held, &fixture.published] {
        assert_eq!(
            opened.held_commit(commit.as_str()).expect("read held identity"),
            Some(commit.clone())
        );
    }
    s11_assert_omitted_lines(&opened, fixture);
    let all = entries(&fixture.home);
    let entry = s11_entry(&fixture.home);
    let baseline = knives::release_model::CompositionBaseline::read(&all, &entry, None);
    assert_eq!(
        baseline
            .writes
            .iter()
            .filter(|write| write.name == ABSENT_RELEASE
                && write.kind == knives::release_model::RecordedWriteKind::Cut)
            .count(),
        1,
        "W's name has only one structural Cut"
    );
    assert_eq!(
        baseline.previous_cut.as_ref().expect("sole Cut of R").commit,
        fixture.cut
    );
    assert_eq!(
        baseline.newest_write.as_ref().expect("P newest write").commit,
        fixture.published
    );
    let parent = baseline
        .writes
        .iter()
        .find(|write| write.commit == fixture.parent)
        .expect("active W");
    assert_eq!(parent.name, ABSENT_RELEASE);
    assert!(baseline.stand_in(&opened, parent).expect("stand-in read").is_none());
    assert!(
        baseline.writes.iter().position(|write| write.commit == fixture.published)
            < baseline.writes.iter().position(|write| write.commit == fixture.parent)
    );
    assert!(baseline.listing_write(&fixture.member).is_some());
    let notes = knives::commands::release::PublishedNotes::read(&all, ABSENT_RELEASE);
    assert_eq!(notes.note_publishes(&fixture.published), fixture.qualified);
    assert!(!notes.note_publishes(&fixture.parent));
    assert_eq!(opened.tags_on(&fixture.published).expect("P tags"), [] as [String; 0]);
    if fixture.qualified {
        assert_eq!(
            opened.resolve_commit(&format!("{ABSENT_RELEASE}@origin")).expect("R publish ref"),
            fixture.published
        );
    } else {
        assert!(opened.resolve_commit(&format!("{ABSENT_RELEASE}@origin")).is_err());
    }
}

fn s11_refused(fixture: &S11Lab, args: &[&str]) -> String {
    s11_assert_fixture(fixture);
    let before = entries(&fixture.home);
    let refs = lab::visible_commits_and_bookmarks(&fixture.reader);
    let output = supersession_release(
        (&fixture.lab, &fixture.home),
        &fixture.reader,
        false,
        args,
    );
    let out = both(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert_eq!(entries(&fixture.home), before, "{out}");
    assert_eq!(lab::visible_commits_and_bookmarks(&fixture.reader), refs, "{out}");
    out
}

fn s11_assert_recorded_exit(
    fixture: &S11Lab,
    output: &std::process::Output,
    out: &str,
) {
    let opened = knives::jj::Repo::open(&fixture.reader).expect("S11 upstream finding");
    let trunk = opened
        .resolve_commit("main@upstream")
        .expect("S11 upstream trunk");
    let contains_trunk = opened
        .is_ancestor(&trunk, &fixture.published)
        .expect("S11 published composition's upstream ancestry");
    assert_eq!(
        output.status.code(),
        Some(if contains_trunk { 0 } else { 1 }),
        "{out}"
    );
    if !contains_trunk {
        assert!(
            out.lines().any(|line| {
                line.contains(ABSENT_RELEASE)
                    && line.contains(trunk.short())
                    && line.contains("does not contain the upstream trunk")
            }),
            "{out}"
        );
    }
}

fn s11_assert_reaped_names(
    fixture: &S11Lab,
    (mut before, created): (knives::detect::stale_parents::BookmarkTips, &CommitId),
    out: &str,
) {
    for (release, commit) in [
        (EVIDENCE_RELEASE, &fixture.held),
        (ABSENT_RELEASE, &fixture.published),
    ] {
        assert!(
            out.lines().any(|line| {
                line.starts_with(&format!("demo: reaped {release} "))
                    && line.contains("refs forgotten everywhere")
            }),
            "{out}"
        );
        before.retain(|reference, recorded| {
            if reference.branch().as_str() == release {
                assert_eq!(*recorded, *commit);
                false
            } else {
                true
            }
        });
    }
    assert_eq!(
        before.insert(
            knives::ids::BookmarkRef::Local(knives::ids::BranchName::new(EVIDENCE_NEXT)),
            created.clone(),
        ),
        None
    );
    assert_eq!(
        before.insert(
            knives::ids::BookmarkRef::Remote {
                branch: knives::ids::BranchName::new(EVIDENCE_NEXT),
                remote: knives::ids::RemoteName::new("git"),
            },
            created.clone(),
        ),
        None
    );
    let names = knives::jj::Repo::open(&fixture.reader)
        .expect("S11 refs after")
        .bookmark_tips()
        .expect("S11 named refs after");
    assert_eq!(names, before, "{out}");
}

fn s11_recorded(fixture: &S11Lab, args: &[&str]) -> (String, S11StructuralAnswer) {
    s11_assert_fixture(fixture);
    let before = entries(&fixture.home);
    println!("S11 names before: {}", lab::visible_commits_and_bookmarks(&fixture.reader).1);
    let old = knives::jj::Repo::open(&fixture.reader)
        .expect("S11 refs before")
        .bookmark_tips()
        .expect("S11 named refs before");
    let output = supersession_release(
        (&fixture.lab, &fixture.home),
        &fixture.reader,
        false,
        args,
    );
    let out = both(&output);
    s11_assert_recorded_exit(fixture, &output, &out);
    let structural = s11_structural_answer_at(fixture, &before, false);
    let after = entries(&fixture.home);
    assert_eq!(&after[..before.len()], before.as_slice(), "{out}");
    assert_eq!(after.len(), before.len() + 1, "{out}");
    let event = after.last().expect("S11 accepted cut");
    assert_eq!(event.kind, knives::ledger::Kind::Event);
    assert_eq!(event.subject.as_deref(), Some(EVIDENCE_NEXT));
    assert!(event.text.starts_with(&format!("cut {EVIDENCE_NEXT} as ")), "{event:?}");
    assert!(records_dropped(event, &fixture.member), "{event:?}");
    assert!(!records_lost(event, &fixture.member), "{event:?}");
    assert_eq!(event.loss_references, [] as [String; 0]);
    let recorded_parents: Vec<_> = event
        .parents
        .iter()
        .map(|parent| CommitId::new(&parent.commit))
        .collect();
    assert_eq!(recorded_parents, fixture.parents, "{event:?}");
    let created = knives::jj::Repo::open(&fixture.reader)
        .expect("S11 accepted reader")
        .resolve_commit(EVIDENCE_NEXT)
        .expect("new named cut");
    let mut evidence = vec![created.as_str().to_owned()];
    evidence.extend(fixture.parents.iter().map(ToString::to_string));
    assert_eq!(event.evidence, evidence, "{event:?}");
    assert!(!event.text.contains("; why lost: "), "{event:?}");
    println!("S11 names after: {}", lab::visible_commits_and_bookmarks(&fixture.reader).1);
    s11_assert_reaped_names(fixture, (old, &created), &out);
    (out, structural)
}

type S11StructuralAnswer = (Vec<bool>, String, bool);

fn s11_structural_answer(fixture: &S11Lab, unknown: bool) -> S11StructuralAnswer {
    s11_structural_answer_at(fixture, &entries(&fixture.home), unknown)
}

fn s11_structural_answer_at(
    fixture: &S11Lab,
    all: &[knives::ledger::Entry],
    unknown: bool,
) -> S11StructuralAnswer {
    let opened = knives::jj::Repo::open(&fixture.reader).expect("S11 structural reader");
    let entry = s11_entry(&fixture.home);
    let baseline = knives::release_model::CompositionBaseline::read(all, &entry, None);
    let base = opened.resolve_commit("main@upstream").expect("S11 base");
    let listed = baseline
        .previous_cut
        .iter()
        .chain(&baseline.newest_write)
        .map(|write| write.lists(&opened, Some(&base), &fixture.member).expect("structural listed"))
        .collect::<Vec<_>>();
    assert_eq!(listed, [true, false]);
    match baseline.left_out(&opened, (&fixture.member, Some(&base))).expect("S11 left_out") {
        knives::release_model::LeftOut::By { write, afresh } => {
            assert!(!unknown, "excluded W supplied an ancestry proof");
            assert_eq!(write.commit, fixture.omitting);
            assert!(afresh);
            (listed, write.name.clone(), afresh)
        }
        knives::release_model::LeftOut::Unknown { write, parent } => {
            assert!(unknown, "qualified native Cut stayed structurally unread");
            assert_eq!(write.commit, fixture.bridge);
            assert_eq!(*parent, fixture.parent);
            (listed, write.name.clone(), false)
        }
        knives::release_model::LeftOut::Kept => panic!("S11 P deliberately leaves M out"),
    }
}

fn s11_unproven(fixture: &S11Lab) {
    s11_structural_answer(fixture, true);
    let out = s11_refused(
        fixture,
        &[
            "cut",
            EVIDENCE_NEXT,
            "--allow-loss",
            "S11 neither allowance proves ancestry",
            "--allow-drop",
            fixture.member.short(),
        ],
    );
    assert!(out.contains("nothing proves the drop"), "{out}");
    assert!(out.contains("fetch") && out.contains(fixture.parent.short()), "{out}");
    assert!(out.contains(fixture.member.short()) && out.contains(ABSENT_RELEASE), "{out}");
    assert!(out.contains(fixture.bridge.short()), "{out}");
}

fn s11_afresh(allowed: bool) {
    let fixture = s11_lab(S11Shape::Native, false, true, false);
    s11_structural_answer(&fixture, false);
    let out = if allowed {
        s11_recorded(
            &fixture,
            &["cut", EVIDENCE_NEXT, "--allow-drop", fixture.member.short()],
        )
        .0
    } else {
        let out = s11_refused(&fixture, &["cut", EVIDENCE_NEXT]);
        assert!(out.contains(&format!("--allow-drop {}", fixture.member.short())), "{out}");
        assert!(!out.contains("fetch "), "{out}");
        out
    };
    assert!(!out.to_ascii_lowercase().contains("supersed"), "{out}");
    assert!(!out.contains("--allow-loss"), "{out}");
}

fn s11_supersession_refusal(fixture: &SupersessionLab, args: &[&str]) -> String {
    let opened = knives::jj::Repo::open(&fixture.reader).expect("S11 omission reader");
    for write in &fixture.writes {
        assert_eq!(opened.held_commit(write.as_str()).expect("W absence"), None);
    }
    assert_eq!(
        opened.held_commit(fixture.published.as_str()).expect("held P"),
        Some(fixture.published.clone())
    );
    let all = entries(&fixture.home);
    let notes = knives::commands::release::PublishedNotes::read(&all, fixture.release);
    assert!(notes.note_publishes(&fixture.published));
    let entry = s11_entry(&fixture.home);
    let baseline = knives::release_model::CompositionBaseline::read(&all, &entry, None);
    let listing = baseline.listing_write(&fixture.member).expect("omitted M listing");
    assert_eq!(listing.commit, *fixture.writes.last().expect("absent W3"));
    assert!(baseline.stand_in(&opened, listing).expect("stand-in").is_none());
    let before = entries(&fixture.home);
    let refs = lab::visible_commits_and_bookmarks(&fixture.reader);
    let output = supersession_release(
        (&fixture.lab, &fixture.home),
        &fixture.reader,
        false,
        args,
    );
    let out = both(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert_eq!(entries(&fixture.home), before, "{out}");
    assert_eq!(lab::visible_commits_and_bookmarks(&fixture.reader), refs, "{out}");
    assert_supersession_evidence(&out, fixture);
    out
}

fn s11_omission_subject(fixture: &SupersessionLab, history_holds: bool) -> CommitId {
    if !history_holds {
        fixture.lab.jj_at(
            &fixture.reader,
            ["new", "-r", "main@origin", "-m", "independent S11 replacement"],
        );
        std::fs::write(fixture.reader.join("alpha.txt"), "alpha one\nalpha TWO\n")
            .expect("write independent replacement");
        fixture.lab.jj_at(
            &fixture.reader,
            ["bookmark", "create", "feat/s11-independent", "-r", "@"],
        );
    }
    let replacement = if history_holds {
        fixture.replacement.as_str()
    } else {
        "feat/s11-independent"
    };
    fixture.lab.jj_at(
        &fixture.reader,
        [
            "new",
            "-r",
            replacement,
            "-r",
            "feat/beta",
            "-r",
            "feat/gamma",
            "-m",
            "S11 hand cut with the old member omitted as a parent",
        ],
    );
    fixture.lab.jj_at(
        &fixture.reader,
        ["bookmark", "create", "s11-hand-subject", "-r", "@"],
    );
    fixture.lab.jj_at(&fixture.reader, ["new", "-r", "main@origin"]);
    let opened = knives::jj::Repo::open(&fixture.reader).expect("S11 hand subject");
    let subject = opened.resolve_commit("s11-hand-subject").expect("native subject");
    assert_eq!(
        opened.is_ancestor(&fixture.member, &subject).expect("native M history"),
        history_holds
    );
    assert_supersession_alpha_loss(&opened, &fixture.member, &subject);
    subject
}

fn s11_assert_omission_event(
    (fixture, subject): (&SupersessionLab, &CommitId),
    history_holds: bool,
    before: &[knives::ledger::Entry],
    out: &str,
) -> CommitId {
    let after = entries(&fixture.home);
    assert_eq!(&after[..before.len()], before);
    assert_eq!(after.len(), before.len() + 1, "{out}");
    let event = after.last().expect("S11 omission event");
    assert_eq!(event.subject.as_deref(), Some(fixture.next));
    assert_eq!(
        event.loss_references,
        if history_holds {
            vec![fixture.member.to_string()]
        } else {
            Vec::new()
        },
        "{event:?}"
    );
    assert_eq!(records_lost(event, &fixture.member), history_holds, "{event:?}");
    assert_eq!(records_dropped(event, &fixture.member), !history_holds, "{event:?}");
    assert_eq!(event.kind, knives::ledger::Kind::Event);
    if history_holds {
        assert!(event.text.contains("alpha.txt:2"), "{event:?}");
    }
    assert!(!event.parents.iter().any(|parent| parent.commit == fixture.member.as_str()));
    let reader = knives::jj::Repo::open(&fixture.reader).expect("accepted omission");
    let created = reader.resolve_commit(fixture.next).expect("new named ref");
    assert_eq!(created, *subject);
    let parents = reader.parent_commits(subject.as_str()).expect("hand cut actual parents");
    assert_eq!(
        event
            .parents
            .iter()
            .map(|parent| CommitId::new(&parent.commit))
            .collect::<Vec<_>>(),
        parents
    );
    let mut expected_evidence = vec![subject.to_string()];
    expected_evidence.extend(parents.iter().map(ToString::to_string));
    assert_eq!(event.evidence, expected_evidence, "{event:?}");
    created
}

fn s11_omission(history_holds: bool) {
    let fixture = supersession_lab(false, SupersessionPublication::Note(8), false);
    let subject = s11_omission_subject(&fixture, history_holds);
    let opened = knives::jj::Repo::open(&fixture.reader).expect("S11 omission history");
    assert_eq!(
        opened.is_ancestor(&fixture.member, &subject).expect("subject history"),
        history_holds
    );
    assert_supersession_alpha_loss(&opened, &fixture.member, &subject);
    let mut args = vec!["cut", fixture.next, "--at", subject.as_str()];
    let mut wrong = args.clone();
    wrong.extend(if history_holds {
        ["--allow-drop", fixture.member.short()]
    } else {
        ["--allow-loss", "S11 cannot waive a drop as a loss"]
    });
    let refused = s11_supersession_refusal(&fixture, &wrong);
    if history_holds {
        assert!(refused.contains("--allow-loss") && refused.contains("alpha two"), "{refused}");
        assert!(
            refused.lines().any(|line| line.contains("alpha.txt:2")
                && line.contains("alpha two")),
            "{refused}"
        );
        args.extend(["--allow-loss", "S11 reviewed history-held omitted member"]);
    } else {
        assert!(
            refused.contains(&format!("--allow-drop {}", fixture.member.short())),
            "{refused}"
        );
        args.extend(["--allow-drop", fixture.member.short()]);
    }
    let before = entries(&fixture.home);
    println!("S11 omission names before: {}", lab::visible_commits_and_bookmarks(&fixture.reader).1);
    let old = knives::jj::Repo::open(&fixture.reader)
        .expect("omission refs before")
        .bookmark_tips()
        .expect("omission named refs before");
    let accepted = supersession_release(
        (&fixture.lab, &fixture.home),
        &fixture.reader,
        false,
        &args,
    );
    let out = both(&accepted);
    assert_eq!(accepted.status.code(), Some(0), "{out}");
    assert_supersession_evidence(&out, &fixture);
    if history_holds {
        assert!(
            out.lines()
                .any(|line| line.contains("alpha.txt:2") && line.contains("alpha two")),
            "{out}"
        );
    }
    let created = s11_assert_omission_event((&fixture, &subject), history_holds, &before, &out);
    let reader = knives::jj::Repo::open(&fixture.reader).expect("omission refs after");
    println!("S11 omission names after: {}", lab::visible_commits_and_bookmarks(&fixture.reader).1);
    let mut names = reader.bookmark_tips().expect("omission named refs after");
    assert_eq!(
        names.remove(&knives::ids::BookmarkRef::Local(knives::ids::BranchName::new(
            fixture.next
        ))),
        Some(created)
    );
    assert_eq!(names, old);
}

fn s11_structural_parity(shape: S11Shape) {
    let control = s11_lab(shape, true, true, true);
    let (_, expected) = s11_recorded(
        &control,
        &["cut", EVIDENCE_NEXT, "--allow-drop", control.member.short()],
    );
    let absent = s11_lab(shape, true, true, false);
    if shape == S11Shape::Adopt {
        s11_unproven(&absent);
    } else {
        let (out, actual) = s11_recorded(
            &absent,
            &["cut", EVIDENCE_NEXT, "--allow-drop", absent.member.short()],
        );
        assert!(
            out.lines().any(|line| line.contains(absent.parent.short())
                && line.contains(ABSENT_RELEASE)
                && line.contains(absent.published.short())
                && line.to_ascii_lowercase().contains("supersed")),
            "{out}"
        );
        assert_eq!(actual, expected);
    }
}

#[test]
fn same_name_supersession_s11_drop_precedence() {
    let variants = [
        "afresh-drop-refused",
        "afresh-drop-allowed",
        "omission-history-holds",
        "omission-history-lacks",
        "native-cut-structural-parity",
        "unqualified-parent-unproven",
        "adopt-parent-mismatch-unproven",
        "s11-cut-parents-field-missing",
        "s11-cut-parents-empty",
        "s11-edit-not-adopt",
        "s11-historical-entry",
        "s11-cut-inherited-predecessor",
        "s11-plain-record",
        "s11-recorded-outside",
        "s11-cut-carrier-parent",
        "s11-cut-short-parent-id",
        "s11-event-with-historical-field",
    ];
    let mut failures = Vec::new();
    for id in variants {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match id {
            "afresh-drop-refused" => s11_afresh(false),
            "afresh-drop-allowed" => s11_afresh(true),
            "omission-history-holds" => s11_omission(true),
            "omission-history-lacks" => s11_omission(false),
            "native-cut-structural-parity" => s11_structural_parity(S11Shape::Native),
            "adopt-parent-mismatch-unproven" => s11_structural_parity(S11Shape::Adopt),
            _ => {
                let shape = match id {
                    "unqualified-parent-unproven" => S11Shape::Native,
                    "s11-cut-parents-field-missing" => S11Shape::MissingParents,
                    "s11-cut-parents-empty" => S11Shape::EmptyParents,
                    "s11-edit-not-adopt" => S11Shape::Edit,
                    "s11-historical-entry" => S11Shape::Historical,
                    "s11-cut-inherited-predecessor" => S11Shape::Inherited,
                    "s11-plain-record" => S11Shape::Plain,
                    "s11-recorded-outside" => S11Shape::Outside,
                    "s11-cut-carrier-parent" => S11Shape::Carrier,
                    "s11-cut-short-parent-id" => S11Shape::ShortParent,
                    "s11-event-with-historical-field" => S11Shape::HistoricalField,
                    _ => panic!("S11 manifest has an unknown variant"),
                };
                let fixture = s11_lab(shape, true, id != "unqualified-parent-unproven", false);
                s11_unproven(&fixture);
            }
        }));
        match result {
            Ok(()) => println!("PASS S11 {id}"),
            Err(error) => {
                let message = error
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| error.downcast_ref::<&str>().copied())
                    .unwrap_or("native S11 variant panicked without a string");
                failures.push(format!("{id}: {message}"));
            }
        }
    }
    assert_eq!(failures, [] as [String; 0], "S11 native failures");
}

// ---- BET-2661 S13 S14 ----

/// Produce the chain with native writers before deleting its only producing
/// checkout. The optional earlier publication is recorded before every W.
#[allow(
    clippy::too_many_lines,
    reason = "the ordered native writes and independent clone are one fixture"
)]
fn s13_lab(length: usize, publication_before_writes: bool) -> SupersessionLab {
    assert!((1..=3).contains(&length));
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    for tool in ["jj", "git"] {
        let version = supersession_tool(lab.temp_path(), tool, &["--version"]);
        assert!(version.status.success(), "{}", both(&version));
    }
    let member = commit_at(&lab, "feat/alpha");
    let (home, _) = release_test_home(&lab);
    let run = |args: &[&str]| supersession_release((&lab, &home), lab.work_path(), false, args);
    let initial = run(&["cut", EVIDENCE_RELEASE]);
    assert!(initial.status.success(), "H: {}", both(&initial));
    let held = publish_dated(&lab, &home, EVIDENCE_RELEASE);
    let cut = run(&["cut", ABSENT_RELEASE]);
    assert!(cut.status.success(), "initial R: {}", both(&cut));
    let first = commit_at(&lab, ABSENT_RELEASE);
    let mut writes = Vec::new();
    if publication_before_writes {
        lab.branch("feat/gamma", "gamma.txt", "gamma\n");
        let included = run(&["include", "feat/gamma"]);
        assert!(included.status.success(), "W1: {}", both(&included));
        writes.push(commit_at(&lab, ABSENT_RELEASE));
    } else {
        writes.push(first.clone());
    }
    if length >= 2 {
        if publication_before_writes {
            lab.jj_work([
                "describe",
                "-r",
                ABSENT_RELEASE,
                "-m",
                "later unpublished metadata",
            ]);
            let adopted = run(&["adopt", ABSENT_RELEASE]);
            assert!(adopted.status.success(), "W2: {}", both(&adopted));
        } else {
            lab.branch("feat/gamma", "gamma.txt", "gamma\n");
            let included = run(&["include", "feat/gamma"]);
            assert!(included.status.success(), "W2: {}", both(&included));
        }
        writes.push(commit_at(&lab, ABSENT_RELEASE));
    }
    if length == 3 {
        lab.jj_work([
            "describe",
            "-r",
            ABSENT_RELEASE,
            "-m",
            "last unpublished metadata",
        ]);
        let adopted = run(&["adopt", ABSENT_RELEASE]);
        assert!(adopted.status.success(), "W3: {}", both(&adopted));
        writes.push(commit_at(&lab, ABSENT_RELEASE));
    }
    lab::extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha one\nalpha TWO\n");
    let replacement = commit_at(&lab, "feat/alpha");
    let advanced = run(&[
        "advance",
        "feat/alpha",
        "--allow-loss",
        "the publication deliberately replaces alpha two",
    ]);
    assert!(advanced.status.success(), "final Edit: {}", both(&advanced));
    let newest = commit_at(&lab, ABSENT_RELEASE);
    legacy_advance_event(&home, &newest);
    let published = if publication_before_writes {
        first
    } else {
        newest.clone()
    };
    record_publication(&lab, &home, (ABSENT_RELEASE, &published));
    for branch in ["feat/alpha", "feat/beta"] {
        lab.push_branch(branch);
    }
    if length >= 2 || publication_before_writes {
        lab.push_branch("feat/gamma");
    }
    for write in &writes {
        lab::unpublish(&lab, write);
    }
    let reader = fresh_clone(&lab, "s13-independent-reader");
    let sync = lab::knives_sync(&lab, &home, &reader);
    supersession_output(&["sync", "demo", "--no-github"], &sync);
    assert!(matches!(sync.status.code(), Some(0 | 1)), "{}", both(&sync));
    for branch in ["feat/alpha", "feat/beta"] {
        lab.jj_at(&reader, ["bookmark", "track", &format!("{branch}@origin")]);
    }
    if length >= 2 || publication_before_writes {
        lab.jj_at(&reader, ["bookmark", "track", "feat/gamma@origin"]);
    }
    lab.jj_at(
        &reader,
        ["bookmark", "set", ABSENT_RELEASE, "-r", newest.as_str()],
    );
    let fixture = SupersessionLab {
        lab,
        home,
        reader,
        release: ABSENT_RELEASE,
        next: EVIDENCE_NEXT,
        series: false,
        writes,
        held,
        published,
        member,
        replacement,
    };
    s13_assert_native_state(&fixture, publication_before_writes);
    lab::historical_capture::record_before_removal(fixture.lab.work_path(), "S13 producer");
    std::fs::remove_dir_all(fixture.lab.work_path()).expect("delete producer operation history");
    assert!(!fixture.lab.work_path().exists(), "producer operation history is unavailable");
    fixture
}

fn s13_registry(fixture: &SupersessionLab) -> knives::config::Registry {
    toml::from_str(
        &std::fs::read_to_string(fixture.home.path().join("repos.toml")).expect("fixture registry"),
    )
    .expect("parse fixture registry")
}

fn s13_capture_commit(fixture: &SupersessionLab, commit: &CommitId, held: bool) {
    let output = supersession_tool(
        &fixture.reader,
        "jj",
        &["log", "--no-graph", "-r", commit.as_str(), "-T", "commit_id"],
    );
    assert_eq!(output.status.success(), held, "native index observation: {}", both(&output));
    if held {
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            commit.as_str()
        );
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "the native fixture checks active order, absence, stand-in exclusion and publication together"
)]
fn s13_assert_native_state(fixture: &SupersessionLab, publication_before_writes: bool) {
    let opened = knives::jj::Repo::open(&fixture.reader).expect("open independent S13 reader");
    let all = entries(&fixture.home);
    let registry = s13_registry(fixture);
    let baseline =
        knives::release_model::CompositionBaseline::read(&all, &registry.repos["demo"], None);
    let position = |commit: &CommitId| {
        baseline
            .writes
            .iter()
            .position(|write| write.commit == *commit)
            .expect("native active write")
    };
    assert_eq!(
        baseline.listing_write(&fixture.member).expect("listing W").commit,
        *fixture.writes.last().expect("last W")
    );
    for write in &fixture.writes {
        assert_eq!(opened.held_commit(write.as_str()).expect("absence, not error"), None);
        s13_capture_commit(fixture, write, false);
        let recorded = baseline
            .writes
            .iter()
            .find(|recorded| recorded.commit == *write)
            .expect("active W");
        assert_eq!(recorded.name, fixture.release);
        assert!(baseline.stand_in(&opened, recorded).expect("stand-in check").is_none());
        if publication_before_writes {
            assert!(position(&fixture.published) > position(write));
        } else {
            assert!(position(&fixture.published) < position(write));
        }
    }
    for held in [&fixture.held, &fixture.published, &fixture.member, &fixture.replacement] {
        assert_eq!(
            opened.held_commit(held.as_str()).expect("held object"),
            Some(held.clone())
        );
        s13_capture_commit(fixture, held, true);
    }
    assert!(
        knives::commands::release::PublishedNotes::read(&all, fixture.release)
            .note_publishes(&fixture.published)
    );
    assert_eq!(
        opened.tags_on(&fixture.published).expect("native tag state"),
        [] as [String; 0]
    );
    assert!(
        opened.resolve_commit(&format!("{}@origin", fixture.release)).is_err(),
        "publication is note-only"
    );
    assert_supersession_alpha_loss(&opened, &fixture.member, &fixture.replacement);
    assert_ne!(
        opened.change_id_of(fixture.member.as_str()).expect("old change"),
        opened.change_id_of(fixture.replacement.as_str()).expect("new change")
    );
    let refs = supersession_tool(&fixture.reader, "git", &["show-ref", "--heads", "--tags"]);
    assert!(matches!(refs.status.code(), Some(0 | 1)), "{}", both(&refs));
}

fn s13_note(fixture: &SupersessionLab, commit: &CommitId) {
    let args = [
        "--text",
        "notch",
        fixture.release,
        "--repo",
        "demo",
        "-m",
        "record: published S13 native replacement",
        "--evidence",
        commit.as_str(),
    ];
    let output = lab::knives_command(
        &fixture.reader,
        fixture.home.path(),
        fixture.lab.temp_path(),
        &args,
    )
    .output()
    .expect("record native publication note");
    supersession_output(&args, &output);
    assert_eq!(output.status.code(), Some(0), "{}", both(&output));
}

#[allow(
    clippy::too_many_lines,
    reason = "two native replacements, their active order and independent proofs are one fixture"
)]
fn s13_two_replacements() -> (SupersessionLab, CommitId) {
    let mut fixture = s13_lab(3, false);
    let old = fixture.published.clone();
    // Both are already recorded, but a publication note would prohibit an
    // in-place edit. Remove only that test-owned attestation while building
    // P_new, then attest both real native writes.
    let note = s14_note_path(&fixture, &old);
    std::fs::remove_file(note).expect("temporarily remove fixture publication note");
    fixture.lab.jj_at(
        &fixture.reader,
        ["new", "-r", "main@origin", "-m", "second replacement member"],
    );
    std::fs::write(fixture.reader.join("neutral.txt"), "second replacement\n")
        .expect("write neutral member");
    fixture.lab.jj_at(
        &fixture.reader,
        ["bookmark", "create", "feat/neutral", "-r", "@"],
    );
    fixture.lab.jj_at(&fixture.reader, ["new", "-r", "main@origin"]);
    let included = supersession_release(
        (&fixture.lab, &fixture.home),
        &fixture.reader,
        false,
        &["include", "feat/neutral"],
    );
    assert_eq!(included.status.code(), Some(0), "{}", both(&included));
    fixture.published = knives::jj::Repo::open(&fixture.reader)
        .expect("new replacement reader")
        .resolve_commit(fixture.release)
        .expect("P_new");
    assert_ne!(fixture.published, old);
    s13_note(&fixture, &old);
    s13_note(&fixture, &fixture.published);
    s13_assert_native_state(&fixture, false);
    let opened = knives::jj::Repo::open(&fixture.reader).expect("two held replacements");
    assert_eq!(opened.held_commit(old.as_str()).expect("held P_old"), Some(old.clone()));
    assert!(
        knives::commands::release::PublishedNotes::read(&entries(&fixture.home), fixture.release)
            .note_publishes(&old)
    );
    let all = entries(&fixture.home);
    let registry = s13_registry(&fixture);
    let baseline =
        knives::release_model::CompositionBaseline::read(&all, &registry.repos["demo"], None);
    let new_position = baseline
        .writes
        .iter()
        .position(|write| write.commit == fixture.published)
        .expect("P_new active");
    let old_position = baseline
        .writes
        .iter()
        .position(|write| write.commit == old)
        .expect("P_old active");
    assert!(new_position < old_position);
    (fixture, old)
}

fn s13_withdraw(fixture: &SupersessionLab, write: &CommitId) {
    let event = supersession_event(&fixture.home, write);
    let kind = knives::release_model::recorded_write(&event, fixture.release)
        .expect("native recorded write")
        .kind;
    let replacement = if *write == fixture.published {
        &fixture.held
    } else {
        &fixture.published
    };
    let text = knives::release_model::withdrawal_text(
        fixture.release,
        (kind, write),
        ("origin", replacement),
    );
    knives::ledger::Scribe::new(
        knives::ledger::Ledger::at(lab::ledger_path(fixture.home.path())),
        knives::ids::UpstreamName::new("demo"),
        fixture.reader.clone(),
        "S13 encoded withdrawal boundary".to_owned(),
    )
    .record(&knives::ledger::Draft {
        evidence: vec![write.as_str().to_owned(), replacement.as_str().to_owned()],
        ..knives::ledger::Draft::event(Some(fixture.release), text, None)
    })
    .expect("encode ordinary withdrawal boundary");
}

fn s13_assert_loss_refusal(fixture: &SupersessionLab) -> String {
    let before = entries(&fixture.home);
    let names = lab::visible_commits_and_bookmarks(&fixture.reader).1;
    let output = supersession_release(
        (&fixture.lab, &fixture.home),
        &fixture.reader,
        false,
        &["cut", fixture.next],
    );
    let out = both(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains("--allow-loss") && out.contains(fixture.member.short()), "{out}");
    let lost: Vec<_> = out.lines().filter(|line| line.contains("added line lost")).collect();
    assert_eq!(lost.len(), 1, "{out}");
    assert!(lost[0].contains("alpha.txt:2") && lost[0].contains("alpha two"), "{out}");
    assert_eq!(entries(&fixture.home), before, "{out}");
    assert_eq!(lab::visible_commits_and_bookmarks(&fixture.reader).1, names, "{out}");
    out
}

fn s13_assert_report(
    out: &str,
    fixture: &SupersessionLab,
    superseded: &[CommitId],
    rejected_replacement: Option<&CommitId>,
) {
    for write in superseded {
        let lines: Vec<_> = out
            .lines()
            .filter(|line| {
                line.to_ascii_lowercase().contains("supersed")
                    && line.contains(fixture.release)
                    && line.contains(write.short())
                    && line.contains(fixture.published.short())
            })
            .collect();
        assert_eq!(lines.len(), 1, "one evidence record per full W: {out}");
        if let Some(old) = rejected_replacement {
            assert!(!lines[0].contains(old.short()), "newest P must win: {out}");
        }
    }
    if superseded.is_empty() {
        assert!(!out.to_ascii_lowercase().contains("supersed"), "{out}");
    }
    assert!(
        out.lines().any(|line| line.contains(fixture.held.short())
            && (line.contains("reference") || line.contains("read against"))),
        "effective H: {out}"
    );
    let lost: Vec<_> = out.lines().filter(|line| line.contains("added line lost")).collect();
    assert_eq!(lost.len(), 1, "{out}");
    assert!(lost[0].contains("alpha.txt:2") && lost[0].contains("alpha two"), "{out}");
}

fn s13_assert_refs_after_reap(
    fixture: &SupersessionLab,
    before: &knives::detect::BookmarkTips,
    created: &CommitId,
    out: &str,
) {
    let registry = s13_registry(fixture);
    let entry = &registry.repos["demo"];
    let mut with_next = before.clone();
    assert_eq!(
        with_next.insert(
            knives::ids::BookmarkRef::Local(knives::ids::BranchName::new(fixture.next)),
            created.clone(),
        ),
        None,
        "the successful cut creates a new dated name"
    );
    // Use the ordinary reaper's same-series/newest-name/remote rules.
    // Only names it actually reports forgetting may lose refs. Forgetting
    // removes all local tracking refs of that name, including jj's @git.
    let reaped: std::collections::BTreeSet<_> =
        knives::commands::release::superseded_dated_releases(
            &with_next,
            &entry.dated_scheme(),
            entry.publish_remote(),
        )
        .into_iter()
        .map(|(reference, _)| reference.branch().as_str().to_owned())
        .filter(|name| {
            out.lines().any(|line| {
                line.starts_with(&format!("demo: reaped {name} (refs forgotten everywhere"))
            })
        })
        .collect();
    let mut expected = before.clone();
    expected.retain(|reference, _| !reaped.contains(reference.branch().as_str()));
    let mut actual = knives::jj::Repo::open(&fixture.reader)
        .expect("after-cut named refs")
        .bookmark_tips()
        .expect("after-cut bookmarks");
    actual.retain(|reference, _| reference.branch().as_str() != fixture.next);
    assert_eq!(
        actual, expected,
        "only reported superseded dated names may be forgotten; every other ref stays unchanged"
    );
}

fn s13_assert_success(
    fixture: &SupersessionLab,
    superseded: &[CommitId],
    rejected_replacement: Option<&CommitId>,
) {
    let _loss_refusal = s13_assert_loss_refusal(fixture);
    let _raw_inputs = s14_raw_ledger(fixture);
    let before = entries(&fixture.home);
    let names = lab::visible_commits_and_bookmarks(&fixture.reader).1;
    let before_tips = knives::jj::Repo::open(&fixture.reader)
        .expect("before-cut named refs")
        .bookmark_tips()
        .expect("before-cut bookmarks");
    let output = supersession_release(
        (&fixture.lab, &fixture.home),
        &fixture.reader,
        false,
        &["cut", fixture.next, "--allow-loss", "reviewed exact alpha two loss"],
    );
    let out = both(&output);
    assert_eq!(output.status.code(), Some(0), "{out}");
    s13_assert_report(&out, fixture, superseded, rejected_replacement);
    let after = entries(&fixture.home);
    assert_eq!(&after[..before.len()], before.as_slice(), "{out}");
    assert_eq!(after.len(), before.len() + 1, "{out}");
    let event = after.last().expect("single native cut event");
    assert_eq!(event.kind, knives::ledger::Kind::Event);
    assert_eq!(event.subject.as_deref(), Some(fixture.next));
    assert_eq!(event.loss_references, [fixture.member.as_str()]);
    assert!(records_lost(event, &fixture.member) && !records_dropped(event, &fixture.member));
    assert!(event.parents.iter().any(|parent| parent.commit == fixture.replacement.as_str()));
    assert!(!event.parents.iter().any(|parent| parent.commit == fixture.member.as_str()));
    assert_eq!(
        after.iter().filter(|event| event.text.starts_with("withdrew ")).count(),
        before.iter().filter(|event| event.text.starts_with("withdrew ")).count(),
        "automatic references emit no withdrawals"
    );
    assert_eq!(
        event.evidence.iter().skip(1).map(String::as_str).collect::<Vec<_>>(),
        event.parents.iter().map(|parent| parent.commit.as_str()).collect::<Vec<_>>(),
        "the dated cut's exact evidence roles are its actual member parents"
    );
    let id = event.evidence.first().expect("cut identity");
    s13_assert_refs_after_reap(fixture, &before_tips, &CommitId::new(id), &out);
    let after_names = lab::visible_commits_and_bookmarks(&fixture.reader).1;
    assert_ne!(after_names, names, "successful cut must name its new commit");
    assert_eq!(
        knives::jj::Repo::open(&fixture.reader)
            .expect("recorded cut reader")
            .resolve_commit(fixture.next)
            .expect("new named cut"),
        CommitId::new(id)
    );
}

fn s13_assert_refusal(fixture: &SupersessionLab) {
    let _raw_inputs = s14_raw_ledger(fixture);
    let before = entries(&fixture.home);
    let names = lab::visible_commits_and_bookmarks(&fixture.reader).1;
    let output = supersession_release(
        (&fixture.lab, &fixture.home),
        &fixture.reader,
        false,
        &["cut", fixture.next, "--allow-loss", "cannot waive an unread reference"],
    );
    let out = both(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        fixture.writes.iter().any(|write| out.contains(write.short()))
            && (out.contains("does not hold") || out.contains("fetch ")),
        "{out}"
    );
    assert!(!out.to_ascii_lowercase().contains("supersed"), "{out}");
    assert_eq!(entries(&fixture.home), before, "{out}");
    assert_eq!(lab::visible_commits_and_bookmarks(&fixture.reader).1, names, "{out}");
}

fn s13_withdrawn_writes() {
    let fixture = s13_lab(3, false);
    let before = entries(&fixture.home).len();
    for write in &fixture.writes {
        s13_withdraw(&fixture, write);
    }
    let all = entries(&fixture.home);
    assert_eq!(all.len(), before + fixture.writes.len());
    for (event, write) in all[before..].iter().zip(&fixture.writes) {
        assert_eq!(event.evidence, [write.as_str(), fixture.published.as_str()]);
        assert_eq!(
            knives::release_model::withdrawn_write(event, fixture.release),
            Some(write.clone())
        );
    }
    let registry = s13_registry(&fixture);
    let baseline =
        knives::release_model::CompositionBaseline::read(&all, &registry.repos["demo"], None);
    assert_eq!(
        baseline.listing_write(&fixture.member).expect("held listing after withdrawals").commit,
        fixture.held
    );
    assert!(fixture.writes.iter().all(|write| !baseline.writes.iter()
        .any(|active| active.commit == *write)));
    s13_assert_success(&fixture, &[], None);
}

fn s13_duplicate_alias() {
    let fixture = s13_lab(3, false);
    let write = fixture.writes.last().expect("W3");
    let ledger = knives::ledger::Ledger::at(lab::ledger_path(fixture.home.path()));
    let mut event = supersession_event(&fixture.home, write);
    ledger.append(&event).expect("duplicate genuine native event");
    event.evidence[0] = write.short().to_owned();
    ledger.append(&event).expect("legacy short alias of the same native event");
    let all = entries(&fixture.home);
    assert!(all.iter().any(|entry| entry.evidence.first() == Some(&write.as_str().to_owned())));
    assert!(all.iter().any(|entry| entry.evidence.first() == Some(&write.short().to_owned())));
    let full: std::collections::BTreeSet<_> =
        knives::release_model::recorded_write_events(&all, fixture.release)
            .map(|(_, recorded)| recorded.commit)
            .filter(|id| id.as_str().len() == write.as_str().len()
                && id.as_str().starts_with(write.short()))
            .collect();
    assert_eq!(full, std::collections::BTreeSet::from([write.clone()]));
    s13_assert_success(&fixture, &fixture.writes, None);
}

fn s13_variant(id: &str) {
    match id {
        "chain-1" | "chain-2" | "chain-3" => {
            let length = match id {
                "chain-1" => 1,
                "chain-2" => 2,
                _ => 3,
            };
            let fixture = s13_lab(length, false);
            assert_eq!(fixture.writes.len(), length);
            s13_assert_success(&fixture, &fixture.writes, None);
        }
        "P-before-W" => s13_assert_refusal(&s13_lab(2, true)),
        "P-withdrawn" => {
            let fixture = s13_lab(3, false);
            s13_withdraw(&fixture, &fixture.published);
            let all = entries(&fixture.home);
            assert!(knives::release_model::Withdrawn::read(&all)
                .withdraws(fixture.release, &fixture.published));
            assert!(!knives::release_model::recorded_write_events(&all, fixture.release)
                .any(|(_, write)| write.commit == fixture.published));
            s13_assert_refusal(&fixture);
        }
        "W-withdrawn" => s13_withdrawn_writes(),
        "duplicate-alias" => s13_duplicate_alias(),
        "s13-two-eligible-replacements" => {
            let (fixture, old) = s13_two_replacements();
            s13_assert_success(&fixture, &fixture.writes, Some(&old));
        }
        _ => panic!("unknown S13 manifest variant: {id}"),
    }
}

fn s13_run_variants(scenario: &str, ids: &[&str], run: fn(&str)) {
    let mut failures = Vec::new();
    for id in ids {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(id))) {
            Ok(()) => println!("PASS {scenario} {id}"),
            Err(error) => {
                let message = error
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| error.downcast_ref::<&str>().copied())
                    .unwrap_or("native variant panicked without a string");
                failures.push(format!("{id}: {message}"));
            }
        }
    }
    assert_eq!(failures, [] as [String; 0], "{scenario} native failures");
}

#[test]
fn same_name_supersession_s13_chain_and_order_boundaries() {
    s13_run_variants(
        "S13",
        &[
            "chain-1",
            "chain-2",
            "chain-3",
            "P-before-W",
            "P-withdrawn",
            "W-withdrawn",
            "duplicate-alias",
            "s13-two-eligible-replacements",
        ],
        s13_variant,
    );
}

fn s14_note_path(fixture: &SupersessionLab, commit: &CommitId) -> std::path::PathBuf {
    knives::ledger::Ledger::at(lab::ledger_path(fixture.home.path()))
        .entry_reads()
        .expect("native ledger paths")
        .into_iter()
        .find_map(|(path, entry)| {
            let entry = entry.expect("native entry");
            (entry.kind == knives::ledger::Kind::Note
                && entry.subject.as_deref() == Some(fixture.release)
                && entry.text.starts_with("record: published")
                && entry.evidence == [commit.as_str()])
                .then_some(path)
        })
        .expect("publication note for exact native P")
}

fn s14_raw_ledger(fixture: &SupersessionLab) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut files: Vec<_> = std::fs::read_dir(lab::ledger_path(fixture.home.path()))
        .expect("list test-owned ledger")
        .map(|entry| entry.expect("ledger directory entry").path())
        .filter(|path| path.is_file())
        .map(|path| {
            let bytes = std::fs::read(&path).expect("capture raw ledger input");
            println!("S13/S14 ledger {}:\n{}", path.display(), String::from_utf8_lossy(&bytes));
            (path, bytes)
        })
        .collect();
    files.sort_by(|left, right| left.0.cmp(&right.0));
    files
}

/// Replace a test-owned path, keeping its exact original bytes or directory
/// beside it. Restoration also runs during a caught variant panic.
struct S14FilesystemFault {
    path: std::path::PathBuf,
    saved: std::path::PathBuf,
    directory: bool,
}

impl S14FilesystemFault {
    fn s14_install(path: std::path::PathBuf, directory: bool) -> Self {
        let saved = path.with_file_name(format!(
            "{}.s14-original",
            path.file_name().expect("fault path name").to_string_lossy()
        ));
        assert!(!saved.exists());
        std::fs::rename(&path, &saved).expect("save native fixture state");
        if directory {
            std::fs::create_dir(&path).expect("empty fixture object store");
        } else {
            std::fs::write(&path, "S14 deliberately unreadable native state\n")
                .expect("replace test-owned path with invalid native input");
        }
        Self { path, saved, directory }
    }
}

impl Drop for S14FilesystemFault {
    fn drop(&mut self) {
        if self.directory {
            std::fs::remove_dir(&self.path).expect("remove empty replacement object store");
        } else {
            std::fs::remove_file(&self.path).expect("remove invalid fixture input");
        }
        std::fs::rename(&self.saved, &self.path).expect("restore exact native fixture state");
    }
}

fn s14_objects(fixture: &SupersessionLab) -> std::path::PathBuf {
    let result = supersession_tool(&fixture.reader, "git", &["rev-parse", "--git-path", "objects"]);
    assert!(result.status.success(), "{}", both(&result));
    let path = std::path::PathBuf::from(String::from_utf8(result.stdout).expect("object path").trim());
    if path.is_absolute() { path } else { fixture.reader.join(path) }
}

fn s14_cut(fixture: &SupersessionLab) -> std::process::Output {
    supersession_release(
        (&fixture.lab, &fixture.home),
        &fixture.reader,
        false,
        &["cut", fixture.next, "--allow-loss", "a read error grants no loss waiver"],
    )
}

fn s14_assert_unchanged(
    fixture: &SupersessionLab,
    before: &[knives::ledger::Entry],
    names: &str,
    output: &std::process::Output,
) {
    let out = both(output);
    assert!(!output.status.success(), "{out}");
    assert_eq!(entries(&fixture.home), before, "{out}");
    assert_eq!(lab::visible_commits_and_bookmarks(&fixture.reader).1, names, "{out}");
}

fn s14_ledger_failure(id: &str) {
    let fixture = s13_lab(3, false);
    let before = entries(&fixture.home);
    let names = lab::visible_commits_and_bookmarks(&fixture.reader).1;
    let path = if id == "corrupt-ledger" {
        s14_note_path(&fixture, &fixture.published)
    } else {
        lab::ledger_path(fixture.home.path())
    };
    let fault = S14FilesystemFault::s14_install(path.clone(), false);
    let error = knives::ledger::Ledger::at(lab::ledger_path(fixture.home.path()))
        .read()
        .expect_err("the real ledger read must fail");
    println!("S14 native ledger cause: {error}");
    let raw = (id == "corrupt-ledger").then(|| s14_raw_ledger(&fixture));
    let output = s14_cut(&fixture);
    let out = both(&output);
    assert!(out.contains(&path.display().to_string()), "{out}");
    if id == "corrupt-ledger" {
        assert!(out.contains("not a ledger entry") || out.contains("frontmatter"), "{out}");
        assert_eq!(s14_raw_ledger(&fixture), raw.expect("captured corrupt ledger"));
    } else {
        assert!(out.to_ascii_lowercase().contains("not a directory"), "{out}");
        assert!(path.is_file());
    }
    drop(fault);
    s14_assert_unchanged(&fixture, &before, &names, &output);
}

fn s14_known_object_failure() {
    let fixture = s13_lab(3, false);
    let before = entries(&fixture.home);
    let raw = s14_raw_ledger(&fixture);
    let names = lab::visible_commits_and_bookmarks(&fixture.reader).1;
    let fault = S14FilesystemFault::s14_install(s14_objects(&fixture), true);
    let opened = knives::jj::Repo::open(&fixture.reader).expect("index and native view remain readable");
    let error = opened
        .held_commit(fixture.published.as_str())
        .expect_err("a known indexed object's store read fails, not absence");
    assert!(matches!(error, knives::jj::JjError::Read { .. }), "{error}");
    println!("S14 native known-object cause: {error}");
    drop(opened);
    let output = s14_cut(&fixture);
    assert!(both(&output).to_ascii_lowercase().contains("object"), "{}", both(&output));
    assert_eq!(s14_raw_ledger(&fixture), raw);
    drop(fault);
    s14_assert_unchanged(&fixture, &before, &names, &output);
}

fn s14_native_tag_view_failure() {
    let fixture = s13_lab(3, false);
    fixture.lab.jj_at(
        &fixture.reader,
        ["tag", "set", "s14-native-publication", "-r", fixture.published.as_str()],
    );
    let opened = knives::jj::Repo::open(&fixture.reader).expect("read native tag before fault");
    assert_eq!(
        opened.tags_on(&fixture.published).expect("native tag"),
        ["s14-native-publication"]
    );
    drop(opened);
    let before = entries(&fixture.home);
    let raw = s14_raw_ledger(&fixture);
    let names = lab::visible_commits_and_bookmarks(&fixture.reader).1;
    // Tags are in the native view. There is no fallible per-tag I/O after
    // loading it: this deliberately tests that view's ingestion, not an
    // imaginary failure in tags_on's in-memory iterator.
    let fault = S14FilesystemFault::s14_install(fixture.reader.join(".jj/repo/op_store/views"), false);
    let error = knives::jj::Repo::open(&fixture.reader).expect_err("native tag view cannot be read");
    println!("S14 native tag-containing view cause: {error}");
    let output = s14_cut(&fixture);
    let out = both(&output);
    assert!(out.to_ascii_lowercase().contains("view"), "{out}");
    assert!(!out.to_ascii_lowercase().contains("supersed"), "{out}");
    assert_eq!(s14_raw_ledger(&fixture), raw);
    drop(fault);
    s14_assert_unchanged(&fixture, &before, &names, &output);
}

/// Create a real, held remote target separate from P. Its new loose object
/// can fail independently while P's object, tag and note remain readable.
fn s14_publish_target(fixture: &SupersessionLab) -> (CommitId, std::path::PathBuf) {
    fixture.lab.jj_at(
        &fixture.reader,
        ["new", "-r", "main@origin", "-m", "native publish-state target"],
    );
    std::fs::write(fixture.reader.join("s14-target.txt"), "native publish target\n")
        .expect("write native remote-target commit");
    fixture.lab.jj_at(
        &fixture.reader,
        ["bookmark", "create", "s14/proof-target", "-r", "@"],
    );
    fixture.lab.jj_at(&fixture.reader, ["new", "-r", "main@origin"]);
    let opened = knives::jj::Repo::open(&fixture.reader).expect("new native publish target");
    let target = opened.resolve_commit("s14/proof-target").expect("target commit");
    drop(opened);
    let destination = format!("{}:refs/heads/{}", target.as_str(), fixture.release);
    let push = supersession_tool(&fixture.reader, "git", &["push", "origin", &destination]);
    assert!(push.status.success(), "{}", both(&push));
    fixture.lab.jj_at(&fixture.reader, ["git", "fetch", "--remote", "origin"]);
    let opened = knives::jj::Repo::open(&fixture.reader).expect("native fetched publish target");
    assert_eq!(
        opened.resolve_commit(&format!("{}@origin", fixture.release)).expect("exact-name ref"),
        target
    );
    assert_eq!(opened.resolve_commit(fixture.release).expect("unchanged local R"), fixture.published);
    assert_eq!(opened.held_commit(target.as_str()).expect("held target"), Some(target.clone()));
    assert!(
        !knives::commands::release::publish_remote_holds(&opened, &fixture.published, Some(&target))
            .expect("independent target does not publish P")
    );
    let object = s14_objects(fixture).join(&target.as_str()[..2]).join(&target.as_str()[2..]);
    assert!(object.is_file(), "new jj commit must have a loose native Git object: {}", object.display());
    (target, object)
}

fn s14_publish_read_failure() {
    let fixture = s13_lab(3, false);
    let (target, object) = s14_publish_target(&fixture);
    let before = entries(&fixture.home);
    let raw = s14_raw_ledger(&fixture);
    let names = lab::visible_commits_and_bookmarks(&fixture.reader).1;
    let fault = S14FilesystemFault::s14_install(object, false);
    let opened = knives::jj::Repo::open(&fixture.reader).expect("readable native view and P");
    assert_eq!(
        opened.held_commit(fixture.published.as_str()).expect("P object stays held"),
        Some(fixture.published.clone())
    );
    assert!(opened.held_commit(target.as_str()).is_err());
    assert!(opened.resolve_commit(&format!("{}@origin", fixture.release)).is_err());
    assert!(
        knives::commands::release::PublishedNotes::read(&before, fixture.release)
            .note_publishes(&fixture.published)
    );
    drop(opened);
    let output = s14_cut(&fixture);
    let out = both(&output);
    assert!(
        out.to_ascii_lowercase().contains("object") || out.to_ascii_lowercase().contains("store"),
        "{out}"
    );
    assert!(!out.contains("this repository does not hold that commit"), "failed read is not absence: {out}");
    assert_eq!(s14_raw_ledger(&fixture), raw);
    drop(fault);
    s14_assert_unchanged(&fixture, &before, &names, &output);
}

fn s14_make_invalid_identity(fixture: &SupersessionLab, invalid: &str) {
    let write = fixture.writes.last().expect("native absent listing");
    if invalid == "ambiguous" {
        let ledger = knives::ledger::Ledger::at(lab::ledger_path(fixture.home.path()));
        let mut other = supersession_event(&fixture.home, write);
        let suffix = if write.as_str().ends_with('0') { '1' } else { '0' };
        other.evidence[0] = format!("{}{suffix}", &write.as_str()[..write.as_str().len() - 1]);
        ledger.append(&other).expect("conflicting full identity in test-owned legacy event");
        let mut alias = supersession_event(&fixture.home, write);
        alias.evidence[0] = write.short().to_owned();
        let path = ledger.append(&alias).expect("ambiguous short identity");
        // Keep the native timestamp; sort the ambiguous alias after both
        // full IDs at that instant so it is the actual selected listing.
        let filename = path.file_name().expect("encoded entry name").to_string_lossy();
        let (timestamp, _) = filename.rsplit_once('-').expect("native ledger suffix");
        let newest = path.with_file_name(format!("{timestamp}-ffff.md"));
        if newest != path {
            assert!(!newest.exists(), "private fixture suffix must be unused");
            std::fs::rename(path, newest).expect("order ambiguous alias after both full IDs");
        }
    } else {
        change_evidence_event(&fixture.home, write, |event| {
            event.evidence[0] = invalid.to_owned();
        });
    }
}

fn s14_invalid_identity() {
    for invalid in ["", "not-a-commit", "ambiguous"] {
        let fixture = s13_lab(3, false);
        let write = fixture.writes.last().expect("native absent listing");
        s14_make_invalid_identity(&fixture, invalid);
        let all = entries(&fixture.home);
        let registry = s13_registry(&fixture);
        let baseline =
            knives::release_model::CompositionBaseline::read(&all, &registry.repos["demo"], None);
        let listing = baseline.listing_write(&fixture.member).expect("invalid listing is not erased");
        if invalid == "ambiguous" {
            assert_eq!(listing.commit.as_str(), write.short());
            let full: std::collections::BTreeSet<_> = baseline.writes.iter()
                .filter(|entry| entry.commit.as_str().len() == write.as_str().len()
                    && entry.commit.as_str().starts_with(write.short()))
                .map(|entry| &entry.commit)
                .collect();
            assert_eq!(full.len(), 2, "two distinct full IDs match the actual selected short W");
        } else {
            assert_eq!(listing.commit.as_str(), invalid);
        }
        let raw = s14_raw_ledger(&fixture);
        let names = lab::visible_commits_and_bookmarks(&fixture.reader).1;
        let output = s14_cut(&fixture);
        let out = both(&output);
        assert!(
            if invalid == "ambiguous" {
                out.to_ascii_lowercase().contains("ambiguous")
                    || out.to_ascii_lowercase().contains("identity")
            } else {
                out.to_ascii_lowercase().contains("hex")
                    || out.to_ascii_lowercase().contains("identity")
                    || out.to_ascii_lowercase().contains("invalid")
                    || out.to_ascii_lowercase().contains("malformed")
            },
            "{invalid:?}: invalid identity must fail as identity, not ordinary absence: {out}"
        );
        assert!(!out.contains("this repository does not hold that commit"), "{invalid:?}: {out}");
        assert!(!out.to_ascii_lowercase().contains("supersed"), "{invalid:?}: {out}");
        assert_eq!(s14_raw_ledger(&fixture), raw);
        s14_assert_unchanged(&fixture, &all, &names, &output);
    }
}

fn s14_retention_refs(fixture: &SupersessionLab) -> std::collections::BTreeSet<String> {
    lab::git_output(
        &fixture.lab.temp_origin(),
        ["for-each-ref", "--format=%(refname) %(objectname)", "refs/knives/"],
    )
    .lines()
    .map(str::to_owned)
    .collect()
}

fn s14_assert_unrecorded_push(
    fixture: &SupersessionLab,
    before: &std::collections::BTreeSet<String>,
    out: &str,
) {
    let after = s14_retention_refs(fixture);
    let added: Vec<_> = after.difference(before).collect();
    assert_eq!(added.len(), 1, "first pass must reach the real retention push: {out}");
    let (reference, commit) = added[0].split_once(' ').expect("native retention ref and object");
    assert!(reference.starts_with("refs/knives/cuts/"), "{reference}");
    assert!(reference.ends_with(commit), "{reference}");
    assert!(out.contains(reference), "{out}");
    assert!(out.contains("no event records") && out.contains("moved no bookmark")
        && out.contains("appended no event"), "{out}");
    assert!(!entries(&fixture.home).iter().any(|event| {
        event.kind.is_event() && event.evidence.first().is_some_and(|id| id == commit)
    }), "pushed write must be unrecorded");
}

fn s14_shell_path(path: &std::path::Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

fn s14_proof_change_hook(
    fixture: &SupersessionLab,
    marker: &std::path::Path,
    id: &str,
) -> String {
    if id == "confirm-P-proof-removed" {
        fixture.lab.jj_at(
            &fixture.reader,
            ["tag", "set", "s14-sole-P-proof", "-r", fixture.published.as_str()],
        );
        std::fs::remove_file(s14_note_path(fixture, &fixture.published))
            .expect("sole proof for this variant is the real native local tag");
        let opened = knives::jj::Repo::open(&fixture.reader).expect("sole native tag proof");
        assert_eq!(opened.tags_on(&fixture.published).expect("P's only tag"), ["s14-sole-P-proof"]);
        assert!(!knives::commands::release::PublishedNotes::read(&entries(&fixture.home), fixture.release)
            .note_publishes(&fixture.published));
        lab::jj_once_from_hook(&fixture.reader, marker, "tag delete s14-sole-P-proof")
    } else {
        // Only the real CLI writes this independent publication note. W
        // remains absent: a note is evidence, never an imported object.
        format!(
            "touch {marker}; (unset GIT_DIR GIT_QUARANTINE_PATH GIT_OBJECT_DIRECTORY \
             GIT_ALTERNATE_OBJECT_DIRECTORIES; cd {reader} && {binary} --text notch \
             {release} --repo demo -m 'record: published W during retention push' \
             --evidence {write}) || exit 1",
            marker = s14_shell_path(marker),
            reader = s14_shell_path(&fixture.reader),
            binary = s14_shell_path(&lab::knives_binary()),
            release = fixture.release,
            write = fixture.writes.last().expect("W3").as_str(),
        )
    }
}

fn s14_confirm_note_change(id: &str) {
    let fixture = s13_lab(3, false);
    let marker = fixture.lab.temp_path().join("s14-confirmation-hook");
    let body = s14_proof_change_hook(&fixture, &marker, id);
    let mut expected = entries(&fixture.home);
    let _hook = lab::take_knives_refs_after(&fixture.lab.temp_origin(), &body);
    let names = lab::visible_commits_and_bookmarks(&fixture.reader).1;
    let retained = s14_retention_refs(&fixture);
    let output = s14_cut(&fixture);
    let out = both(&output);
    assert!(marker.is_file(), "valid first pass must reach pre-receive hook: {out}");
    if id == "confirm-W-published" {
        let all = entries(&fixture.home);
        let added: Vec<_> = all.iter().filter(|entry| !expected.contains(entry)).collect();
        assert_eq!(added.len(), 1, "{out}");
        assert_eq!(added[0].kind, knives::ledger::Kind::Note);
        assert_eq!(added[0].evidence, [fixture.writes.last().expect("W3").as_str()]);
        assert!(knives::commands::release::PublishedNotes::read(&all, fixture.release)
            .note_publishes(fixture.writes.last().expect("W3")));
        expected.push(added[0].clone());
        expected.sort_by(|left, right| left.ts.cmp(&right.ts));
        assert_eq!(
            knives::jj::Repo::open(&fixture.reader).expect("reader after note")
                .held_commit(fixture.writes.last().expect("W3").as_str()).expect("absent W"),
            None
        );
    } else {
        assert!(!knives::commands::release::PublishedNotes::read(&entries(&fixture.home), fixture.release)
            .note_publishes(&fixture.published));
        assert_eq!(
            knives::jj::Repo::open(&fixture.reader).expect("reader after proof removal")
                .tags_on(&fixture.published).expect("native tag state after hook"),
            [] as [String; 0]
        );
    }
    s14_assert_unchanged(&fixture, &expected, &names, &output);
    assert!(out.contains("the fork changed while"), "{out}");
    s14_assert_unrecorded_push(&fixture, &retained, &out);
}

fn s14_assert_required_read_fault(fixture: &SupersessionLab, target: &CommitId) {
    let opened = knives::jj::Repo::open(&fixture.reader).expect("native view remains readable");
    assert_eq!(
        opened.held_commit(fixture.published.as_str()).expect("P still held"),
        Some(fixture.published.clone())
    );
    assert_eq!(
        opened.tags_on(&fixture.published).expect("P's positive tag"),
        ["s14-second-positive-proof"]
    );
    assert!(
        knives::commands::release::PublishedNotes::read(&entries(&fixture.home), fixture.release)
            .note_publishes(&fixture.published)
    );
    assert!(
        opened.held_commit(target.as_str()).is_err(),
        "required publish object must really fail"
    );
}

fn s14_confirm_required_read_failure() {
    let fixture = s13_lab(3, false);
    let (target, object) = s14_publish_target(&fixture);
    fixture.lab.jj_at(
        &fixture.reader,
        ["tag", "set", "s14-second-positive-proof", "-r", fixture.published.as_str()],
    );
    let before = entries(&fixture.home);
    let raw = s14_raw_ledger(&fixture);
    let names = lab::visible_commits_and_bookmarks(&fixture.reader).1;
    let retained = s14_retention_refs(&fixture);
    let saved = object.with_extension("s14-original");
    let marker = fixture.lab.temp_path().join("s14-required-read-failed");
    let _hook = lab::take_knives_refs_after(
        &fixture.lab.temp_origin(),
        &format!(
            "touch {}; mv -- {} {}; printf 'S14 corrupt required publish object\\n' > {}",
            s14_shell_path(&marker), s14_shell_path(&object),
            s14_shell_path(&saved), s14_shell_path(&object),
        ),
    );
    let output = s14_cut(&fixture);
    let out = both(&output);
    assert!(marker.is_file(), "valid first pass must reach its retention push: {out}");
    s14_assert_required_read_fault(&fixture, &target);
    std::fs::remove_file(&object).expect("remove corrupted target object");
    std::fs::rename(&saved, &object).expect("restore native target object");
    s14_assert_unchanged(&fixture, &before, &names, &output);
    assert_eq!(s14_raw_ledger(&fixture), raw);
    assert!(out.contains("stopped on an error after") && !out.contains("the fork changed while"),
        "a read error is not a changed answer: {out}");
    assert!(out.to_ascii_lowercase().contains("object") || out.to_ascii_lowercase().contains("store"),
        "{out}");
    s14_assert_unrecorded_push(&fixture, &retained, &out);
}

fn s14_assert_fallback_inputs(fixture: &SupersessionLab, old: &CommitId) {
    let opened = knives::jj::Repo::open(&fixture.reader).expect("unchanged fallback objects");
    for replacement in [old, &fixture.published] {
        assert_eq!(
            opened.held_commit(replacement.as_str()).expect("held P"),
            Some(replacement.clone())
        );
        let event = supersession_event(&fixture.home, replacement);
        assert!(!event.evidence.iter().any(|id| id == fixture.member.as_str()));
        assert_eq!(event.loss_references, [] as [String; 0]);
    }
    assert_supersession_alpha_loss(&opened, &fixture.member, &fixture.replacement);
    let all = entries(&fixture.home);
    let registry = s13_registry(fixture);
    let baseline =
        knives::release_model::CompositionBaseline::read(&all, &registry.repos["demo"], None);
    assert_eq!(
        baseline.listing_write(&fixture.member).expect("same W").commit,
        *fixture.writes.last().expect("W3")
    );
    assert_eq!(
        baseline.listing_write_before(&fixture.member, &fixture.writes[0])
            .expect("same effective older H").commit,
        fixture.held
    );
}

fn s14_confirm_replacement_changes() {
    let (fixture, old) = s13_two_replacements();
    let first = s13_assert_loss_refusal(&fixture);
    assert_supersession_evidence(&first, &fixture);
    let note = s14_note_path(&fixture, &fixture.published);
    let mut expected = entries(&fixture.home);
    expected.retain(|entry| !(entry.kind == knives::ledger::Kind::Note
        && entry.subject.as_deref() == Some(fixture.release)
        && entry.evidence == [fixture.published.as_str()]));
    let marker = fixture.lab.temp_path().join("s14-newest-proof-removed");
    // As in the existing correction race, this real publish-remote
    // pre-receive hook changes input only while the fork lock is released.
    let _hook = lab::take_knives_refs_after(
        &fixture.lab.temp_origin(),
        &format!("touch {}; rm -- {}", s14_shell_path(&marker), s14_shell_path(&note)),
    );
    s14_assert_fallback_inputs(&fixture, &old);
    let names = lab::visible_commits_and_bookmarks(&fixture.reader).1;
    let retained = s14_retention_refs(&fixture);
    let output = s14_cut(&fixture);
    let out = both(&output);
    assert!(marker.is_file(), "first pass must reach its real retention push: {out}");
    let all = entries(&fixture.home);
    let notes = knives::commands::release::PublishedNotes::read(&all, fixture.release);
    assert!(notes.note_publishes(&old), "P_old's independent proof stays positive");
    assert!(!notes.note_publishes(&fixture.published));
    s14_assert_fallback_inputs(&fixture, &old);
    for write in &fixture.writes {
        assert!(out.lines().any(|line| line.to_ascii_lowercase().contains("supersed")
            && line.contains(write.short()) && line.contains(fixture.release)
            && line.contains(old.short()) && !line.contains(fixture.published.short())),
            "confirmation must still qualify through P_old: {out}");
    }
    s14_assert_unchanged(&fixture, &expected, &names, &output);
    assert!(out.contains("the fork changed while"), "{out}");
    assert!(out.to_ascii_lowercase().contains("supersession"),
        "only the selected supersession fact changes, not H, losses or proposed event: {out}");
    for unchanged in [
        "the write's parents changed",
        "the write's tree changed",
        "the write's message changed",
        "the cut event changed",
    ] {
        assert!(!out.contains(unchanged), "only supersession evidence changes: {out}");
    }
    s14_assert_unrecorded_push(&fixture, &retained, &out);
}

fn s14_variant(id: &str) {
    match id {
        "corrupt-ledger" | "unreadable-ledger" => s14_ledger_failure(id),
        "known-object-store-failure" => s14_known_object_failure(),
        "tag-read-failure" => s14_native_tag_view_failure(),
        "publish-read-failure" => s14_publish_read_failure(),
        "invalid-recorded-identity" => s14_invalid_identity(),
        "confirm-P-proof-removed" | "confirm-W-published" => s14_confirm_note_change(id),
        "confirm-read-fails-with-proof" => s14_confirm_required_read_failure(),
        "s14-second-pass-replacement-changes" => s14_confirm_replacement_changes(),
        _ => panic!("unknown S14 manifest variant: {id}"),
    }
}

#[test]
fn same_name_supersession_s14_operational_failures() {
    s13_run_variants(
        "S14",
        &[
            "corrupt-ledger",
            "unreadable-ledger",
            "known-object-store-failure",
            "tag-read-failure",
            "publish-read-failure",
            "invalid-recorded-identity",
            "confirm-P-proof-removed",
            "confirm-W-published",
            "confirm-read-fails-with-proof",
            "s14-second-pass-replacement-changes",
        ],
        s14_variant,
    );
}

// ---- BET-2661 S6 S7 S8 S9 ----

fn s06_variants(scenario: &str, variants: &[&str], run: fn(&str)) {
    let mut failures = Vec::new();
    for &variant in variants {
        match std::panic::catch_unwind(|| run(variant)) {
            Ok(()) => println!("PASS {scenario} {variant}"),
            Err(error) => {
                let message = error
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| error.downcast_ref::<&str>().copied())
                    .unwrap_or("native variant panicked without a string");
                failures.push(format!("{variant}: {message}"));
            }
        }
    }
    assert_eq!(
        failures,
        [] as [String; 0],
        "{scenario} native failures:\n{}",
        failures.join("\n")
    );
}

fn s06_note(
    (lab, home): (&Lab, &tempfile::TempDir),
    directory: &std::path::Path,
    (repo, release): (&str, &str),
    evidence: Option<&str>,
) {
    let mut args = vec![
        "--text",
        "notch",
        release,
        "--repo",
        repo,
        "-m",
        "record: published native publication-boundary fixture",
    ];
    if let Some(evidence) = evidence {
        args.extend(["--evidence", evidence]);
    }
    let output = lab::knives_command(directory, home.path(), lab.temp_path(), &args)
        .output()
        .expect("write publication note through the real CLI");
    supersession_output(&args, &output);
    assert!(output.status.success(), "native note: {}", both(&output));
}

fn s06_ledger_bytes(home: &tempfile::TempDir) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut files: Vec<_> = knives::ledger::Ledger::at(lab::ledger_path(home.path()))
        .entry_reads()
        .expect("read native ledger paths")
        .into_iter()
        .map(|(path, entry)| {
            entry.expect("read ordinary encoded ledger entry");
            let bytes = std::fs::read(&path).expect("read encoded ledger bytes");
            println!("ledger {}:\n{}", path.display(), String::from_utf8_lossy(&bytes));
            (path, bytes)
        })
        .collect();
    files.sort_by(|left, right| left.0.cmp(&right.0));
    files
}

struct S06Snapshot {
    entries: Vec<knives::ledger::Entry>,
    bytes: Vec<(std::path::PathBuf, Vec<u8>)>,
    names: String,
}

fn s06_snapshot(home: &tempfile::TempDir, directory: &std::path::Path) -> S06Snapshot {
    S06Snapshot {
        entries: entries(home),
        bytes: s06_ledger_bytes(home),
        names: lab::visible_commits_and_bookmarks(directory).1,
    }
}

fn s06_unchanged(
    snapshot: &S06Snapshot,
    (home, directory): (&tempfile::TempDir, &std::path::Path),
    release: &str,
    writes: &[CommitId],
) {
    let after = entries(home);
    assert_eq!(after, snapshot.entries, "refusal appended an event");
    assert_eq!(s06_ledger_bytes(home), snapshot.bytes, "ledger bytes changed");
    assert_eq!(
        lab::visible_commits_and_bookmarks(directory).1,
        snapshot.names,
        "refusal moved a named ref"
    );
    let withdrawn = knives::release_model::Withdrawn::read(&after);
    for write in writes {
        assert!(!withdrawn.withdraws(release, write), "withdrew {release} {write}");
    }
}

fn s06_entry(fixture: &SupersessionLab) -> knives::config::RepoEntry {
    let registry: knives::config::Registry = toml::from_str(
        &std::fs::read_to_string(fixture.home.path().join("repos.toml")).expect("native registry"),
    )
    .expect("parse native registry");
    let entry = registry.repos["demo"].clone();
    if fixture.series {
        entry.for_series("same-name").expect("same-name series")
    } else {
        entry
    }
}

fn s06_assert_listing(fixture: &SupersessionLab) {
    let opened = knives::jj::Repo::open(&fixture.reader).expect("native publication reader");
    let all = entries(&fixture.home);
    let entry = s06_entry(fixture);
    let baseline = knives::release_model::CompositionBaseline::read(&all, &entry, None);
    let listing = baseline.listing_write(&fixture.member).expect("W lists M");
    assert_eq!(
        listing.commit,
        *fixture.writes.last().expect("absent newest listing")
    );
    assert_eq!(listing.name, fixture.release);
    assert!(baseline.stand_in(&opened, listing).expect("stand-in").is_none());
    for write in &fixture.writes {
        assert_eq!(opened.held_commit(write.as_str()).expect("W index"), None);
    }
    for commit in [&fixture.published, &fixture.held, &fixture.member] {
        assert_eq!(
            opened.held_commit(commit.as_str()).expect("held fixture object"),
            Some(commit.clone())
        );
    }
    assert_eq!(
        baseline.newest_write.as_ref().expect("held newest P").commit,
        fixture.published
    );
    assert_ne!(listing.commit, fixture.published);
    assert_supersession_alpha_loss(&opened, &fixture.member, &fixture.published);
}

fn s06_refuse_unread(fixture: &SupersessionLab) -> String {
    s06_assert_listing(fixture);
    let before = s06_snapshot(&fixture.home, &fixture.reader);
    let output = supersession_release(
        (&fixture.lab, &fixture.home),
        &fixture.reader,
        fixture.series,
        &[
            "cut",
            fixture.next,
            "--allow-loss",
            "a reason cannot waive unread publication evidence",
        ],
    );
    let out = both(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    for identity in [
        fixture.release,
        fixture.member.short(),
        fixture.writes.last().expect("W").short(),
    ] {
        assert!(out.contains(identity), "missing {identity}: {out}");
    }
    assert!(
        out.contains("this repository does not hold that commit")
            || (out.contains("published") && out.contains("refus")),
        "must refuse the real unread or independently published W: {out}"
    );
    assert!(
        out.contains("fetch") || out.contains("published"),
        "must name W's actual cause and remedy: {out}"
    );
    assert!(!out.to_ascii_lowercase().contains("supersed"), "{out}");
    s06_unchanged(
        &before,
        (&fixture.home, &fixture.reader),
        fixture.release,
        &fixture.writes,
    );
    out
}

fn s06_unpublished_variant(variant: &str) {
    let fixture = supersession_lab(false, SupersessionPublication::None, false);
    let evidence = match variant {
        "unpublished" | "empty-note" => None,
        "note-6" => Some(&fixture.published.as_str()[..6]),
        "malformed-note" => Some("not-a-hex-commit"),
        _ => panic!("unknown S6 variant"),
    };
    if variant != "unpublished" {
        // An empty evidence vector is a native note with no --evidence.
        // The CLI deliberately refuses a blank --evidence argument.
        s06_note(
            (&fixture.lab, &fixture.home),
            &fixture.reader,
            ("demo", fixture.release),
            evidence,
        );
        let all = entries(&fixture.home);
        let note = all.last().expect("real publication note");
        assert_eq!(note.kind, knives::ledger::Kind::Note);
        assert_eq!(note.subject.as_deref(), Some(fixture.release));
        assert_eq!(
            note.evidence,
            evidence.into_iter().map(str::to_owned).collect::<Vec<_>>()
        );
    }
    let all = entries(&fixture.home);
    let notes = knives::commands::release::PublishedNotes::read(&all, fixture.release);
    let opened = knives::jj::Repo::open(&fixture.reader).expect("unpublished reader");
    assert!(!notes.note_publishes(&fixture.published));
    assert!(
        !notes
            .tag_or_note_publishes(&opened, &fixture.published)
            .expect("read native P proofs")
    );
    assert_eq!(
        opened
            .bookmark_tips()
            .expect("native bookmark targets")
            .get(&knives::ids::BookmarkRef::Remote {
                branch: knives::ids::BranchName::new(fixture.release),
                remote: knives::ids::RemoteName::new("origin"),
            }),
        None
    );
    let out = s06_refuse_unread(&fixture);
    assert!(out.contains("this repository does not hold that commit"), "{out}");
    assert!(out.contains("fetch"), "{out}");
}

#[test]
fn same_name_supersession_s06_unpublished_replacement_refuses() {
    s06_variants(
        "S6",
        &["unpublished", "empty-note", "note-6", "malformed-note"],
        s06_unpublished_variant,
    );
}

fn s07_other_name(fixture: &SupersessionLab) {
    // P is already held and recorded later than W on R. Its sole positive
    // publication proof is a real note on the later-spelled R2. No R2
    // bookmark redirects the measured command away from R's unread W.
    let other = "release/same-name/2026-08-07";
    s06_note(
        (&fixture.lab, &fixture.home),
        &fixture.reader,
        ("demo", other),
        Some(fixture.published.as_str()),
    );
    let all = entries(&fixture.home);
    let opened = knives::jj::Repo::open(&fixture.reader).expect("other-name note reader");
    let entry = s06_entry(fixture);
    let scheme = entry.release_scheme();
    assert!(scheme.cut_key(other) > scheme.cut_key(fixture.release));
    let baseline = knives::release_model::CompositionBaseline::read(&all, &entry, None);
    let position = |commit: &CommitId| {
        baseline
            .writes
            .iter()
            .position(|write| write.commit == *commit)
            .expect("active recorded write on exact R")
    };
    for write in &fixture.writes {
        assert!(position(&fixture.published) < position(write));
    }
    assert!(
        knives::commands::release::PublishedNotes::read(&all, other)
            .note_publishes(&fixture.published)
    );
    let exact = knives::commands::release::PublishedNotes::read(&all, fixture.release);
    assert!(!exact.note_publishes(&fixture.published));
    assert_eq!(
        knives::release_model::recorded_write_events(&all, other).count(),
        0,
        "R2 supplies only publication evidence, never the composition in hand"
    );
    assert_eq!(
        opened.tips_of(other),
        [] as [(knives::ids::BookmarkRef, CommitId); 0],
        "R2 must not redirect the CLI"
    );
    assert!(
        opened.resolve_commit(&format!("{}@origin", fixture.release)).is_err(),
        "there is no exact-R publish ref"
    );
    assert_eq!(
        opened.tags_on(&fixture.published).expect("P has no tag"),
        [] as [String; 0]
    );
    let refs = supersession_tool(&fixture.reader, "git", &["show-ref", "--heads", "--tags"]);
    assert!(refs.status.success(), "{}", both(&refs));
}

#[allow(
    clippy::too_many_lines,
    reason = "two real repositories share one registry but keep separate native ledgers and publication proofs"
)]
fn s07_other_repository(fixture: &SupersessionLab) {
    use std::fmt::Write as _;
    let other = Lab::new();
    other.origin_at_forge_url("https://forge.invalid/acme/other.git");
    other.branch("feat/foreign", "foreign.txt", "another repository\n");
    let path = fixture.home.path().join("repos.toml");
    let mut source = std::fs::read_to_string(&path).expect("shared registry");
    writeln!(
        source,
        "\n[repos.other]\nupstream = \"{}\"\norigin = \"https://forge.invalid/acme/other.git\"",
        other.upstream.display()
    )
    .expect("format the other repository's registry entry");
    std::fs::write(path, source).expect("register the second native repository");
    let args = ["--text", "release", "--repo", "other", "cut", fixture.release];
    let cut = lab::knives_command(
        other.work_path(),
        fixture.home.path(),
        other.temp_path(),
        &args,
    )
    .output()
    .expect("cut the same R in the other repository");
    supersession_output(&args, &cut);
    assert!(cut.status.success(), "other repository setup: {}", both(&cut));
    other.push_branch(fixture.release);
    let published = commit_at(&other, fixture.release);
    s06_note(
        (&other, &fixture.home),
        other.work_path(),
        ("other", fixture.release),
        Some(published.as_str()),
    );
    let registry: knives::config::Registry = toml::from_str(
        &std::fs::read_to_string(fixture.home.path().join("repos.toml")).expect("registry"),
    )
    .expect("parse both repository identities");
    let foreign_path = fixture
        .home
        .path()
        .join("ledger")
        .join(registry.repos["other"].upstream_name("other").as_str());
    assert_ne!(foreign_path, lab::ledger_path(fixture.home.path()));
    let foreign = knives::ledger::Ledger::at(foreign_path)
        .read()
        .expect("other repository's native ledger")
        .entries;
    assert!(
        knives::release_model::recorded_write_events(&foreign, fixture.release)
            .any(|(_, write)| write.commit == published)
    );
    assert!(
        knives::commands::release::PublishedNotes::read(&foreign, fixture.release)
            .note_publishes(&published)
    );
    let opened = knives::jj::Repo::open(other.work_path()).expect("foreign native repository");
    assert_eq!(
        opened.resolve_commit(&format!("{}@origin", fixture.release)).expect("foreign publication"),
        published
    );
    let own = entries(&fixture.home);
    let notes = knives::commands::release::PublishedNotes::read(&own, fixture.release);
    assert!(!notes.note_publishes(&published));
    assert!(!notes.note_publishes(&fixture.published));
    assert_eq!(
        knives::jj::Repo::open(&fixture.reader)
            .expect("isolated reader")
            .held_commit(published.as_str())
            .expect("foreign object absence"),
        None
    );
    let refs = supersession_tool(other.work_path(), "git", &["show-ref", "--heads", "--tags"]);
    assert!(refs.status.success(), "{}", both(&refs));
}

fn s07_isolation_variant(variant: &str) {
    let fixture = supersession_lab(
        variant == "other-release-name",
        SupersessionPublication::None,
        false,
    );
    match variant {
        "other-release-name" => s07_other_name(&fixture),
        "other-repository" => s07_other_repository(&fixture),
        _ => panic!("unknown S7 variant"),
    }
    let out = s06_refuse_unread(&fixture);
    assert!(out.contains("this repository does not hold that commit"), "{out}");
    assert!(out.contains("fetch"), "{out}");
}

#[test]
fn same_name_supersession_s07_name_isolation() {
    s06_variants(
        "S7",
        &["other-release-name", "other-repository"],
        s07_isolation_variant,
    );
}

fn s08_block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
        std::thread::yield_now();
    }
}

fn s08_native_repo(directory: &std::path::Path) -> std::sync::Arc<jj_lib::repo::ReadonlyRepo> {
    let settings = jj_lib::settings::UserSettings::from_config(
        jj_lib::config::StackedConfig::with_defaults(),
    )
    .expect("native jj settings");
    let loader = jj_lib::repo::RepoLoader::init_from_file_system(
        &settings,
        &directory.join(".jj/repo"),
        &jj_lib::default_backend_factories::default_backend_factories(),
    )
    .expect("load the pinned native jj repository");
    s08_block_on(loader.load_at_head()).expect("read the native operation head")
}

fn s08_tag_target(directory: &std::path::Path, name: &str, target: &CommitId) {
    let opened = s08_native_repo(directory);
    let id = jj_lib::backend::CommitId::try_from_hex(target.as_str()).expect("real full W id");
    let mut transaction = opened.start_transaction();
    transaction.repo_mut().set_local_tag_target(
        jj_lib::ref_name::RefName::new(name),
        jj_lib::op_store::RefTarget::normal(id.clone()),
    );
    let committed = s08_block_on(transaction.commit("S8 native tag view at recorded W"))
        .expect("commit a native jj tag target without importing its missing object");
    assert_eq!(
        committed.view().get_local_tag(jj_lib::ref_name::RefName::new(name)).as_normal(),
        Some(&id)
    );
    assert_eq!(
        s08_native_repo(directory)
            .view()
            .get_local_tag(jj_lib::ref_name::RefName::new(name))
            .as_normal(),
        Some(&id),
        "the persisted native snapshot, not a failed git import, names W"
    );
    println!("native tag {name} -> {target}");
}

#[allow(
    clippy::too_many_lines,
    reason = "each fixed-branch control proves the distinct publication relationship before requesting a real correction"
)]
fn s08_held_variant(variant: &str) {
    use knives::jj::LocalAbandonment;
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let member = commit_at(&lab, "feat/alpha");
    let home = fixed_home(&lab);
    let cut = supersession_release((&lab, &home), lab.work_path(), false, &["cut"]);
    assert!(cut.status.success(), "W setup: {}", both(&cut));
    let write = commit_at(&lab, "integration");
    let mut rewrite = None;
    match variant {
        "equal-write" => {}
        "ancestor" => {
            lab.branch("feat/beta", "beta.txt", "beta\n");
            compose(&lab, &[write.as_str(), "feat/beta"], |_| {});
        }
        "same-change" | "standing-rewrite" => {
            lab.jj_work(["describe", "-r", "integration", "-m", "published rewrite of W"]);
            rewrite = Some(commit_at(&lab, "integration"));
            if variant == "standing-rewrite" {
                lab.branch("feat/beta", "beta.txt", "beta\n");
                compose(
                    &lab,
                    &[rewrite.as_ref().expect("standing rewrite").as_str(), "feat/beta"],
                    |_| {},
                );
            }
        }
        "held-tag-only" | "held-note-only" => {
            lab.branch("feat/beta", "beta.txt", "beta\n");
            compose(&lab, &["feat/alpha", "feat/beta"], |_| {});
            lab.jj_work(["abandon", write.as_str()]);
        }
        _ => panic!("unknown held S8 variant"),
    }
    let published = publish(&lab);
    if variant == "held-tag-only" {
        // The pinned transaction API adds only the native tag target; it
        // does not resurrect an abandoned W as a visible head.
        s08_tag_target(lab.work_path(), "s08-independent-W", &write);
    } else if variant == "held-note-only" {
        s06_note(
            (&lab, &home),
            lab.work_path(),
            ("demo", "integration"),
            Some(write.as_str()),
        );
    }
    let all = entries(&home);
    let newest = knives::release_model::recorded_write_events(&all, "integration")
        .next()
        .expect("newest native W")
        .1;
    assert_eq!(newest.commit, write, "must not reach the newest-only guard");
    let opened = knives::jj::Repo::open(lab.work_path()).expect("published W control");
    for commit in [&write, &published, &member] {
        assert_eq!(
            opened.held_commit(commit.as_str()).expect("held control object"),
            Some(commit.clone())
        );
        let observed = supersession_tool(
            lab.work_path(),
            "jj",
            &["log", "--no-graph", "-r", commit.as_str(), "-T", "commit_id"],
        );
        assert!(observed.status.success(), "{}", both(&observed));
        assert_eq!(String::from_utf8_lossy(&observed.stdout).trim(), commit.as_str());
    }
    assert_eq!(opened.resolve_commit("integration").expect("in hand"), published);
    assert_eq!(opened.resolve_commit("integration@origin").expect("publish ref"), published);
    let notes = knives::commands::release::PublishedNotes::read(&all, "integration");
    match variant {
        "equal-write" => assert_eq!(write, published),
        "ancestor" => {
            assert_ne!(write, published);
            assert!(opened.is_ancestor(&write, &published).expect("published ancestry"));
        }
        "same-change" => {
            assert_ne!(write, published);
            assert!(!opened.is_ancestor(&write, &published).expect("not ancestry"));
            assert_eq!(
                opened.change_id_of(write.as_str()).expect("W change"),
                opened.change_id_of(published.as_str()).expect("P change")
            );
        }
        "standing-rewrite" => {
            let rewrite = rewrite.as_ref().expect("published standing rewrite");
            assert!(!opened.is_ancestor(&write, &published).expect("not ancestry"));
            assert_ne!(
                opened.change_id_of(write.as_str()).expect("W change"),
                opened.change_id_of(published.as_str()).expect("P change")
            );
            assert!(
                opened
                    .standing_rewrites_of(&write)
                    .expect("standing rewrites")
                    .contains(rewrite)
            );
            assert!(
                opened
                    .is_ancestor(rewrite, &published)
                    .expect("P holds standing rewrite")
            );
        }
        "held-tag-only" | "held-note-only" => {
            assert!(!opened.is_ancestor(&write, &published).expect("P does not hold W"));
            assert_ne!(
                opened.change_id_of(write.as_str()).expect("W change"),
                opened.change_id_of(published.as_str()).expect("unrelated P change")
            );
            assert_eq!(
                opened.standing_rewrites_of(&write).expect("no rewrite"),
                [] as [CommitId; 0]
            );
            assert_eq!(
                opened.local_abandonment(&write).expect("native abandoned W"),
                LocalAbandonment::Abandoned,
                "must not refuse at the live-local guard"
            );
            assert_eq!(
                notes.note_publishes(&write),
                variant == "held-note-only"
            );
            assert_eq!(
                opened.tags_on(&write).expect("independent native tags"),
                if variant == "held-tag-only" {
                    vec!["s08-independent-W".to_owned()]
                } else {
                    Vec::new()
                }
            );
        }
        _ => panic!("unknown held S8 invariant"),
    }
    let refs = supersession_tool(lab.work_path(), "git", &["show-ref", "--heads", "--tags"]);
    assert!(refs.status.success(), "{}", both(&refs));
    drop(opened);
    let before = s06_snapshot(&home, lab.work_path());
    let output = supersession_release(
        (&lab, &home),
        lab.work_path(),
        false,
        &["cut", "--corrects", write.as_str()],
    );
    let out = both(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    for identity in ["integration", write.short()] {
        assert!(out.contains(identity), "{out}");
    }
    assert!(out.contains("published"), "must reach publication protection: {out}");
    if matches!(variant, "equal-write" | "ancestor" | "same-change" | "standing-rewrite") {
        assert!(out.contains(published.short()), "{out}");
        assert!(
            out.contains("holds that write or a rewrite of it"),
            "must mirror the published_holds correction control: {out}"
        );
    } else {
        assert!(
            out.contains("tag") || out.contains("note") || out.contains("record:"),
            "must identify W's independent publication proof: {out}"
        );
    }
    for wrong_cause in [
        "withdraws only that one",
        "still visible",
        "does not hold that commit",
        "never visible",
    ] {
        assert!(!out.contains(wrong_cause), "wrong guard {wrong_cause}: {out}");
    }
    assert!(!out.to_ascii_lowercase().contains("supersed"), "{out}");
    s06_unchanged(&before, (&home, lab.work_path()), "integration", &[write]);
}

fn s08_refuse_absent_tag(fixture: &SupersessionLab, before: &S06Snapshot) {
    s06_assert_listing(fixture);
    let native = s08_native_repo(&fixture.reader);
    let named_before = native.view().store_view().clone();
    drop(native);
    // Capture the native bookmark view without jj's automatic colocated
    // import, then use exact native ref IDs, not formatting, for atomicity.
    supersession_tool(
        &fixture.reader,
        "jj",
        &[
            "--ignore-working-copy",
            "bookmark",
            "list",
            "--all-remotes",
            fixture.release,
        ],
    );
    let output = supersession_release(
        (&fixture.lab, &fixture.home),
        &fixture.reader,
        false,
        &["cut", fixture.next, "--allow-loss", "a tag cannot waive unread W"],
    );
    let native = s08_native_repo(&fixture.reader);
    let named_after = native.view().store_view();
    assert_eq!(named_after.local_bookmarks, named_before.local_bookmarks);
    assert_eq!(named_after.local_tags, named_before.local_tags);
    assert_eq!(named_after.remote_views, named_before.remote_views);
    assert_eq!(named_after.git_refs, named_before.git_refs);
    let write = fixture.writes.last().expect("independently tagged W");
    let tag = jj_lib::ref_name::RefName::new("s08-absent-W");
    assert_eq!(
        native.view().get_local_tag(tag).as_normal(),
        Some(&jj_lib::backend::CommitId::try_from_hex(write.as_str()).expect("W id"))
    );
    let mut transaction = native.start_transaction();
    transaction
        .repo_mut()
        .set_local_tag_target(tag, jj_lib::op_store::RefTarget::absent());
    s08_block_on(transaction.commit("S8 remove only the test-owned dangling tag after capture"))
        .expect("restore readable fixture tag view after comparing exact native names");
    let out = both(&output);
    assert!(!output.status.success(), "{out}");
    assert!(out.contains(write.short()), "must refuse the actual tagged W: {out}");
    assert!(
        out.contains("published")
            || out.contains("does not hold")
            || out.contains("fetch")
            || out.contains("read")
            || out.contains("resolve")
            || out.contains("object"),
        "must reject publication of absent W or fail closed reading W: {out}"
    );
    assert!(!out.to_ascii_lowercase().contains("supersed"), "{out}");
    s06_unchanged(
        before,
        (&fixture.home, &fixture.reader),
        fixture.release,
        &fixture.writes,
    );
}

fn s08_absent_variant(variant: &str) {
    let fixture = supersession_lab(false, SupersessionPublication::Note(7), false);
    if variant == "absent-tag" {
        // Default prefix formatting traverses immutable_heads(), including
        // tags. Keep presentation from failing before W's publication read.
        fixture.lab.jj_at(
            &fixture.reader,
            ["config", "set", "--repo", "revsets.short-prefixes", "all()"],
        );
    }
    let write = fixture.writes.last().expect("absent listing W");
    // The normal listing is captured before adding a tag whose object is
    // deliberately unavailable. The still-tagged native view is compared
    // immediately after knives, before this fixture removes its tag.
    let before_tag = (variant == "absent-tag")
        .then(|| s06_snapshot(&fixture.home, &fixture.reader));
    match variant {
        "absent-note" => s06_note(
            (&fixture.lab, &fixture.home),
            &fixture.reader,
            ("demo", fixture.release),
            Some(write.as_str()),
        ),
        "absent-tag" => s08_tag_target(&fixture.reader, "s08-absent-W", write),
        _ => panic!("unknown absent S8 variant"),
    }
    let all = entries(&fixture.home);
    let notes = knives::commands::release::PublishedNotes::read(&all, fixture.release);
    let opened = knives::jj::Repo::open(&fixture.reader).expect("protected absent W reader");
    assert_eq!(opened.held_commit(write.as_str()).expect("absent W"), None);
    assert_eq!(
        opened.held_commit(fixture.published.as_str()).expect("held published P"),
        Some(fixture.published.clone())
    );
    assert!(notes.note_publishes(&fixture.published));
    assert_eq!(notes.note_publishes(write), variant == "absent-note");
    assert!(
        opened.resolve_commit(&format!("{}@origin", fixture.release)).is_err(),
        "P is independently published by a real R note"
    );
    if variant == "absent-tag" {
        use jj_lib::repo::Repo as _;
        let native = s08_native_repo(&fixture.reader);
        let id = jj_lib::backend::CommitId::try_from_hex(write.as_str()).expect("full W identity");
        assert_eq!(
            native.view().get_local_tag(jj_lib::ref_name::RefName::new("s08-absent-W")).as_normal(),
            Some(&id)
        );
        assert!(native.store().get_commit(&id).is_err(), "W's object itself must be unavailable");
    }
    let missing = supersession_tool(
        &fixture.reader,
        "jj",
        &["log", "--no-graph", "-r", write.as_str(), "-T", "commit_id"],
    );
    assert!(!missing.status.success(), "W unexpectedly resolves: {}", both(&missing));
    if let Some(before) = &before_tag {
        s08_refuse_absent_tag(&fixture, before);
    } else {
        s06_refuse_unread(&fixture);
    }
}

fn s08_protected_variant(variant: &str) {
    for tool in ["jj", "git"] {
        let version = supersession_tool(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            tool,
            &["--version"],
        );
        assert!(version.status.success(), "{}", both(&version));
    }
    match variant {
        "absent-note" | "absent-tag" => s08_absent_variant(variant),
        _ => s08_held_variant(variant),
    }
}

#[test]
fn same_name_supersession_s08_published_write_protected() {
    s06_variants(
        "S8",
        &[
            "equal-write",
            "ancestor",
            "same-change",
            "standing-rewrite",
            "held-tag-only",
            "held-note-only",
            "absent-note",
            "absent-tag",
        ],
        s08_protected_variant,
    );
}

fn s09_publish_target(
    directory: &std::path::Path,
    release: &str,
    target: &jj_lib::op_store::RefTarget,
) {
    let opened = s08_native_repo(directory);
    let mut transaction = opened.start_transaction();
    let symbol = jj_lib::ref_name::RefName::new(release)
        .to_remote_symbol(jj_lib::ref_name::RemoteName::new("origin"));
    transaction.repo_mut().set_remote_bookmark(
        symbol,
        jj_lib::op_store::RemoteRef {
            target: target.clone(),
            state: if target.is_absent() {
                jj_lib::op_store::RemoteRefState::New
            } else {
                jj_lib::op_store::RemoteRefState::Tracked
            },
        },
    );
    let native = s08_block_on(transaction.commit("S9 native required publish-ref target"))
        .expect("persist native remote-bookmark target");
    assert_eq!(&native.view().get_remote_bookmark(symbol).target, target);
    assert_eq!(&s08_native_repo(directory).view().get_remote_bookmark(symbol).target, target);
    println!("native {release}@origin target: {target:?}");
}

fn s09_unheld_note() {
    let mut fixture = supersession_lab(false, SupersessionPublication::Note(7), false);
    lab::unpublish(&fixture.lab, &fixture.published);
    fixture.reader = fresh_clone(&fixture.lab, "s09-unheld-P-reader");
    let sync = lab::knives_sync(&fixture.lab, &fixture.home, &fixture.reader);
    supersession_output(&["sync", "demo", "--no-github"], &sync);
    assert!(matches!(sync.status.code(), Some(0 | 1)), "{}", both(&sync));
    let opened = knives::jj::Repo::open(&fixture.reader).expect("reader without P");
    for commit in fixture.writes.iter().chain([&fixture.published]) {
        assert_eq!(opened.held_commit(commit.as_str()).expect("absent native object"), None);
        let observed = supersession_tool(
            &fixture.reader,
            "jj",
            &["log", "--no-graph", "-r", commit.as_str(), "-T", "commit_id"],
        );
        assert!(!observed.status.success(), "{}", both(&observed));
    }
    assert_eq!(
        opened.held_commit(fixture.held.as_str()).expect("held H"),
        Some(fixture.held.clone())
    );
    let all = entries(&fixture.home);
    let notes = knives::commands::release::PublishedNotes::read(&all, fixture.release);
    assert!(notes.note_publishes(&fixture.published));
    let entry = s06_entry(&fixture);
    let baseline = knives::release_model::CompositionBaseline::read(&all, &entry, None);
    assert_eq!(
        baseline.newest_write.as_ref().expect("recorded P").commit,
        fixture.published
    );
    assert_eq!(
        baseline.listing_write(&fixture.member).expect("absent W lists M").commit,
        *fixture.writes.last().expect("W")
    );
    let before = s06_snapshot(&fixture.home, &fixture.reader);
    let output = supersession_release(
        (&fixture.lab, &fixture.home),
        &fixture.reader,
        false,
        &["cut", fixture.next, "--allow-loss", "a note cannot supply an object"],
    );
    let out = both(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains(fixture.release), "{out}");
    assert!(out.contains(fixture.published.short()), "{out}");
    assert!(
        out.contains("does not hold") || out.contains("absent") || out.contains("not hold"),
        "must refuse the actual unheld P, not invalid setup: {out}"
    );
    assert!(out.contains("fetch") || out.contains("sync"), "{out}");
    assert!(!out.to_ascii_lowercase().contains("supersed"), "{out}");
    s06_unchanged(
        &before,
        (&fixture.home, &fixture.reader),
        fixture.release,
        &fixture.writes,
    );
}

#[allow(
    clippy::too_many_lines,
    reason = "native absent, unreadable and conflicted remote targets need distinct invariants and exact restoration of the unreadable object"
)]
fn s09_required_ref(variant: &str) {
    let fixture = supersession_lab(false, SupersessionPublication::Note(7), false);
    let mut removed = None;
    let target = match variant {
        "unresolved-publish-target" => {
            let other = Lab::new();
            other.branch("feat/unheld-target", "unheld-target.txt", "real foreign commit\n");
            let commit = commit_at(&other, "feat/unheld-target");
            assert_eq!(
                knives::jj::Repo::open(&fixture.reader)
                    .expect("unresolved-target reader")
                    .held_commit(commit.as_str())
                    .expect("foreign target absent"),
                None
            );
            jj_lib::op_store::RefTarget::normal(
                jj_lib::backend::CommitId::try_from_hex(commit.as_str()).expect("real target id"),
            )
        }
        "unreadable-publish-ref" => {
            fixture.lab.jj_at(
                &fixture.reader,
                ["new", "-r", "main@origin", "-m", "native unreadable publication target"],
            );
            std::fs::write(fixture.reader.join("s09-target.txt"), "required publication target\n")
                .expect("write native target content");
            fixture.lab.jj_at(
                &fixture.reader,
                ["bookmark", "create", "s09-unreadable-target", "-r", "@"],
            );
            let commit = knives::jj::Repo::open(&fixture.reader)
                .expect("native target reader")
                .resolve_commit("s09-unreadable-target")
                .expect("new held publication target");
            fixture.lab.jj_at(&fixture.reader, ["new", "-r", "main@origin"]);
            fixture
                .lab
                .jj_at(&fixture.reader, ["bookmark", "forget", "s09-unreadable-target"]);
            fixture.lab.jj_at(&fixture.reader, ["abandon", commit.as_str()]);
            let observed = supersession_tool(
                &fixture.reader,
                "jj",
                &["log", "--no-graph", "-r", commit.as_str(), "-T", "commit_id"],
            );
            assert!(observed.status.success(), "{}", both(&observed));
            let objects = lab::git_output(&fixture.reader, ["rev-parse", "--git-path", "objects"]);
            let root = if std::path::Path::new(&objects).is_absolute() {
                std::path::PathBuf::from(objects)
            } else {
                fixture.reader.join(objects)
            };
            let id = commit.as_str();
            let path = root.join(&id[..2]).join(&id[2..]);
            assert!(path.is_file(), "native target must be loose: {}", path.display());
            let bytes =
                std::fs::read(&path).expect("save test-owned target object for ref comparison");
            removed = Some((path, bytes, commit.clone()));
            jj_lib::op_store::RefTarget::normal(
                jj_lib::backend::CommitId::try_from_hex(id).expect("real held target id"),
            )
        }
        "conflicted-ref-with-proof" => jj_lib::op_store::RefTarget::from_legacy_form(
            [jj_lib::backend::CommitId::try_from_hex(fixture.held.as_str()).expect("base id")],
            [
                jj_lib::backend::CommitId::try_from_hex(fixture.published.as_str()).expect("P id"),
                jj_lib::backend::CommitId::try_from_hex(fixture.replacement.as_str())
                    .expect("other side"),
            ],
        ),
        _ => panic!("unknown S9 required-ref variant"),
    };
    s06_assert_listing(&fixture);
    // Capture the ordinary human-readable names before installing a ref
    // whose target deliberately cannot be formatted. Below, compare every
    // native named-ref map while that required target is still in place.
    let before = s06_snapshot(&fixture.home, &fixture.reader);
    s09_publish_target(&fixture.reader, fixture.release, &target);
    let native = s08_native_repo(&fixture.reader);
    let symbol = jj_lib::ref_name::RefName::new(fixture.release)
        .to_remote_symbol(jj_lib::ref_name::RemoteName::new("origin"));
    assert_eq!(native.view().get_remote_bookmark(symbol).target, target);
    let named_before = native.view().store_view().clone();
    if variant == "conflicted-ref-with-proof" {
        assert!(target.has_conflict());
        assert_eq!(target.added_ids().count(), 2);
        assert_eq!(target.as_normal(), None);
        let capture = supersession_tool(
            &fixture.reader,
            "jj",
            &[
                "--ignore-working-copy",
                "bookmark",
                "list",
                "--all-remotes",
                fixture.release,
            ],
        );
        assert!(capture.status.success(), "native conflicting bookmark: {}", both(&capture));
        assert!(both(&capture).to_ascii_lowercase().contains("conflict"), "{}", both(&capture));
        assert_eq!(
            s08_native_repo(&fixture.reader)
                .view()
                .get_remote_bookmark(symbol)
                .target,
            target,
            "the readonly native capture must preserve the remote conflict before knives"
        );
        assert_eq!(
            knives::jj::Repo::open(&fixture.reader)
                .expect("conflict-filtering control")
                .bookmark_tips()
                .expect("native normal-only tips")
                .get(&knives::ids::BookmarkRef::Remote {
                    branch: knives::ids::BranchName::new(fixture.release),
                    remote: knives::ids::RemoteName::new("origin"),
                }),
            None,
            "the required read must not use this conflict-filtering map"
        );
    }
    drop(native);
    if let Some((path, _, commit)) = &removed {
        std::fs::remove_file(path).expect("make only the required publication target unreadable");
        let observed =
            supersession_tool(&fixture.reader, "git", &["cat-file", "-e", commit.as_str()]);
        assert!(!observed.status.success(), "target still readable: {}", both(&observed));
        assert!(
            knives::jj::Repo::open(&fixture.reader)
                .expect("repository still opens")
                .held_commit(commit.as_str())
                .is_err(),
            "indexed target read must fail, never answer absence"
        );
    } else if variant == "unresolved-publish-target" {
        let id = target.as_normal().expect("unresolved normal target").to_string();
        assert_eq!(
            knives::jj::Repo::open(&fixture.reader)
                .expect("unresolved native view")
                .held_commit(&id)
                .expect("unheld target is real absence"),
            None
        );
    }
    let all = entries(&fixture.home);
    let notes = knives::commands::release::PublishedNotes::read(&all, fixture.release);
    let opened = knives::jj::Repo::open(&fixture.reader).expect("P proof remains readable");
    assert!(notes.note_publishes(&fixture.published));
    assert!(
        notes
            .tag_or_note_publishes(&opened, &fixture.published)
            .expect("independent positive P proof"),
        "a short-circuit on P's proof would wrongly permit this required read"
    );
    drop(opened);
    let output = supersession_release(
        (&fixture.lab, &fixture.home),
        &fixture.reader,
        false,
        &["cut", fixture.next, "--allow-loss", "cannot waive a required publication read"],
    );
    // Restore only the bytes this fixture removed, before assertions that
    // use jj's human-readable bookmark listing. Native ref IDs must not
    // have changed while their commit could not be read.
    let after_native = s08_native_repo(&fixture.reader);
    assert_eq!(after_native.view().get_remote_bookmark(symbol).target, target);
    let named_after = after_native.view().store_view();
    assert_eq!(named_after.local_bookmarks, named_before.local_bookmarks);
    assert_eq!(named_after.local_tags, named_before.local_tags);
    assert_eq!(named_after.remote_views, named_before.remote_views);
    assert_eq!(named_after.git_refs, named_before.git_refs);
    drop(after_native);
    if let Some((path, bytes, _)) = removed {
        std::fs::write(path, bytes).expect("restore only the test-owned target object");
    }
    // This is fixture teardown after comparing the still-broken native
    // view, not a repair performed by knives. It permits the same ordinary
    // bookmark-list capture used by the other refusal controls.
    s09_publish_target(
        &fixture.reader,
        fixture.release,
        &jj_lib::op_store::RefTarget::absent(),
    );
    let out = both(&output);
    assert!(!output.status.success(), "{out}");
    if variant == "conflicted-ref-with-proof" {
        assert!(
            out.contains(&format!("{}@origin", fixture.release))
                || (out.contains(fixture.release) && out.contains("origin")),
            "must name the required publish ref: {out}"
        );
        assert!(out.to_ascii_lowercase().contains("conflict"), "{out}");
    } else {
        // The approved cause is the required publication target itself.
        // Base reads it while carrying the in-hand release, before the
        // composition gate, and fails closed naming that exact commit.
        let id = target.as_normal().expect("failed normal ref target").to_string();
        assert!(out.contains(&id[..12]), "must name the unread target {id}: {out}");
        assert!(
            out.contains("doesn't exist")
                || out.contains("read")
                || out.contains("resolve")
                || out.contains("object")
                || out.contains("not found"),
            "must report the actual publication-target read failure: {out}"
        );
    }
    assert!(!out.to_ascii_lowercase().contains("supersed"), "{out}");
    s06_unchanged(
        &before,
        (&fixture.home, &fixture.reader),
        fixture.release,
        &fixture.writes,
    );
}

fn s09_unread_variant(variant: &str) {
    match variant {
        "unheld-P-note" => s09_unheld_note(),
        _ => s09_required_ref(variant),
    }
}

#[test]
fn same_name_supersession_s09_unread_publication_refuses() {
    s06_variants(
        "S9",
        &[
            "unheld-P-note",
            "unresolved-publish-target",
            "unreadable-publish-ref",
            "conflicted-ref-with-proof",
        ],
        s09_unread_variant,
    );
}

// ---- BET-2661 S10 S17 S18 S19 ----

#[derive(Clone, Copy, PartialEq, Eq)]
enum S10Scheme {
    Dated,
    Series,
    Fixed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum S10Older {
    Held,
    HeldNoFix,
    Zero,
    Absent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum S10Member {
    Replacement,
    Unrelated,
    SameChange,
    DisconnectedEditOnly,
    EditOnly,
}

struct S10LossLab {
    native: SupersessionLab,
    older: S10Older,
    prior: Vec<CommitId>,
    path: &'static str,
    old_line: &'static str,
    remaining: &'static str,
    before_write: Option<CommitId>,
}

fn s10_run(fixture: &S10LossLab, args: &[&str]) -> std::process::Output {
    let native = &fixture.native;
    supersession_release(
        (&native.lab, &native.home),
        &native.reader,
        native.series,
        args,
    )
}

fn s10_entry(fixture: &S10LossLab) -> knives::config::RepoEntry {
    let config: knives::config::Registry = toml::from_str(
        &std::fs::read_to_string(fixture.native.home.path().join("repos.toml"))
            .expect("read loss fixture registry"),
    )
    .expect("parse loss fixture registry");
    let entry = config.repos["demo"].clone();
    if fixture.native.series {
        entry.for_series("same-name").expect("select loss series")
    } else {
        entry
    }
}

fn s10_variants(scenario: &str, ids: &[&str], run: impl Fn(&str)) {
    let mut failures = Vec::new();
    for &id in ids {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(id)));
        match result {
            Ok(()) => println!("PASS {scenario} {id}"),
            Err(error) => {
                let message = error
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| error.downcast_ref::<&str>().copied())
                    .unwrap_or("native loss variant panicked without a string");
                failures.push(format!("{id}: {message}"));
            }
        }
    }
    assert_eq!(failures, [] as [String; 0], "{scenario} native variants");
}

fn s10_native_on(
    fixture: &S10LossLab,
    name: &str,
    parents: &[&str],
    files: &[(&str, &str)],
) -> CommitId {
    let native = &fixture.native;
    let mut args = vec!["new"];
    for parent in parents {
        args.extend(["-r", *parent]);
    }
    args.extend(["-m", name]);
    lab::jj_in(&native.reader, &args);
    for (path, content) in files {
        std::fs::write(native.reader.join(path), content).expect("write native loss subject");
    }
    native.lab.jj_at(
        &native.reader,
        ["bookmark", "set", name, "-r", "@", "--allow-backwards"],
    );
    native
        .lab
        .jj_at(&native.reader, ["new", "-r", "main@origin"]);
    knives::jj::Repo::open(&native.reader)
        .expect("open loss subject")
        .resolve_commit(name)
        .expect("resolve loss subject")
}

fn s10_assert_native(fixture: &S10LossLab) {
    let native = &fixture.native;
    let opened = knives::jj::Repo::open(&native.reader).expect("open native loss fixture");
    let all = entries(&native.home);
    let entry = s10_entry(fixture);
    let baseline = knives::release_model::CompositionBaseline::read(&all, &entry, None);
    let listing = fixture.before_write.as_ref().map_or_else(
        || baseline.listing_write(&native.member),
        |write| baseline.listing_write_before(&native.member, write),
    ).expect("listing M at the consumer's actual horizon");
    assert_eq!(listing.commit, *native.writes.last().expect("W listing M"));
    let published_at = baseline.writes.iter()
        .position(|write| write.commit == native.published)
        .expect("P is an active recorded write of this baseline");
    for write in &native.writes {
        let at = baseline.writes.iter().position(|recorded| recorded.commit == *write)
            .expect("W remains in active order");
        assert!(published_at < at, "P must be later than W on the exact same name");
        assert_eq!(
            opened.held_commit(write.as_str()).expect("read W absence"),
            None,
            "fixture must exercise missing W, not a held fast path"
        );
        let recorded = baseline
            .writes
            .iter()
            .find(|recorded| recorded.commit == *write)
            .expect("W remains structurally recorded");
        assert_eq!(recorded.name, native.release);
        assert!(
            baseline
                .stand_in(&opened, recorded)
                .expect("read stand-in")
                .is_none()
        );
    }
    for commit in [&native.member, &native.replacement, &native.published] {
        assert_eq!(
            opened.held_commit(commit.as_str()).expect("read held member/P"),
            Some(commit.clone())
        );
    }
    let published = knives::commands::release::PublishedNotes::read(&all, native.release);
    let remote = opened
        .bookmark_tips()
        .expect("native publication bookmarks")
        .get(&knives::ids::BookmarkRef::Remote {
            branch: knives::ids::BranchName::new(native.release),
            remote: knives::ids::RemoteName::new("origin"),
        })
        .cloned();
    assert!(
        published.note_publishes(&native.published)
            || knives::commands::release::publish_remote_holds(
                &opened,
                &native.published,
                remote.as_ref(),
            )
            .expect("read P publication")
    );
    s10_assert_older(fixture, &opened, &baseline);
}

fn s10_evidence(out: &str, fixture: &S10LossLab) {
    let native = &fixture.native;
    for write in &native.writes {
        assert!(
            out.lines().any(|line| line.contains(write.short())
                && line.contains(native.release)
                && line.contains(native.published.short())
                && line.to_ascii_lowercase().contains("supersed")),
            "missing exact W/R/P evidence: {out}"
        );
    }
    if fixture.older == S10Older::Zero {
        assert!(
            out.lines().any(|line| {
                let line = line.to_ascii_lowercase();
                (line.contains("zero") && (line.contains("carri") || line.contains("reference")))
                    || line.contains("0 carried")
                    || line.contains("carried forward: 0")
                    || line.contains("no older listing")
            }),
            "zero carried-forward lines must be distinguished from Unlisted: {out}"
        );
    } else if matches!(fixture.older, S10Older::Held | S10Older::HeldNoFix) {
        assert!(
            out.lines().any(|line| line.contains(native.held.short())
                && (line.contains("reference") || line.contains("read against"))),
            "missing effective H: {out}"
        );
    }
    assert!(!out.contains("parents in order"), "{out}");
}

fn s10_unchanged(
    fixture: &S10LossLab,
    before: &[knives::ledger::Entry],
    names: &str,
    output: &std::process::Output,
) {
    assert_eq!(entries(&fixture.native.home), before, "{}", both(output));
    assert_eq!(
        lab::visible_commits_and_bookmarks(&fixture.native.reader).1,
        names,
        "{}",
        both(output)
    );
}

#[allow(
    clippy::too_many_lines,
    reason = "native H/W/P, an independent reader, and the unrelated retained tip are one fixture"
)]
fn s10_loss_lab(
    scheme: S10Scheme,
    older: S10Older,
    member_kind: S10Member,
    hold_writes: bool,
) -> S10LossLab {
    let lab = Lab::new();
    let series = scheme == S10Scheme::Series;
    if series {
        lab.upstream_branch("other-main", "other-main.txt", "default series base\n");
        lab.advance_upstream("same-name loss series main base\n");
    }
    let make_member = |name: &str, files: &[(&str, &str)]| {
        let base = if series { "main@upstream" } else { "main@origin" };
        commit_files(&lab, name, base, files);
    };
    make_member(
        "feat/alpha",
        &[
            ("alpha.txt", "alpha one\nalpha two\n"),
            ("alpha-retired.txt", "alpha retired\n"),
        ],
    );
    make_member("feat/beta", &[("beta.txt", "beta one\nbeta two\n")]);
    make_member(
        "feat/reference",
        &[("reference.txt", "reference one\nreference two\n")],
    );
    let alpha = commit_at(&lab, "feat/alpha");
    let beta = commit_at(&lab, "feat/beta");
    let prior = commit_at(&lab, "feat/reference");
    let home = if scheme == S10Scheme::Fixed {
        fixed_home(&lab)
    } else {
        release_test_home(&lab).0
    };
    if scheme == S10Scheme::Series {
        let registry = home.path().join("repos.toml");
        let mut source = std::fs::read_to_string(&registry).expect("read series registry");
        source.push_str("base = \"other-main\"\n\n[repos.demo.series.same-name]\nbase = \"main\"\n");
        std::fs::write(registry, source).expect("configure loss series");
    }
    let (older_name, release, next) = match scheme {
        S10Scheme::Dated => (EVIDENCE_RELEASE, ABSENT_RELEASE, EVIDENCE_NEXT),
        S10Scheme::Series => (
            "release/same-name/2026-08-04",
            "release/same-name/2026-08-05",
            "release/same-name/2026-08-06",
        ),
        S10Scheme::Fixed => ("integration", "integration", "integration"),
    };
    let run = |args: &[&str]| supersession_release((&lab, &home), lab.work_path(), series, args);
    let held = if older == S10Older::Zero {
        None
    } else {
        let cut = if scheme == S10Scheme::Fixed {
            run(&["cut"])
        } else {
            run(&["cut", older_name])
        };
        assert!(went_ahead(&cut), "fixture initial H: {}", both(&cut));
        if older == S10Older::Held {
            // H's accepted absence is a separate file of the same member, so
            // replacing alpha.txt cannot collide with that hand fix.
            lab::edit_by_hand(&lab, older_name, &[("alpha-retired.txt", "")]);
            let adopted = run(&["adopt", older_name, "--why", "retire only alpha retired"]);
            assert!(went_ahead(&adopted), "fixture H adopt: {}", both(&adopted));
            // A second native adopt prevents H's older exact-parent Cut from
            // satisfying stand_in's single-direct-replacement condition.
            lab.jj_work(["describe", "-r", older_name, "-m", "older release final metadata"]);
            let final_h = run(&["adopt", older_name]);
            assert!(went_ahead(&final_h), "fixture final H: {}", both(&final_h));
        }
        let h = commit_at(&lab, older_name);
        record_publication(&lab, &home, (older_name, &h));
        if older != S10Older::Absent {
            lab.push_branch(older_name);
        }
        Some(h)
    };
    if scheme == S10Scheme::Fixed && held.is_some() {
        lab.branch("feat/gamma", "gamma.txt", "gamma\n");
        let included = run(&["include", "feat/gamma"]);
        assert!(went_ahead(&included), "fixture W1: {}", both(&included));
    } else {
        let cut = run(&["cut", release]);
        assert!(went_ahead(&cut), "fixture W1: {}", both(&cut));
    }
    let w1 = commit_at(&lab, release);
    if scheme == S10Scheme::Fixed {
        lab.jj_work(["describe", "-r", release, "-m", "intermediate native metadata"]);
        let adopted = run(&["adopt", release]);
        assert!(went_ahead(&adopted), "fixture W2: {}", both(&adopted));
    } else {
        make_member("feat/gamma", &[("gamma.txt", "gamma one\ngamma two\n")]);
        let included = run(&["include", "feat/gamma"]);
        assert!(went_ahead(&included), "fixture W2: {}", both(&included));
    }
    let w2 = commit_at(&lab, release);
    if scheme == S10Scheme::Fixed {
        lab.branch("feat/delta", "delta.txt", "delta\n");
        let included = run(&["include", "feat/delta"]);
        assert!(went_ahead(&included), "fixture W3: {}", both(&included));
    } else {
        lab.jj_work(["describe", "-r", release, "-m", "last intermediate metadata"]);
        let adopted = run(&["adopt", release]);
        assert!(went_ahead(&adopted), "fixture W3: {}", both(&adopted));
    }
    let w3 = commit_at(&lab, release);
    let (member, branch, path, replacement_text, old_line, remaining) =
        if member_kind == S10Member::Unrelated {
            (beta, "feat/beta", "beta.txt", "beta one\nbeta TWO\n", "beta two", "beta one\n")
        } else if matches!(member_kind, S10Member::EditOnly | S10Member::DisconnectedEditOnly) {
            (
                commit_at(&lab, "feat/gamma"),
                "feat/gamma",
                "gamma.txt",
                "gamma one\ngamma TWO\n",
                "gamma two",
                "gamma one\n",
            )
        } else {
            (alpha, "feat/alpha", "alpha.txt", "alpha one\nalpha TWO\n", "alpha two", "alpha one\n")
        };
    let replacement_files = [(path, replacement_text)];
    match member_kind {
        S10Member::SameChange => {
            lab.jj_work(["edit", branch, "--ignore-immutable"]);
            for (file, content) in &replacement_files {
                std::fs::write(lab.work_path().join(file), content)
                    .expect("rewrite same change while retaining H's separate file");
            }
            lab.jj_work(["new", "-r", "main@origin", "--ignore-immutable"]);
            lab.jj_work([
                "bookmark", "set", release, "-r", w3.as_str(), "--allow-backwards",
            ]);
        }
        S10Member::DisconnectedEditOnly => {
            let base = if series { "main@upstream" } else { "main@origin" };
            commit_files(&lab, branch, base, &replacement_files);
        }
        S10Member::Replacement | S10Member::Unrelated | S10Member::EditOnly => {
            commit_files(&lab, branch, branch, &replacement_files);
        }
    }
    let replacement = commit_at(&lab, branch);
    let mut args = vec!["advance", branch, "--allow-loss", "fixture replacement before P"];
    if member_kind == S10Member::DisconnectedEditOnly {
        args.extend(["--from", member.as_str()]);
    }
    let advanced = run(&args);
    assert!(went_ahead(&advanced), "fixture replacement: {}", both(&advanced));
    let advance = commit_at(&lab, release);
    // Use the existing legacy fixture conversion, exactly as supersession_lab
    // does: old advances predate retained-tip fields.
    legacy_advance_event(&home, &advance);
    lab::extend_branch(
        &lab,
        "feat/reference",
        "reference.txt",
        "reference one\nreference TWO\n",
    );
    let reference_advance = run(&[
        "advance", "feat/reference", "--allow-loss", "fixture unrelated accepted loss",
    ]);
    assert!(went_ahead(&reference_advance), "fixture prior reference: {}", both(&reference_advance));
    lab.jj_work(["describe", "-r", release, "-m", "published native composition"]);
    let adopted = run(&["adopt", release]);
    assert!(went_ahead(&adopted), "fixture P: {}", both(&adopted));
    let published = commit_at(&lab, release);
    assert_eq!(
        supersession_event(&home, &published).loss_references,
        [prior.as_str()]
    );
    assert_eq!(lab::conflicts_of(&lab, release), [] as [String; 0]);
    if branch == "feat/alpha" {
        assert_eq!(
            lab::file_at_revision(&lab, member.as_str(), "alpha-retired.txt"),
            "alpha retired\n"
        );
        assert_eq!(
            lab::file_at_revision(&lab, published.as_str(), "alpha-retired.txt"),
            if older == S10Older::Held { "" } else { "alpha retired\n" }
        );
        if let Some(h) = &held {
            assert_eq!(
                lab::file_at_revision(&lab, h.as_str(), "alpha-retired.txt"),
                if older == S10Older::Held { "" } else { "alpha retired\n" }
            );
        }
    }
    for branch in ["feat/alpha", "feat/beta", "feat/gamma", "feat/reference"] {
        lab.push_branch(branch);
    }
    if scheme == S10Scheme::Fixed {
        lab.push_branch("feat/delta");
        lab.push_branch(release);
    } else {
        record_publication(&lab, &home, (release, &published));
    }
    if member_kind == S10Member::DisconnectedEditOnly {
        let target = format!("{}:refs/heads/s10-held-original", member.as_str());
        let pushed = supersession_tool(lab.work_path(), "git", &["push", "origin", &target]);
        assert!(pushed.status.success(), "{}", both(&pushed));
    }
    if !hold_writes {
        for write in [&w1, &w2, &w3, &advance] {
            lab::unpublish(&lab, write);
        }
    }
    if older == S10Older::Absent {
        let h = held.as_ref().expect("absent H was recorded");
        // The next native cut reaps the old name. Keep using H's recorded
        // identity, and remove only its test-owned retention roots.
        for event in entries(&home) {
            if event.subject.as_deref() == Some(older_name)
                && event.kind.is_event()
                && let Some(id) = event.evidence.first()
            {
                lab::unpublish(&lab, &CommitId::new(id));
            }
        }
        assert_eq!(
            knives::jj::Repo::open(lab.work_path()).expect("producer still holds H")
                .held_commit(h.as_str()).expect("H's recorded object"),
            Some(h.clone())
        );
    }
    let reader = fresh_clone(&lab, "s10-loss-reader");
    let synced = lab::knives_sync(&lab, &home, &reader);
    supersession_output(&["sync", "demo", "--no-github"], &synced);
    assert!(went_ahead(&synced), "fixture sync: {}", both(&synced));
    for branch in ["feat/alpha", "feat/beta", "feat/gamma", "feat/reference"] {
        lab.jj_at(&reader, ["bookmark", "track", &format!("{branch}@origin")]);
    }
    if scheme == S10Scheme::Fixed {
        lab.jj_at(&reader, ["bookmark", "track", "feat/delta@origin"]);
    }
    lab.jj_at(&reader, ["bookmark", "set", release, "-r", published.as_str()]);
    let opened = knives::jj::Repo::open(&reader).expect("open independent loss reader");
    assert_eq!(
        opened.change_id_of(member.as_str()).expect("M change")
            == opened.change_id_of(replacement.as_str()).expect("replacement change"),
        member_kind == S10Member::SameChange
    );
    assert_eq!(
        opened.is_ancestor(&member, &replacement).expect("replacement history"),
        matches!(member_kind, S10Member::Replacement | S10Member::Unrelated | S10Member::EditOnly)
    );
    if !hold_writes {
        for write in [&w1, &w2, &w3] {
            assert_eq!(opened.held_commit(write.as_str()).expect("W absence"), None);
        }
    }
    drop(opened);
    lab::historical_capture::record_before_removal(lab.work_path(), "S10-S19 native producer");
    std::fs::remove_dir_all(lab.work_path()).expect("remove producer operation history");
    let result = S10LossLab {
        native: SupersessionLab {
            lab,
            home,
            reader,
            release,
            next,
            series,
            writes: if matches!(member_kind, S10Member::EditOnly | S10Member::DisconnectedEditOnly) {
                vec![w2, w3]
            } else {
                vec![w1.clone(), w2, w3]
            },
            held: held.unwrap_or(w1),
            published,
            member,
            replacement,
        },
        older,
        prior: vec![prior],
        path,
        old_line,
        remaining,
        before_write: None,
    };
    if !hold_writes {
        s10_assert_native(&result);
    }
    s10_capture(&result);
    result
}

#[test]
fn same_name_supersession_s10_loss_still_requires_reason() {
    s10_variants(
        "S10",
        &["replacement-loss-H", "unrelated-loss", "same-change-held-control"],
        |id| {
            let kind = match id {
                "unrelated-loss" => S10Member::Unrelated,
                "same-change-held-control" => S10Member::SameChange,
                _ => S10Member::Replacement,
            };
            let fixture = s10_loss_lab(S10Scheme::Dated, S10Older::Held, kind, false);
            let before = entries(&fixture.native.home);
            let names = lab::visible_commits_and_bookmarks(&fixture.native.reader).1;
            s10_assert_native(&fixture);
            let output = s10_run(&fixture, &["cut", fixture.native.next]);
            let out = both(&output);
            if kind == S10Member::SameChange {
                let control = s10_loss_lab(S10Scheme::Dated, S10Older::Held, kind, true);
                let opened = knives::jj::Repo::open(&control.native.reader).expect("held-W control");
                for write in &control.native.writes {
                    assert_eq!(
                        opened.held_commit(write.as_str()).expect("control W held"),
                        Some(write.clone())
                    );
                }
                let comparison = s10_run(&control, &["cut", control.native.next]);
                assert_eq!(output.status.code(), comparison.status.code(), "{out}\n{}", both(&comparison));
                assert_eq!(output.status.code(), Some(0), "{out}");
                for report in [&out, &both(&comparison)] {
                    assert!(!report.to_ascii_lowercase().contains("supersed"), "{report}");
                    assert!(!report.contains("added line lost"), "{report}");
                    assert!(!report.contains("--allow-loss"), "{report}");
                }
                assert_eq!(entries(&fixture.native.home).len(), before.len() + 1);
            } else {
                assert_eq!(output.status.code(), Some(3), "{out}");
                s10_unchanged(&fixture, &before, &names, &output);
                s10_evidence(&out, &fixture);
                assert!(out.contains(fixture.native.member.short()), "{out}");
                assert!(out.contains(fixture.path) && out.contains(fixture.old_line), "{out}");
                assert!(out.contains("--allow-loss"), "{out}");
                let charged: Vec<_> = out.lines().filter(|line| line.contains("added line lost")).collect();
                assert_eq!(charged.len(), 1, "{out}");
                assert!(charged[0].contains(fixture.old_line), "{out}");
                assert!(!charged[0].contains("alpha retired"), "{out}");
            }
        },
    );
}

#[test]
fn same_name_supersession_s17_zero_older_listing() {
    s10_variants(
        "S17",
        &[
            "zero-no-reason",
            "zero-history-holds",
            "zero-history-lacks",
            "zero-blank-reason",
        ],
        s17_variant,
    );
}

fn s18_remove_older_tree(fixture: &S10LossLab) -> String {
    use std::io::Write as _;
    let native = &fixture.native;
    let tree = lab::git_output(
        &native.reader,
        ["rev-parse", &format!("{}^{{tree}}", native.held)],
    );
    let objects = lab::git_output(&native.reader, ["rev-parse", "--git-path", "objects"]);
    let objects = native.reader.join(objects);
    let listed = supersession_tool(
        &native.reader,
        "git",
        &["cat-file", "--batch-all-objects", "--batch-check=%(objectname)"],
    );
    assert!(listed.status.success(), "{}", both(&listed));
    let ids = String::from_utf8(listed.stdout).expect("native object identities");
    assert!(ids.lines().any(|id| id == tree));
    let scratch = tempfile::Builder::new()
        .prefix("s18-tree-")
        .tempdir_in(native.lab.temp_path())
        .expect("private native pack scratch");
    let prefix = scratch.path().join("without-older-tree");
    let mut child = std::process::Command::new("git")
        .current_dir(&native.reader)
        .arg("pack-objects")
        .arg(&prefix)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("pack all native objects except H tree");
    {
        let mut input = child.stdin.take().expect("native pack input");
        for id in ids.lines().filter(|id| *id != tree) {
            writeln!(input, "{id}").expect("write native object identity");
        }
    }
    let packed = child.wait_with_output().expect("finish native pack");
    supersession_output(&["git", "pack-objects", "<all objects except H tree>"], &packed);
    assert!(packed.status.success(), "{}", both(&packed));
    let hash = String::from_utf8(packed.stdout).expect("pack hash");
    let hash = hash.trim();
    assert_eq!(hash.len(), 40);
    let saved = scratch.path().join("original-objects");
    std::fs::rename(&objects, &saved).expect("save only this test reader's object database");
    std::fs::create_dir_all(objects.join("pack")).expect("new native object directory");
    for extension in ["pack", "idx"] {
        std::fs::copy(
            prefix.with_file_name(format!("without-older-tree-{hash}.{extension}")),
            objects.join("pack").join(format!("pack-{hash}.{extension}")),
        )
        .expect("install complete native pack minus only H tree");
    }
    let opened = knives::jj::Repo::open(&native.reader).expect("open tree-damaged native reader");
    assert_eq!(
        opened.held_commit(native.held.as_str()).expect("H commit is still held"),
        Some(native.held.clone())
    );
    let absent_tree = supersession_tool(&native.reader, "git", &["cat-file", "-e", &tree]);
    assert!(!absent_tree.status.success(), "H tree must really be unreadable");
    for commit in [&native.member, &native.replacement, &native.published] {
        let readable = supersession_tool(
            &native.reader,
            "git",
            &["cat-file", "-e", &format!("{commit}^{{tree}}")],
        );
        assert!(readable.status.success(), "damage must be restricted to H: {}", both(&readable));
    }
    tree
}

#[test]
fn same_name_supersession_s18_older_reference_unread() {
    s10_variants("S18", &["older-absent", "older-tree-unreadable"], |id| {
        let fixture = s10_loss_lab(
            S10Scheme::Dated,
            if id == "older-absent" { S10Older::Absent } else { S10Older::HeldNoFix },
            S10Member::Replacement,
            false,
        );
        let missing_tree = if id == "older-tree-unreadable" {
            Some(s18_remove_older_tree(&fixture))
        } else {
            None
        };
        s10_assert_native(&fixture);
        let before = entries(&fixture.native.home);
        let names = lab::visible_commits_and_bookmarks(&fixture.native.reader).1;
        let output = s10_run(&fixture, &[
            "cut", fixture.native.next, "--allow-loss", "a reason cannot replace an unread H",
        ]);
        let out = both(&output);
        s10_unchanged(&fixture, &before, &names, &output);
        assert!(!output.status.success(), "{out}");
        assert!(!out.to_ascii_lowercase().contains("zero carried"), "{out}");
        if id == "older-absent" {
            assert_eq!(output.status.code(), Some(3), "{out}");
            assert!(out.contains(fixture.native.held.short()), "{out}");
            assert!(out.contains("this repository does not hold that commit") && out.contains("fetch "), "{out}");
        } else {
            let tree = missing_tree.expect("the held older tree was removed natively");
            let lower = out.to_ascii_lowercase();
            assert_eq!(output.status.code(), Some(3), "{out}");
            assert!(
                out.contains(&tree) && lower.contains("tree")
                    && (lower.contains("not found") || lower.contains("read")
                        || lower.contains("error")),
                "the held older tree must fail as a read, never as zero: {out}"
            );
        }
    });
}

struct S19Route {
    fixture: S10LossLab,
    args: Vec<String>,
    parents: Vec<knives::ledger::RecordedParent>,
    evidence_members: Vec<CommitId>,
    references: Vec<CommitId>,
    inherited_predecessor: Option<String>,
    recorded: Option<CommitId>,
    ordinary_loss: Option<CommitId>,
    next_cut: Option<Vec<String>>,
    refusal: S19Refusal,
}

struct S19Refusal {
    branch: &'static str,
    path: &'static str,
    content: String,
    line: &'static str,
    location: &'static str,
}

impl S19Refusal {
    fn new(
        branch: &'static str,
        (path, content): (&'static str, String),
        (line, location): (&'static str, &'static str),
    ) -> Self {
        Self { branch, path, content, line, location }
    }
}

fn s19_existing(native: SupersessionLab, path: &'static str, old_line: &'static str) -> S10LossLab {
    let before_write = if path == "f" {
        let all = entries(&native.home);
        let entry = lab::lab_entry(&native.lab);
        let baseline = knives::release_model::CompositionBaseline::read(&all, &entry, None);
        Some(baseline.listing_write(&native.member).expect("C retains the old tip").commit.clone())
    } else {
        None
    };
    let fixture = S10LossLab {
        native,
        older: S10Older::Held,
        prior: Vec::new(),
        path,
        old_line,
        remaining: if path == "f" { "let l1 = 1\n" } else { "alpha one\n" },
        before_write,
    };
    s10_capture(&fixture);
    fixture
}

fn s19_reading(fixture: &S10LossLab) -> knives::release_model::ReleaseReading {
    let native = &fixture.native;
    let opened = knives::jj::Repo::open(&native.reader).expect("open writer reading");
    let all = entries(&native.home);
    let current = opened.resolve_commit(native.release).expect("writer in hand");
    let writes = knives::release_model::EarlierWrites::read(
        &opened,
        native.release,
        &all,
        Some(&native.published),
    )
    .expect("native earlier writes");
    let entry = s10_entry(fixture);
    let trunk = opened.resolve_commit(&entry.trunk_ref()).expect("writer trunk");
    let base = knives::commands::release::members_base(&opened, &current, &trunk)
        .expect("writer members base");
    knives::release_model::read_release_in_hand(
        &opened,
        (&all, native.release),
        (&writes, &current),
        Some(&base),
    )
    .expect("native in-hand writer roles")
}

fn s19_publish(fixture: &S10LossLab, name: &str, subject: &CommitId) {
    let native = &fixture.native;
    let remote = format!("{name}@origin");
    let tracked = supersession_tool(&native.reader, "jj", &["bookmark", "track", &remote]);
    assert!(
        tracked.status.success() || both(&tracked).contains("already tracked"),
        "native publish ref tracking: {}",
        both(&tracked)
    );
    // Tracking can merge the remote's old target into the local name. The
    // recorded subject is the exact commit this native push publishes.
    native.lab.jj_at(
        &native.reader,
        ["bookmark", "set", name, "-r", subject.as_str(), "--allow-backwards"],
    );
    let output = supersession_tool(
        &native.reader,
        "jj",
        &["git", "push", "--remote", "origin", "--bookmark", name],
    );
    assert!(output.status.success(), "native record subject publication: {}", both(&output));
    let opened = knives::jj::Repo::open(&native.reader).expect("published subject reader");
    assert_eq!(opened.resolve_commit(&remote).expect("exact publish ref"), *subject);
}

fn s19_note_publication(fixture: &S10LossLab, commit: &CommitId) {
    let native = &fixture.native;
    let args = [
        "notch", native.release, "--repo", "demo", "-m",
        "record: published before the subsequent fixed record",
        "--evidence", commit.as_str(),
    ];
    let output = lab::knives_command(
        &native.reader,
        native.home.path(),
        native.lab.temp_path(),
        &args,
    )
    .output()
    .expect("native publication note in independent reader");
    supersession_output(&args, &output);
    assert!(output.status.success(), "{}", both(&output));
}

fn s19_parent_roles(
    fixture: &S10LossLab,
    parents: &[CommitId],
    carriers: &[CommitId],
) -> Vec<knives::ledger::RecordedParent> {
    let opened = knives::jj::Repo::open(&fixture.native.reader).expect("parent-role reader");
    let entry = s10_entry(fixture);
    let mut recorded = knives::release_model::parents_with_branches(
        &opened.bookmark_tips().expect("native parent labels"),
        entry.trunk(),
        &entry.release_scheme(),
        parents,
    );
    recorded.extend(carriers.iter().map(|carrier| knives::ledger::RecordedParent {
        commit: carrier.to_string(),
        branches: vec![knives::release_model::carrier_label(fixture.native.release)],
    }));
    recorded
}

fn s19_fixed_kept(
    fixture: &S10LossLab,
    lost: &[CommitId],
    members: &mut Vec<CommitId>,
) {
    let all = entries(&fixture.native.home);
    let entry = s10_entry(fixture);
    let baseline = knives::release_model::CompositionBaseline::read(&all, &entry, None);
    // The fixture holds every baseline member in its subject history. Keep
    // ordinary held-member order, followed by accepted losses, just as the
    // existing writer does; adding a reference must not change that order.
    for member in baseline.members().filter(|member| !lost.contains(member)) {
        if !members.contains(member) {
            members.push(member.clone());
        }
    }
    for member in lost {
        if !members.contains(member) {
            members.push(member.clone());
        }
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "each approved writer route has a distinct native subject and frozen event roles"
)]
fn s19_route(id: &str) -> S19Route {
    let inherited = matches!(
        id,
        "record-fixed-plain-inherited"
            | "edit-advance-inherited-kept"
            | "edit-include-inherited-kept"
            | "edit-drop-inherited-kept"
            | "adopt-kept-member"
    );
    let fixed = matches!(
        id,
        "candidate-fixed"
            | "record-fixed-ordinary"
            | "record-fixed-plain-no-inherited"
            | "candidate-fixed-mixed-provenance"
            | "record-fixed-ordinary-mixed-provenance"
    );
    let fixture = if inherited {
        s19_existing(inherited_supersession_lab(true), "alpha.txt", "alpha two")
    } else if id == "adopt-superseded-tip" {
        s19_existing(conflicted_supersession_lab(true), "f", "compare_fix ()")
    } else if id == "edit-advance-old-tip" {
        s19_existing(
            supersession_lab(false, SupersessionPublication::Ref, true),
            "alpha.txt",
            "alpha two",
        )
    } else if id == "candidate-dated-H" {
        s19_existing(
            supersession_lab(false, SupersessionPublication::Note(7), false),
            "alpha.txt",
            "alpha two",
        )
    } else {
        s10_loss_lab(
            if fixed { S10Scheme::Fixed } else if id == "candidate-series-zero" {
                S10Scheme::Series
            } else {
                S10Scheme::Dated
            },
            match id {
                "candidate-series-zero" => S10Older::Zero,
                // A hand cut audits its parents with no previous release.
                // Keep its route free of an unrelated hand-fix carriage check.
                "record-dated-hand" => S10Older::HeldNoFix,
                _ => S10Older::Held,
            },
            if id == "candidate-series-zero" { S10Member::EditOnly } else { S10Member::Replacement },
            false,
        )
    };
    let mixed = matches!(
        id,
        "candidate-fixed-mixed-provenance" | "record-fixed-ordinary-mixed-provenance"
    );
    let ordinary_loss = if mixed {
        let opened = knives::jj::Repo::open(&fixture.native.reader).expect("mixed fixture");
        let old = opened.resolve_commit("feat/beta").expect("ordinary N");
        drop(opened);
        s10_native_on(
            &fixture,
            "feat/beta",
            &[old.as_str()],
            &[("beta.txt", "beta one\nbeta TWO\n")],
        );
        let advanced = s10_run(&fixture, &[
            "advance", "feat/beta", "--allow-loss", "ordinary held-listing fixture loss",
        ]);
        assert!(went_ahead(&advanced), "mixed native setup: {}", both(&advanced));
        let current = knives::jj::Repo::open(&fixture.native.reader)
            .expect("mixed advance")
            .resolve_commit(fixture.native.release)
            .expect("mixed native write");
        legacy_advance_event(&fixture.native.home, &current);
        let all = entries(&fixture.native.home);
        let entry = s10_entry(&fixture);
        let baseline = knives::release_model::CompositionBaseline::read(&all, &entry, None);
        let listing = baseline.listing_write(&old).expect("ordinary N listing");
        assert_eq!(listing.commit, fixture.native.published);
        assert_eq!(
            knives::jj::Repo::open(&fixture.native.reader)
                .expect("ordinary N held reader")
                .held_commit(listing.commit.as_str())
                .expect("ordinary N listing held"),
            Some(listing.commit.clone())
        );
        Some(old)
    } else {
        None
    };
    // Each writer's own computed set as at the base, plus accepted M once.
    // No writer newly copies P's unrelated carried-forward reference.
    let mut references = Vec::new();
    let parents;
    let mut evidence_members;
    let mut inherited_predecessor = None;
    let mut recorded = None;
    let mut next_cut = None;
    let following = fixture.native.next.replace("2026-08-06", "2026-08-07");
    let mut refusal = S19Refusal::new(
        "feat/alpha",
        ("alpha.txt", String::new()),
        ("alpha one", "alpha.txt:1:"),
    );
    let args: Vec<String>;
    match id {
        "candidate-dated-H" | "candidate-series-zero" | "candidate-fixed"
        | "candidate-fixed-mixed-provenance" => {
            if fixed {
                supersession_distinct_candidate(&fixture.native);
            }
            let reading = s19_reading(&fixture);
            let raw = knives::jj::Repo::open(&fixture.native.reader)
                .expect("candidate role reader")
                .parent_commits(fixture.native.release)
                .expect("candidate parents");
            assert_eq!(raw, reading.members, "candidate is a flat recorded composition");
            parents = s19_parent_roles(&fixture, &raw, &[]);
            evidence_members = raw;
            inherited_predecessor = reading.inherited_predecessor.map(|id| id.to_string());
            if fixed {
                let mut lost = vec![fixture.native.member.clone()];
                lost.extend(ordinary_loss.iter().cloned());
                s19_fixed_kept(&fixture, &lost, &mut evidence_members);
                next_cut = Some(vec!["cut".to_owned()]);
            } else {
                next_cut = Some(vec!["cut".to_owned(), following]);
            }
            references.push(fixture.native.member.clone());
            if id == "candidate-series-zero" {
                refusal = S19Refusal::new(
                    "feat/gamma",
                    ("gamma.txt", String::new()),
                    ("gamma one", "gamma.txt:1:"),
                );
                let all = entries(&fixture.native.home);
                let first = all.iter().find(|event| event.text.starts_with("cut ")
                    && event.subject.as_deref() == Some(fixture.native.release))
                    .expect("native first Cut");
                assert!(
                    !knives::release_model::recorded_write_members(first, fixture.native.release)
                        .contains(&fixture.native.member),
                    "M must be an Edit-only intermediate-write obligation"
                );
                assert!(supersession_event(
                    &fixture.native.home,
                    fixture.native.writes.first().expect("including Edit W"),
                ).text.starts_with("edited "));
            }
            args = ["cut", fixture.native.next, "--allow-loss", "reviewed supersession-dependent loss"]
                .into_iter().map(str::to_owned).collect();
        }
        "record-fixed-ordinary" | "record-fixed-ordinary-mixed-provenance"
        | "record-fixed-plain-no-inherited" | "record-fixed-plain-inherited" => {
            s19_note_publication(&fixture, &fixture.native.published);
            let opened = knives::jj::Repo::open(&fixture.native.reader).expect("record carrier reader");
            let carrier = opened.resolve_commit(fixture.native.release).expect("current recorded carrier");
            // The inherited fixture deliberately leaves rewritten H in hand.
            // A plain record must sit on recorded P, not that unrecorded rewrite.
            let carrier = if inherited { fixture.native.published.clone() } else { carrier };
            drop(opened);
            let plain = id.contains("plain");
            let subject = if plain {
                s10_native_on(
                    &fixture,
                    fixture.native.release,
                    &[carrier.as_str()],
                    if inherited {
                        &[("alpha.txt", "alpha one\n")]
                    } else {
                        &[("plain.txt", "plain fixed record\n")]
                    },
                )
            } else {
                let neutral = s10_native_on(
                    &fixture, "feat/record-neutral", &["main@origin"],
                    &[("record-neutral.txt", "ordinary fixed record\n")],
                );
                s10_native_on(
                    &fixture, fixture.native.release, &[carrier.as_str(), neutral.as_str()], &[],
                )
            };
            let raw = knives::jj::Repo::open(&fixture.native.reader)
                .expect("committed record role reader")
                .parent_commits(subject.as_str())
                .expect("committed subject parents");
            assert_eq!(raw.first(), Some(&carrier));
            assert_eq!(raw.len(), if plain { 1 } else { 2 }, "writer route must be native Plain/Ordinary");
            let members: Vec<_> = raw.iter().filter(|parent| **parent != carrier).cloned().collect();
            parents = s19_parent_roles(&fixture, &members, std::slice::from_ref(&carrier));
            evidence_members = members;
            let mut lost = vec![fixture.native.member.clone()];
            lost.extend(ordinary_loss.iter().cloned());
            s19_fixed_kept(&fixture, &lost, &mut evidence_members);
            if plain {
                s19_note_publication(&fixture, &subject);
                assert!(
                    knives::commands::release::PublishedNotes::read(
                        &entries(&fixture.native.home),
                        fixture.native.release,
                    ).note_publishes(&subject),
                    "plain_release requires the subject's tag or note, not only its publish ref"
                );
            } else {
                next_cut = Some(vec!["cut".to_owned()]);
            }
            s19_publish(&fixture, fixture.native.release, &subject);
            if inherited {
                let (predecessor, old_tips) =
                    s19_plain_inherited_tips(&fixture, (&carrier, &subject), &evidence_members);
                inherited_predecessor = Some(predecessor);
                // The existing branch removes its superseded tips from the
                // kept members and records exactly those as references.
                evidence_members.retain(|member| !old_tips.contains(member));
                references = old_tips;
            }
            if !references.contains(&fixture.native.member) {
                references.push(fixture.native.member.clone());
            }
            recorded = Some(subject.clone());
            args = ["cut", "--at", subject.as_str(), "--allow-loss", "reviewed fixed record losses"]
                .into_iter().map(str::to_owned).collect();
        }
        "record-dated-hand" => {
            let opened = knives::jj::Repo::open(&fixture.native.reader).expect("hand-cut member reader");
            let raw = opened.parent_commits(fixture.native.release).expect("flat hand-cut members");
            drop(opened);
            let borrowed: Vec<_> = raw.iter().map(CommitId::as_str).collect();
            let subject = s10_native_on(&fixture, fixture.native.next, &borrowed, &[]);
            assert_eq!(
                lab::file_at_revision_in(&fixture.native.reader, subject.as_str(), "alpha-retired.txt"),
                "alpha retired\n",
                "the hand subject has no unrelated recorded hand fix to carry"
            );
            parents = s19_parent_roles(&fixture, &raw, &[]);
            evidence_members = raw;
            references.push(fixture.native.member.clone());
            recorded = Some(subject.clone());
            next_cut = Some(vec!["cut".to_owned(), following]);
            args = ["cut", fixture.native.next, "--at", subject.as_str(), "--allow-loss", "reviewed hand-cut loss"]
                .into_iter().map(str::to_owned).collect();
        }
        "edit-advance-old-tip" => {
            let native = &fixture.native;
            native.lab.jj_at(&native.reader, [
                "bookmark", "set", native.release, "-r", native.held.as_str(), "--allow-backwards",
            ]);
            let opened = knives::jj::Repo::open(&native.reader).expect("old-tip role reader");
            let beta = opened.resolve_commit("feat/beta").expect("unrelated ordinary old tip");
            let raw = opened.parent_commits(native.release).expect("held same-name Cut parents");
            assert!(raw.contains(&native.member));
            drop(opened);
            let new_beta = s10_native_on(
                &fixture, "feat/beta", &[beta.as_str()], &[("beta-more.txt", "ordinary advance\n")],
            );
            let raw: Vec<_> = raw.into_iter().map(|member| {
                if member == fixture.native.member { fixture.native.replacement.clone() }
                else if member == beta { new_beta.clone() } else { member }
            }).collect();
            parents = s19_parent_roles(&fixture, &raw, &[]);
            evidence_members = raw;
            // Union: both old tips are replaced_tip_losses references. Dedup:
            // the supersession-dependent M is not appended a second time.
            references = vec![fixture.native.member.clone(), beta];
            args = ["advance", "feat/alpha", "feat/beta", "--allow-loss", "reviewed old-tip loss"]
                .into_iter().map(str::to_owned).collect();
        }
        "edit-advance-inherited-kept" | "edit-include-inherited-kept"
        | "edit-drop-inherited-kept" | "adopt-kept-member" => {
            let reading = s19_reading(&fixture);
            assert!(reading.unmerged().contains(&fixture.native.member), "must reach inherited kept-member branch");
            inherited_predecessor = reading.inherited_predecessor.map(|id| id.to_string());
            assert!(inherited_predecessor.is_some());
            let mut raw = reading.members;
            refusal = S19Refusal::new("feat/m1", ("m1.txt", String::new()), ("m1", "m1.txt:1:"));
            if id == "edit-advance-inherited-kept" {
                let opened = knives::jj::Repo::open(&fixture.native.reader).expect("inherited advance reader");
                let old = opened.resolve_commit("feat/m2").expect("ordinary unrelated old tip");
                drop(opened);
                let new = s10_native_on(
                    &fixture, "feat/m2", &[old.as_str()], &[("m2-more.txt", "advance inherited peer\n")],
                );
                for member in &mut raw {
                    if *member == old { *member = new.clone(); }
                }
                // Union with the ordinary old m2 tip this advance computes.
                references.push(old);
                args = ["advance", "feat/m2", "--allow-loss", "reviewed inherited loss"]
                    .into_iter().map(str::to_owned).collect();
            } else if id == "edit-include-inherited-kept" {
                let incoming = knives::jj::Repo::open(&fixture.native.reader)
                    .expect("inherited include reader").resolve_commit("feat/incoming").expect("incoming");
                raw.push(incoming);
                args = ["include", "feat/incoming", "--allow-loss", "reviewed inherited loss"]
                    .into_iter().map(str::to_owned).collect();
            } else if id == "edit-drop-inherited-kept" {
                let removed = knives::jj::Repo::open(&fixture.native.reader)
                    .expect("inherited drop reader").resolve_commit("feat/m2").expect("dropped peer");
                raw.retain(|member| *member != removed);
                args = ["drop", "feat/m2", "--why", "m1 retains the predecessor", "--allow-loss", "reviewed inherited loss"]
                    .into_iter().map(str::to_owned).collect();
            } else {
                raw = knives::jj::Repo::open(&fixture.native.reader)
                    .expect("kept-member adopt reader").parent_commits(fixture.native.release).expect("adopt parents");
                fixture.native.lab.jj_at(&fixture.native.reader, ["edit", fixture.native.release]);
                std::fs::write(fixture.native.reader.join("s19-adopt.txt"), "real hand edit\n").expect("adopt hand change");
                fixture.native.lab.jj_at(&fixture.native.reader, ["new", "-r", "main@origin"]);
                args = ["adopt", fixture.native.release, "--why", "review inherited hand edit", "--allow-loss", "reviewed inherited loss"]
                    .into_iter().map(str::to_owned).collect();
            }
            if id == "adopt-kept-member" {
                // adopt_event copies the replaced Historical write's recorded
                // parents in actual order; M stays a kept member in evidence.
                parents = supersession_event(&fixture.native.home, &fixture.native.held).parents;
                evidence_members = raw;
                evidence_members.push(fixture.native.member.clone());
            } else {
                parents = s19_parent_roles(&fixture, &raw, &[]);
                assert!(raw.contains(&fixture.native.member), "inherited edits compose from members");
                evidence_members = raw;
            }
            references.push(fixture.native.member.clone());
        }
        "adopt-superseded-tip" => {
            // The existing native C retains M once. H already lacks M's
            // line 6; discard line 5 as a new, real accepted loss as well.
            let native = &fixture.native;
            native.lab.jj_at(&native.reader, ["edit", native.release]);
            std::fs::write(
                native.reader.join("f"),
                lab::f_with(&[(5, "other_fix ()"), (6, "new_six ()")]),
            ).expect("native resolution loses only one additional old-tip line");
            native.lab.jj_at(&native.reader, ["new", "-r", "main@origin"]);
            let opened = knives::jj::Repo::open(&native.reader).expect("conflict adopt role reader");
            let raw = opened.parent_commits(native.release).expect("resolved C parents");
            drop(opened);
            let conflict = fixture.before_write.as_ref().expect("C retaining M");
            // adopt_event copies the replaced C's recorded parents.
            parents = supersession_event(&native.home, conflict).parents;
            evidence_members = raw;
            // Dedup: C's copied reference and the supersession-dependent tip
            // are the same identity.
            references = supersession_event(&native.home, conflict)
                .loss_references
                .iter()
                .map(|id| CommitId::new(id.as_str()))
                .collect();
            assert_eq!(references, [native.member.clone()]);
            refusal = S19Refusal::new(
                "feat/d",
                ("f", lab::f_with(&[(5, "other_fix ()"), (6, "newer_six ()")])),
                ("new_six ()", "f:6:"),
            );
            args = ["adopt", native.release, "--why", "resolve native conflict", "--allow-loss", "reviewed new old-tip line loss"]
                .into_iter().map(str::to_owned).collect();
        }
        _ => panic!("S19 writer route is not in the approved manifest"),
    }
    // Edit and adopt parents are in actual order. A committed Cut appends
    // carrier-labelled parents after its member parents, as cut_event does.
    assert_eq!(
        parents.iter().map(|parent| &parent.commit).collect::<std::collections::BTreeSet<_>>().len(),
        parents.len(),
        "fixture parents are distinct"
    );
    assert!(!parents.iter().any(|parent| parent.commit == fixture.native.member.as_str()
        && !evidence_members.contains(&fixture.native.member)));
    if let Some(target) = &recorded {
        let opened = knives::jj::Repo::open(&fixture.native.reader).expect("record target still held");
        assert_eq!(opened.held_commit(target.as_str()).expect("record target"), Some(target.clone()));
    }
    S19Route {
        fixture,
        args,
        parents,
        evidence_members,
        references,
        inherited_predecessor,
        recorded,
        ordinary_loss,
        next_cut,
        refusal,
    }
}

/// The existing Plain-inherited branch's inputs, read as `run_release`
/// reads them after the native publish: the carrier's in-hand reading and
/// `superseded_tips(kept, reading.members)`.
fn s19_plain_inherited_tips(
    fixture: &S10LossLab,
    (carrier, subject): (&CommitId, &CommitId),
    kept: &[CommitId],
) -> (String, Vec<CommitId>) {
    let native = &fixture.native;
    let opened = knives::jj::Repo::open(&native.reader).expect("plain inherited role reader");
    let all = entries(&native.home);
    let entry = s10_entry(fixture);
    let trunk = opened.resolve_commit(&entry.trunk_ref()).expect("plain inherited trunk");
    let writes = knives::release_model::EarlierWrites::read(&opened, native.release, &all, Some(subject))
        .expect("plain inherited earlier writes");
    let base = knives::commands::release::members_base(&opened, subject, &trunk)
        .expect("plain inherited members base");
    let reading = knives::release_model::read_release_in_hand(
        &opened,
        (&all, native.release),
        (&writes, carrier),
        Some(&base),
    )
    .expect("plain inherited carrier reading");
    let predecessor = reading
        .inherited_predecessor
        .as_ref()
        .map(ToString::to_string)
        .expect("Plain inherited branch must actually be selected");
    let tips = knives::release_model::superseded_tips(&opened, kept, &reading.members)
        .expect("existing Plain inherited superseded-tip computation");
    (predecessor, tips)
}

fn s19_read_after_record(route: &S19Route, event: &knives::ledger::Entry, name: &str) {
    let fixture = &route.fixture;
    let native = &fixture.native;
    let before = entries(&native.home);
    assert!(
        lab::file_at_revision_in(&native.reader, name, fixture.path).starts_with(fixture.remaining),
        "the accepted write must still hold a different line"
    );
    let opened = knives::jj::Repo::open(&native.reader).expect("read-back listing");
    let entry = s10_entry(fixture);
    let baseline = knives::release_model::CompositionBaseline::read(&before, &entry, None);
    let listing = baseline.listing_write(&native.member).expect("accepted loss is a listing");
    assert_eq!(listing.commit.as_str(), event.evidence[0]);
    assert_eq!(
        opened.held_commit(listing.commit.as_str()).expect("accepted listing held"),
        Some(listing.commit.clone())
    );
    let subject = opened.resolve_commit(name).expect("accepted native subject");
    let trunk = opened.resolve_commit(&entry.trunk_ref()).expect("read-back trunk");
    let reads = std::iter::once(&native.member)
        .chain(route.ordinary_loss.iter())
        .chain(fixture.prior.iter());
    for member in reads {
        let base = opened.fork_point_of(std::slice::from_ref(member), &trunk)
            .expect("native member's ordinary base");
        let mut lines = opened.member_lines("persisted member", (&base, member), &subject)
            .expect("read the actual accepted missing lines");
        assert_ne!(lines.lost, [] as [knives::own_lines::Lost; 0]);
        let reference = knives::commands::release::read_against_reference(
            &opened, &baseline, (member, &base), &mut lines,
        ).expect("read next ordinary listing reference");
        // N, P's unrelated reference, stays in P unless the writer keeps it
        // as an existing member; the new event never newly copies it.
        let expected = if fixture.prior.contains(member)
            && !event.evidence.iter().any(|id| id == member.as_str())
        {
            native.published.to_string()
        } else {
            event.evidence[0].clone()
        };
        match reference {
            knives::commands::release::MemberReference::Held(write) => {
                assert_eq!(write.commit.as_str(), expected);
            }
            other => panic!("the next reader must find the exact held listing: {other:?}"),
        }
        assert!(
            lines.lost.iter().all(|line| line.carried_forward),
            "neither M, ordinary N nor P's reference may be charged again: {lines:?}"
        );
    }
    drop(opened);
    s19_followup_adopt(route, event, name);
    s19_next_cut(route);
    s19_refuse_new_line(route);
}

fn s19_followup_adopt(route: &S19Route, event: &knives::ledger::Entry, name: &str) {
    let fixture = &route.fixture;
    let native = &fixture.native;
    let before = entries(&native.home);
    // A neutral real hand change forces adopt through the retained-tip
    // readers even when the fixed record itself is already published.
    native.lab.jj_at(&native.reader, ["edit", name, "--ignore-immutable"]);
    std::fs::write(native.reader.join("s19-readback.txt"), "no member line changes\n")
        .expect("neutral hand change for the next applicable read");
    native.lab.jj_at(&native.reader, ["new", "-r", "main@origin", "--ignore-immutable"]);
    let tips = knives::jj::Repo::open(&native.reader)
        .expect("metadata names before read").bookmark_tips().expect("metadata names");
    let output = s10_run(fixture, &["adopt", name, "--why", "neutral hand change; no additional lost line"]);
    let out = both(&output);
    assert!(went_ahead(&output), "next applicable read must not charge the accepted line again: {out}");
    assert!(!out.lines().any(|line| line.contains("added line lost")), "{out}");
    let after = entries(&native.home);
    assert_eq!(&after[..before.len()], before.as_slice());
    assert_eq!(after.len(), before.len() + 1, "{out}");
    let next = after.last().expect("follow-up adopt event");
    assert_eq!(next.loss_references, event.loss_references, "{next:?}");
    assert!(
        !next.parents.iter().any(|parent| parent.commit == route.fixture.native.member.as_str())
            || event.parents.iter().any(|parent| parent.commit == route.fixture.native.member.as_str()),
        "a copied reference must not become a parent: {next:?}"
    );
    assert_eq!(next.inherited_predecessor, event.inherited_predecessor);
    let next_tips = knives::jj::Repo::open(&native.reader)
        .expect("metadata names after read").bookmark_tips().expect("metadata names");
    for (reference, commit) in tips {
        if matches!(reference, knives::ids::BookmarkRef::Remote { .. }) {
            assert_eq!(next_tips.get(&reference), Some(&commit), "a read cannot publish a name");
        }
    }
}

/// The next cut over the accepted write, with no allowance: neither M, an
/// ordinary N, nor P's unrelated reference is charged again.
fn s19_next_cut(route: &S19Route) {
    if let Some(args) = &route.next_cut {
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        s19_following_cut(&route.fixture, &args);
    }
}

fn s19_following_cut(fixture: &S10LossLab, args: &[&str]) {
    let native = &fixture.native;
    let published_before = supersession_event(&native.home, &native.published);
    let fixed_subject = (native.release == "integration").then(|| {
        // A fixed branch's published record cannot be cut identically.
        // Record a real published plain child with unchanged member content.
        let current = knives::jj::Repo::open(&native.reader)
            .expect("next fixed cut reader").resolve_commit(native.release)
            .expect("accepted fixed write");
        let subject = s10_native_on(
            fixture,
            native.release,
            &[current.as_str()],
            &[("s19-next-cut.txt", "next cut changes no member line\n")],
        );
        s19_note_publication(fixture, &native.published);
        s19_note_publication(fixture, &subject);
        s19_publish(fixture, native.release, &subject);
        subject.to_string()
    });
    let selected: Vec<&str> = fixed_subject
        .as_deref()
        .map_or_else(|| args.to_vec(), |subject| vec!["cut", "--at", subject]);
    let before = entries(&native.home);
    let output = s10_run(fixture, &selected);
    let out = both(&output);
    assert!(went_ahead(&output), "the next applicable cut must not charge again: {out}");
    assert!(!out.lines().any(|line| line.contains("added line lost")), "{out}");
    assert!(!out.contains("--allow-loss"), "{out}");
    let after = entries(&native.home);
    assert_eq!(&after[..before.len()], before.as_slice());
    assert_eq!(after.len(), before.len() + 1, "{out}");
    let next = after.last().expect("next applicable cut event");
    assert_eq!(next.loss_references, [] as [String; 0], "{next:?}");
    for member in std::iter::once(&native.member).chain(fixture.prior.iter()) {
        assert!(!records_lost(next, member), "{next:?}");
    }
    assert_eq!(
        supersession_event(&native.home, &native.published),
        published_before,
        "the next cut must leave P's event and all its fields unchanged"
    );
}

fn s19_refuse_new_line(route: &S19Route) {
    let fixture = &route.fixture;
    let native = &fixture.native;
    let refusal = &route.refusal;
    let opened = knives::jj::Repo::open(&native.reader).expect("next member tip");
    let current = opened.resolve_commit(refusal.branch).expect("current branch for a genuinely new loss");
    drop(opened);
    s10_native_on(
        fixture,
        refusal.branch,
        &[current.as_str()],
        &[(refusal.path, refusal.content.as_str())],
    );
    let before = entries(&native.home);
    let names = lab::visible_commits_and_bookmarks(&native.reader).1;
    let refused = s10_run(fixture, &["advance", refusal.branch]);
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "a different new loss still needs its own allowance: {out}");
    assert!(out.contains("--allow-loss"), "{out}");
    let charged: Vec<_> = out.lines().filter(|line| line.contains("added line lost")).collect();
    assert!(
        charged.iter().any(|line| line.contains(refusal.location) && line.contains(refusal.line)),
        "the different new line must be the refused loss: {out}"
    );
    assert!(
        !charged.iter().any(|line| line.contains(fixture.old_line)),
        "the earlier accepted loss must not be charged with the new one: {out}"
    );
    s10_unchanged(fixture, &before, &names, &refused);
}

fn s19_loss_route(id: &str) {
    let route = s19_route(id);
    let fixture = &route.fixture;
    let native = &fixture.native;
    let args: Vec<_> = route.args.iter().map(String::as_str).collect();
    let flag = args.iter().position(|arg| *arg == "--allow-loss").expect("every S19 success accepts its actual loss");
    let mut no_reason = args.clone();
    no_reason.drain(flag..flag + 2);
    s10_assert_native(fixture);
    let p_event = supersession_event(&native.home, &native.published);
    let before = entries(&native.home);
    let names = lab::visible_commits_and_bookmarks(&native.reader).1;
    let refused = s10_run(fixture, &no_reason);
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{id}: {out}");
    s10_unchanged(fixture, &before, &names, &refused);
    s10_evidence(&out, fixture);
    assert!(out.contains("--allow-loss") && out.contains(fixture.old_line), "{id}: {out}");
    s19_assert_charges(&route, &out);
    if let Some(ordinary) = &route.ordinary_loss {
        assert!(out.contains(ordinary.short()) && out.contains("beta two"), "{out}");
    }
    s10_assert_native(fixture);
    let tips_before = knives::jj::Repo::open(&native.reader)
        .expect("before writer names").bookmark_tips().expect("before names");
    let output = s10_run(fixture, &args);
    let out = both(&output);
    assert!(went_ahead(&output), "{id}: {out}");
    s10_evidence(&out, fixture);
    let after = entries(&native.home);
    assert_eq!(&after[..before.len()], before.as_slice(), "historical event bytes changed");
    assert_eq!(
        supersession_event(&native.home, &native.published),
        p_event,
        "P's event and fields stay unchanged"
    );
    assert_eq!(after.len(), before.len() + 1, "{out}");
    let event = after.last().expect("one complete writer event");
    let name = if id.starts_with("candidate-") || id == "record-dated-hand" { native.next } else { native.release };
    s19_assert_event_roles(&route, event, name);
    s19_assert_event_references(&route, event, id);
    let written = event.evidence.first().expect("writer commit");
    let tips_after = knives::jj::Repo::open(&native.reader)
        .expect("after writer names").bookmark_tips().expect("after names");
    for (reference, commit) in tips_before {
        let stable = match &reference {
            knives::ids::BookmarkRef::Remote { .. } => true,
            knives::ids::BookmarkRef::Local(branch) => branch.as_str().starts_with("feat/"),
        };
        if stable {
            assert_eq!(tips_after.get(&reference), Some(&commit), "writer moved an unrelated named ref");
        }
    }
    assert_eq!(
        knives::jj::Repo::open(&native.reader)
            .expect("written bookmark reader").resolve_commit(name).expect("written name").as_str(),
        written
    );
    s19_read_after_record(&route, event, name);
}

#[test]
fn same_name_supersession_s19_loss_references_persist() {
    s10_variants(
        "S19",
        &[
            "candidate-dated-H",
            "candidate-series-zero",
            "candidate-fixed",
            "record-fixed-ordinary",
            "record-fixed-plain-no-inherited",
            "record-fixed-plain-inherited",
            "record-dated-hand",
            "edit-advance-old-tip",
            "edit-advance-inherited-kept",
            "edit-include-inherited-kept",
            "edit-drop-inherited-kept",
            "adopt-kept-member",
            "adopt-superseded-tip",
            "candidate-fixed-mixed-provenance",
            "record-fixed-ordinary-mixed-provenance",
        ],
        s19_loss_route,
    );
}

fn s10_capture(fixture: &S10LossLab) {
    let native = &fixture.native;
    for tool in ["jj", "git"] {
        let version = supersession_tool(&native.reader, tool, &["--version"]);
        assert!(version.status.success(), "{}", both(&version));
    }
    let opened = knives::jj::Repo::open(&native.reader).expect("capture native held identities");
    for commit in native.writes.iter().chain([
        &native.member, &native.replacement, &native.published, &native.held,
    ]) {
        let held = opened.held_commit(commit.as_str()).expect("capture index/store distinction");
        let output = supersession_tool(
            &native.reader, "jj",
            &["log", "--no-graph", "-r", commit.as_str(), "-T", "commit_id"],
        );
        assert_eq!(output.status.success(), held.is_some(), "{}", both(&output));
        if held.is_some() {
            assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), commit.as_str());
        }
    }
    let refs = supersession_tool(&native.reader, "git", &["show-ref", "--heads", "--tags"]);
    assert!(refs.status.success(), "{}", both(&refs));
    for (path, event) in knives::ledger::Ledger::at(lab::ledger_path(native.home.path()))
        .entry_reads().expect("capture encoded native ledger")
    {
        event.expect("parse captured native entry");
        println!(
            "ledger {}:\n{}",
            path.display(),
            std::fs::read_to_string(&path).expect("native encoded ledger bytes"),
        );
    }
}

fn s10_assert_older(
    fixture: &S10LossLab,
    opened: &knives::jj::Repo,
    baseline: &knives::release_model::CompositionBaseline<'_>,
) {
    let native = &fixture.native;
    let oldest = native.writes.first().expect("oldest qualified listing");
    let listing = baseline.listing_write_before(&native.member, oldest);
    match fixture.older {
        S10Older::Held | S10Older::HeldNoFix => {
            assert_eq!(listing.expect("older H listing").commit, native.held);
            assert_eq!(
                opened.held_commit(native.held.as_str()).expect("H object"),
                Some(native.held.clone())
            );
        }
        S10Older::Zero => assert!(
            listing.is_none(),
            "zero is no older listing, not an unread older listing"
        ),
        S10Older::Absent => {
            let older = listing.expect("absent older listing must not disappear");
            assert_eq!(older.commit, native.held);
            assert_ne!(older.name, native.release);
            assert_eq!(opened.held_commit(native.held.as_str()).expect("older absence"), None);
        }
    }
}

fn s19_assert_event_roles(route: &S19Route, event: &knives::ledger::Entry, name: &str) {
    assert_eq!(event.subject.as_deref(), Some(name));
    assert_eq!(event.kind, knives::ledger::Kind::Event);
    assert!(event.historical.is_none());
    assert_eq!(event.inherited_predecessor, route.inherited_predecessor);
    assert_eq!(
        event.parents, route.parents,
        "references must not change native parent identities, order or labels"
    );
    let written = event.evidence.first().expect("writer commit");
    if let Some(recorded) = &route.recorded {
        assert_eq!(
            written, recorded.as_str(),
            "the committed record must make no replacement commit"
        );
    }
    let expected: Vec<_> = std::iter::once(written.clone())
        .chain(route.evidence_members.iter().map(ToString::to_string))
        .collect();
    assert_eq!(
        event.evidence, expected,
        "references must not promote or demote member evidence"
    );
}

fn s19_assert_event_references(route: &S19Route, event: &knives::ledger::Entry, id: &str) {
    let fixture = &route.fixture;
    let native = &fixture.native;
    assert_eq!(
        event.loss_references,
        route.references.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "{id}: exact existing-reference union plus M: {event:?}"
    );
    assert_eq!(
        event.loss_references.iter().filter(|id| *id == native.member.as_str()).count(),
        1
    );
    for prior in &fixture.prior {
        assert_eq!(
            event.loss_references.iter().filter(|id| *id == prior.as_str()).count(),
            usize::from(route.references.contains(prior)),
            "only the writer's own computed references are preserved"
        );
        assert!(!records_lost(event, prior), "P's reference must not be charged again: {event:?}");
    }
    if let Some(ordinary) = &route.ordinary_loss {
        assert!(
            !event.loss_references.contains(&ordinary.to_string()),
            "ordinary N is not supersession-dependent"
        );
        assert!(event.evidence.contains(&ordinary.to_string()), "N keeps its member role");
        assert!(event.evidence.contains(&native.member.to_string()), "M keeps its member role");
        assert!(records_lost(event, ordinary) && records_lost(event, &native.member), "{event:?}");
    }
    assert!(event.text.contains("; lost: ") && event.text.contains("; why lost: "), "{event:?}");
    assert!(!records_dropped(event, &native.member));
    if id == "record-dated-hand" {
        assert!(event.text.contains("; recorded: composed outside knives"), "{event:?}");
    }
}

fn s17_variant(id: &str) {
    let fixture = s10_loss_lab(
        S10Scheme::Dated,
        S10Older::Zero,
        if id == "zero-history-lacks" {
            S10Member::DisconnectedEditOnly
        } else {
            S10Member::Replacement
        },
        false,
    );
    if id == "zero-blank-reason" {
        s17_blank_reasons(&fixture);
        return;
    }
    let native = &fixture.native;
    let before = entries(&native.home);
    let names = lab::visible_commits_and_bookmarks(&native.reader).1;
    let mut args = vec!["cut", native.next];
    if id != "zero-no-reason" {
        args.extend(["--allow-loss", "review all zero-baseline losses"]);
    }
    s10_assert_native(&fixture);
    let output = s10_run(&fixture, &args);
    let out = both(&output);
    if id == "zero-history-holds" {
        s10_evidence(&out, &fixture);
        s17_record(&fixture, &before, &output, false);
        assert!(out.contains("alpha two"), "{out}");
        assert!(
            !out.lines().filter(|line| line.contains("added line lost"))
                .any(|line| line.contains("alpha retired") || line.contains("reference two")),
            "{out}"
        );
        return;
    }
    assert_eq!(output.status.code(), Some(3), "{out}");
    s10_unchanged(&fixture, &before, &names, &output);
    s10_evidence(&out, &fixture);
    assert!(out.contains(native.member.short()), "{out}");
    if id == "zero-no-reason" {
        assert!(out.contains("--allow-loss"), "{out}");
        let charged: Vec<_> = out.lines().filter(|line| line.contains("added line lost")).collect();
        assert_eq!(charged.len(), 1, "{out}");
        assert!(
            charged.iter().any(|line| line.contains("alpha.txt:2") && line.contains("alpha two")),
            "{out}"
        );
        assert!(
            !charged.iter().any(|line| line.contains("alpha retired")
                || line.contains("reference two")),
            "{out}"
        );
    } else {
        assert!(out.contains("--allow-drop"), "{out}");
        s10_assert_native(&fixture);
        let allowed = s10_run(&fixture, &["cut", native.next, "--allow-drop", native.member.as_str()]);
        s17_record(&fixture, &before, &allowed, true);
    }
}

fn s17_blank_reasons(fixture: &S10LossLab) {
    let before = entries(&fixture.native.home);
    let names = lab::visible_commits_and_bookmarks(&fixture.native.reader).1;
    for blank in ["", " \t "] {
        s10_assert_native(fixture);
        let output = s10_run(fixture, &["cut", fixture.native.next, "--allow-loss", blank]);
        let out = both(&output);
        assert_eq!(output.status.code(), Some(2), "{out}");
        assert!(
            out.contains("--allow-loss") && (out.contains("empty") || out.contains("whitespace")),
            "{out}"
        );
        s10_unchanged(fixture, &before, &names, &output);
    }
}

fn s17_record(
    fixture: &S10LossLab,
    before: &[knives::ledger::Entry],
    output: &std::process::Output,
    dropped: bool,
) {
    let native = &fixture.native;
    let out = both(output);
    assert_eq!(output.status.code(), Some(0), "{out}");
    let after = entries(&native.home);
    assert_eq!(&after[..before.len()], before);
    assert_eq!(after.len(), before.len() + 1, "{out}");
    let event = after.last().expect("zero-baseline write");
    let mut references = Vec::new();
    if !dropped {
        references.push(native.member.to_string());
    }
    assert_eq!(event.loss_references, references, "{event:?}");
    assert_eq!(event.subject.as_deref(), Some(native.next));
    assert_eq!(event.kind, knives::ledger::Kind::Event);
    assert!(event.historical.is_none());
    assert_eq!(records_dropped(event, &native.member), dropped, "{event:?}");
    assert_eq!(records_lost(event, &native.member), !dropped, "{event:?}");
    assert!(!event.parents.iter().any(|parent| parent.commit == native.member.as_str()));
    assert!(event.parents.iter().any(|parent| parent.commit == native.replacement.as_str()));
    assert_eq!(
        event.evidence[0],
        knives::jj::Repo::open(&native.reader).expect("zero-cut name reader")
            .resolve_commit(native.next).expect("zero-cut name").as_str()
    );
    for prior in &fixture.prior {
        assert!(!event.loss_references.contains(&prior.to_string()), "{event:?}");
        assert!(!records_lost(event, prior), "{event:?}");
    }
    let before_p = before.iter().find(|event| {
        event.kind.is_event()
            && event.evidence.first().is_some_and(|id| id == native.published.as_str())
    }).expect("P's original event");
    assert_eq!(&supersession_event(&native.home, &native.published), before_p);
    s17_prior_carried(fixture, event);
    if !dropped {
        let following = native.next.replace("2026-08-06", "2026-08-07");
        s19_following_cut(fixture, &["cut", following.as_str()]);
        assert_eq!(&supersession_event(&native.home, &native.published), before_p);
    }
}

fn s19_assert_charges(route: &S19Route, out: &str) {
    let fixture = &route.fixture;
    let charged: Vec<_> = out.lines()
        .filter(|line| line.contains("added line lost"))
        .collect();
    assert_eq!(charged.len(), 1 + usize::from(route.ordinary_loss.is_some()), "{out}");
    let location = format!("{}:{}:", fixture.path, if fixture.path == "f" { 5 } else { 2 });
    assert!(
        charged.iter().any(|line| line.contains(&location) && line.contains(fixture.old_line)),
        "the charged line must be the exact new loss of M: {out}"
    );
    assert!(
        !charged.iter().any(|line| line.contains("alpha retired")
            || line.contains("d809_only")
            || line.contains("reference two")),
        "H's or the existing reference's accepted absence must carry forward: {out}"
    );
    if route.ordinary_loss.is_some() {
        assert!(
            charged.iter().any(|line| line.contains("beta.txt:2:") && line.contains("beta two")),
            "the same invocation must also charge ordinary N: {out}"
        );
    }
}

fn s17_prior_carried(fixture: &S10LossLab, event: &knives::ledger::Entry) {
    let native = &fixture.native;
    let opened = knives::jj::Repo::open(&native.reader).expect("S17 prior reference reader");
    let all = entries(&native.home);
    let entry = s10_entry(fixture);
    let baseline = knives::release_model::CompositionBaseline::read(&all, &entry, None);
    let trunk = opened.resolve_commit(&entry.trunk_ref()).expect("S17 trunk");
    let subject = CommitId::new(&event.evidence[0]);
    for member in &fixture.prior {
        let base = opened.fork_point_of(std::slice::from_ref(member), &trunk)
            .expect("prior reference base");
        let mut lines = opened.member_lines("P's existing loss reference", (&base, member), &subject)
            .expect("read P's real already-absent line");
        assert_ne!(lines.lost, [] as [knives::own_lines::Lost; 0]);
        let reference = knives::commands::release::read_against_reference(
            &opened, &baseline, (member, &base), &mut lines,
        ).expect("find the reference in P through lists_at");
        match reference {
            knives::commands::release::MemberReference::Held(write) => {
                assert_eq!(write.commit, native.published);
            }
            other => panic!("P must remain the held listing: {other:?}"),
        }
        assert!(lines.lost.iter().all(|line| line.carried_forward), "{lines:?}");
    }
}
