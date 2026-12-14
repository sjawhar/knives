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

    // And: the event and the line that reports it say plain commits, the
    // wording of commits of one parent each, never merges among them.
    assert!(
        event.text.contains(&format!(
            "with 0 parent(s): plain commit(s) on {}, whose change over it is held as a fix by \
             hand in 2 file(s): ",
            w0.short()
        )),
        "{event:?}"
    );
    assert!(!event.text.contains("merges among them"), "{event:?}");
    assert!(
        out.contains(&format!(
            "{} is a release of plain commits on integration's recorded write {}",
            p.short(),
            w0.short()
        )),
        "{out}"
    );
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

// ---------------------------------------------------------------------------
// A missed release of commits with merges among them
// ---------------------------------------------------------------------------

/// W0, a cut of `feat/alpha`, pushed and recorded; then M, a merge by hand of
/// W0 and a side line (one commit off `main@origin` that adds `side.txt`),
/// which nothing publishes and no event records; then P, published by hand as
/// two commits of one parent each on M (`fix-one.txt`, then `fix-two.txt`),
/// the head of `fix/two`, and tagged. With `merge_published`, a tag names M
/// too: a release published on W0 and never recorded. Returns the lab, its
/// home, W0, M and P.
fn commits_through_a_merge_on_the_first_cut(
    merge_published: bool,
) -> (Lab, tempfile::TempDir, CommitId, CommitId, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w0 = publish(&lab);
    let side = commit_files(&lab, "side/line", "main@origin", &[("side.txt", "side\n")]);
    let m = compose(&lab, &[w0.as_str(), side.as_str()], |_| {});
    commit_files(&lab, "fix/one", m.as_str(), &[("fix-one.txt", "one\n")]);
    let p = commit_files(&lab, "fix/two", "fix/one", &[("fix-two.txt", "two\n")]);
    for bookmark in ["side/line", "fix/one"] {
        lab.jj_work(["bookmark", "delete", bookmark]);
    }
    lab.jj_work(["bookmark", "set", "integration", "-r", p.as_str()]);
    assert_eq!(publish(&lab), p, "fixture: P is the published commit");
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", p.as_str()]);
    if merge_published {
        lab.jj_work(["tag", "set", "v1.0.0-int.0", "-r", m.as_str()]);
    }
    (lab, home, w0, m, p)
}

#[test]
fn at_records_a_published_release_of_commits_with_a_merge_among_them_on_the_recorded_cut() {
    // Given: [`commits_through_a_merge_on_the_first_cut`], M unpublished.
    let (lab, home, w0, m, p) = commits_through_a_merge_on_the_first_cut(false);
    let before = entries(&home).len();

    // When: `cut --at P` runs.
    let at_p = knives_release(&lab, &home, &["cut", "--at", p.as_str()]);
    let out = both(&at_p);

    // Then: P is recorded as one cut event at P whose one recorded parent is
    // W0, labelled as the carrier; its text says commits with merges among
    // them are on W0, and their change over W0, the side line's file and
    // both plain commits' files, is held as a fix by hand. M is named by no
    // `cut --at` and recorded by no event.
    assert_ne!(at_p.status.code(), Some(3), "{out}");
    assert!(
        !out.contains(&format!("knives release cut --at {}", m.short())),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before + 1, "{out}");
    let event = newest_event(&home);
    assert!(
        event
            .text
            .starts_with(&format!("cut integration as {} ", p.short())),
        "{event:?}"
    );
    assert!(
        event.text.contains(&format!(
            "with 0 parent(s): commits, merges among them, on {}, whose change over it is held \
             as a fix by hand in 3 file(s): ",
            w0.short()
        )),
        "{event:?}"
    );
    let mut fixed: Vec<&str> = event
        .fix_files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    fixed.sort_unstable();
    assert_eq!(
        fixed,
        ["fix-one.txt", "fix-two.txt", "side.txt"],
        "{event:?}"
    );
    assert_eq!(event.parents.len(), 1, "{event:?}");
    assert!(records_carrier(&event, &w0), "{event:?}");
    assert!(
        entries(&home)
            .iter()
            .all(|entry| entry.evidence.first().map(String::as_str) != Some(m.as_str())),
        "an event records M"
    );
    assert_eq!(
        knives::release_model::last_recorded_cut(&entries(&home), Some("integration"))
            .map(|cut| cut.commit),
        Some(p.clone()),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "{} is a release of commits, merges among them, on integration's recorded write {}",
            p.short(),
            w0.short()
        )),
        "{out}"
    );
}

#[test]
fn at_refuses_commits_on_a_published_merge_that_no_event_records() {
    // Given: [`commits_through_a_merge_on_the_first_cut`], a tag on M: a
    // release published on W0 and never recorded.
    let (lab, home, w0, m, p) = commits_through_a_merge_on_the_first_cut(true);
    let before = entries(&home).len();

    // When: `cut --at P` runs.
    let at_p = knives_release(&lab, &home, &["cut", "--at", p.as_str()]);
    let out = both(&at_p);

    // Then: it is refused, names M and the tag that publishes it, and the
    // `cut --at` that records M first; nothing is written.
    assert_eq!(at_p.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "{} is in {}'s history and not in {}'s, and tag v1.0.0-int.0 names it",
            m.short(),
            p.short(),
            w0.short()
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!("knives release cut --at {}", m.short())),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn at_refuses_commits_on_a_plain_commit_a_published_note_names() {
    // Given: [`commits_through_a_merge_on_the_first_cut`], M unpublished, and
    // a `record: published` note of `integration` naming `c1`, the commit of
    // one parent on M under P: a release published and never recorded.
    let (lab, home, w0, _, p) = commits_through_a_merge_on_the_first_cut(false);
    let c1 = release_parents(&lab, p.as_str())[0].clone();
    let noted = lab::knives(
        &lab,
        &home,
        &[
            "notch",
            "integration",
            "-m",
            "record: published as v1.0.0-int.0",
            "--evidence",
            c1.as_str(),
            "--repo",
            "demo",
        ],
    );
    assert!(noted.status.success(), "fixture: {}", both(&noted));
    let before = entries(&home).len();

    // When: `cut --at P` runs.
    let at_p = knives_release(&lab, &home, &["cut", "--at", p.as_str()]);
    let out = both(&at_p);

    // Then: it is refused, names `c1` and the note that publishes it, and
    // the `cut --at` that records `c1` first; nothing is written.
    assert_eq!(at_p.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "{} is in {}'s history and not in {}'s, and a `record: published` note of \
             integration names it",
            c1.short(),
            p.short(),
            w0.short()
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!("knives release cut --at {}", c1.short())),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn at_records_commits_through_a_merge_whose_side_line_a_tag_names_off_the_release() {
    // Given: [`commits_through_a_merge_on_the_first_cut`], M unpublished, and
    // a tag on the side line's commit, which holds no write of
    // `integration`, as an upstream release a side line brings in does.
    let (lab, home, w0, m, p) = commits_through_a_merge_on_the_first_cut(false);
    let side = release_parents(&lab, m.as_str())[1].clone();
    assert_ne!(side, w0, "fixture: the side line is M's second parent");
    lab.jj_work(["tag", "set", "v0.9.0", "-r", side.as_str()]);
    let before = entries(&home).len();

    // When: `cut --at P` runs.
    let at_p = knives_release(&lab, &home, &["cut", "--at", p.as_str()]);
    let out = both(&at_p);

    // Then: the tag names no release of `integration`: P is recorded as one
    // cut event at P whose carrier is W0.
    assert_ne!(at_p.status.code(), Some(3), "{out}");
    assert_eq!(entries(&home).len(), before + 1, "{out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&p.as_str().to_owned()),
        "{event:?}"
    );
    assert!(records_carrier(&event, &w0), "{event:?}");
    assert!(
        event
            .text
            .contains(&format!("commits, merges among them, on {}", w0.short())),
        "{event:?}"
    );
}

#[test]
fn at_refuses_commits_whose_history_holds_two_recorded_writes_neither_holds() {
    // Given: W0, a cut of `feat/alpha`, pushed; W1, an `include` of
    // `feat/beta` over it, recorded and never pushed, which composes its
    // members afresh and so does not hold W0; then M, a merge by hand of W0
    // and W1, and P, a commit of one parent on M, published and tagged.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "fixture: {}", both(&first));
    let w0 = publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let include = knives_release(&lab, &home, &["include", "feat/beta"]);
    assert!(include.status.success(), "fixture: {}", both(&include));
    let w1 = commit_at(&lab, "integration");
    let opened = knives::jj::Repo::open(lab.work_path()).expect("open work repo");
    assert!(
        !opened.is_ancestor(&w0, &w1).expect("W0 under W1"),
        "fixture: W1 does not hold W0"
    );
    let m = compose(&lab, &[w0.as_str(), w1.as_str()], |_| {});
    let p = commit_files(&lab, "fix/one", m.as_str(), &[("fix-one.txt", "one\n")]);
    lab.jj_work(["bookmark", "set", "integration", "-r", p.as_str()]);
    assert_eq!(publish(&lab), p, "fixture: P is the published commit");
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", p.as_str()]);
    let before = entries(&home).len();

    // When: `cut --at P` runs.
    let at_p = knives_release(&lab, &home, &["cut", "--at", p.as_str()]);
    let out = both(&at_p);

    // Then: it is refused, naming both writes as ones no other write in P's
    // history holds; nothing is written.
    assert_eq!(at_p.status.code(), Some(3), "{out}");
    let refusal = out
        .lines()
        .find(|line| line.contains("refusing to cut integration"))
        .unwrap_or_default();
    assert!(
        refusal.contains(&format!(
            "{}'s history holds integration's recorded writes ",
            p.short()
        )) && refusal.contains("none of which holds the others")
            && refusal.contains(w0.short())
            && refusal.contains(w1.short()),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_later_cut_holds_the_change_of_commits_with_a_merge_among_them() {
    // Given: [`commits_through_a_merge_on_the_first_cut`], P recorded with
    // `cut --at P`; then Q published by hand as a merge of P and `feat/beta`
    // that deletes `side.txt`, which only the side line that M merged adds.
    let (lab, home, _, _, p) = commits_through_a_merge_on_the_first_cut(false);
    let at_p = knives_release(&lab, &home, &["cut", "--at", p.as_str()]);
    assert_ne!(at_p.status.code(), Some(3), "fixture: {}", both(&at_p));
    lab.branch("feat/beta", "beta.txt", "beta\n");
    compose(&lab, &[p.as_str(), "feat/beta"], |work| {
        std::fs::remove_file(work.join("side.txt")).expect("remove side.txt");
    });
    publish(&lab);
    let before = entries(&home).len();

    // When: a plain cut runs.
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: the change of P's commits, the side line's file among it, is held
    // file by file, as an adopt's fix by hand is: the cut is refused, names
    // `side.txt`, and writes nothing.
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("side.txt"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn an_include_over_a_recorded_release_of_commits_with_a_merge_among_them_composes_on_it() {
    // Given: [`commits_through_a_merge_on_the_first_cut`], P recorded with
    // `cut --at P`; then `feat/beta`.
    let (lab, home, _, m, p) = commits_through_a_merge_on_the_first_cut(false);
    let at_p = knives_release(&lab, &home, &["cut", "--at", p.as_str()]);
    assert_ne!(at_p.status.code(), Some(3), "fixture: {}", both(&at_p));
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (alpha, beta) = (commit_at(&lab, "feat/alpha"), commit_at(&lab, "feat/beta"));

    // When: the plan is read.
    let plan = knives_release(&lab, &home, &[]);
    let out = both(&plan);

    // Then: it lists P, labelled as the carrier, as the one parent of the
    // composition, and names no commit under it.
    assert!(
        out.contains(&format!(
            "{}  integration earlier write (carrier, not a member)",
            p.short()
        )),
        "{out}"
    );
    assert!(!out.contains(m.short()), "{out}");

    // When: `include feat/beta` runs over P.
    let include = knives_release(&lab, &home, &["include", "feat/beta"]);
    let out = both(&include);

    // Then: it is written on P, read as the carrier, and `feat/beta`; the
    // new commit holds the change of every commit under P and W0's member.
    assert!(include.status.success(), "{out}");
    assert_eq!(
        release_parents(&lab, "integration"),
        [p.clone(), beta.clone()],
        "{out}"
    );
    for file in [
        "side.txt",
        "fix-one.txt",
        "fix-two.txt",
        "alpha.txt",
        "beta.txt",
    ] {
        assert!(has_file(&lab, "integration", file), "{file}: {out}");
    }
    let written = commit_at(&lab, "integration");

    // When: it is published, and a plain cut runs.
    assert_eq!(publish(&lab), written, "fixture: the include is published");
    let cut = knives_release(&lab, &home, &["cut"]);
    let out = both(&cut);

    // Then: it is recorded as one cut event at the new commit, with P as its
    // carrier and `feat/beta` and `feat/alpha` among its members.
    assert_ne!(cut.status.code(), Some(3), "{out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&written.as_str().to_owned()),
        "{out}"
    );
    assert!(records_carrier(&event, &p), "{event:?}");
    assert!(records_member(&event, &beta), "{event:?}");
    assert!(records_member(&event, &alpha), "{event:?}");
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
    // Given: W0, a cut of `feat/alpha`, pushed; M, a merge of W0 and
    // `feat/beta` published at `integration@origin` and tagged, a release
    // that no event records; then two commits of one parent each on M,
    // published at `integration@origin` and tagged at the tip. A merge that
    // no tag and no `record: published` note names is walked through
    // instead
    // ([`at_records_a_published_release_of_commits_with_a_merge_among_them_on_the_recorded_cut`]).
    let (lab, home, merge) = unrecorded_release_over_the_first_cut();
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", merge.as_str()]);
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

#[test]
fn an_unproven_drop_does_not_repeat_a_given_loss_reason() {
    let (lab, home, _, [_, _, _]) = older_include_over_a_kept_member(false);
    lab.branch("feat/x", "x.txt", "x\n");
    let x = commit_at(&lab, "feat/x");
    let included = knives_release(&lab, &home, &["include", "feat/x"]);
    assert!(
        included.status.success(),
        "fixture include: {}",
        both(&included)
    );
    let dropped = knives_release(&lab, &home, &["drop", "feat/x", "--why", "withdrawn"]);
    assert!(dropped.status.success(), "fixture drop: {}", both(&dropped));
    let reference = recipe_publish(&lab, &home);
    lab.branch("feat/control", "control.txt", "control\n");
    let target = compose(&lab, &[reference.as_str(), "feat/control"], |work| {
        std::fs::write(work.join("gamma.txt"), "gamma one\n").expect("delete gamma two");
    });
    assert_eq!(publish(&lab), target);
    let clone = fresh_clone(&lab, "unproven-with-loss");
    lab.push_branch("feat/x");
    let repo = knives::jj::Repo::open(&clone).expect("open independent clone");
    assert!(
        repo.resolve_commit(x.as_str()).is_err(),
        "fixture must not hold feat/x"
    );
    let before = entries(&home);
    let without = release_in(&lab, &home, &clone, &["cut", "--at", target.as_str()]);
    let without_text = both(&without);
    assert_eq!(without.status.code(), Some(3), "{without_text}");
    assert!(
        without_text.contains("nothing proves the drop"),
        "{without_text}"
    );
    assert!(without_text.contains("gamma two"), "{without_text}");
    assert!(
        without_text.contains("re-run with --allow-loss"),
        "{without_text}"
    );
    let with = release_in(
        &lab,
        &home,
        &clone,
        &[
            "cut",
            "--at",
            target.as_str(),
            "--allow-loss",
            "gamma two was withdrawn",
        ],
    );
    let with_text = both(&with);
    assert_eq!(with.status.code(), Some(3), "{with_text}");
    assert!(with_text.contains("nothing proves the drop"), "{with_text}");
    assert!(with_text.contains("gamma two"), "{with_text}");
    assert!(
        !with_text.contains("re-run with --allow-loss"),
        "{with_text}"
    );
    assert!(
        !with_text.contains("the undecided fix still refuses"),
        "{with_text}"
    );
    assert_eq!(entries(&home), before, "{with_text}");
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

/// `packages/coding-agent/CHANGELOG.md` from cybermonklabs/oh-my-pi's
/// f9f5a05598df cut, b5b2d8d96885 reference and related commits, including
/// the adopt's automerged baseline. Each copy omits the same unrelated
/// example line for the public leak check. Hash the resulting bytes before
/// using them.
fn hand_fix_f9_fixture(name: &str, expected_blob: &str) -> String {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    let content = match name {
        "base" => include_str!("fixtures/hand-fix-f9f5a055/base.md"),
        "member" => include_str!("fixtures/hand-fix-f9f5a055/member.md"),
        "adopt-base" => include_str!("fixtures/hand-fix-f9f5a055/adopt-base.md"),
        "actual-adopt-base" => include_str!("fixtures/hand-fix-f9f5a055/actual-adopt-base.md"),
        "adopt" => include_str!("fixtures/hand-fix-f9f5a055/adopt.md"),
        "reference" => include_str!("fixtures/hand-fix-f9f5a055/reference.md"),
        "cut" => include_str!("fixtures/hand-fix-f9f5a055/cut.md"),
        _ => panic!("unknown historical fixture: {name}"),
    };
    let mut hash = Command::new("git")
        .args(["hash-object", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("hash historical changelog");
    hash.stdin
        .take()
        .expect("hash stdin")
        .write_all(content.as_bytes())
        .expect("send historical bytes");
    let hash = hash.wait_with_output().expect("finish blob hash");
    assert!(hash.status.success(), "{hash:?}");
    assert_eq!(String::from_utf8_lossy(&hash.stdout).trim(), expected_blob);
    content.to_owned()
}

struct F9History {
    lab: Lab,
    home: tempfile::TempDir,
    cut: CommitId,
    before_adopt: CommitId,
    adopt: CommitId,
    reference: CommitId,
    member: CommitId,
    other_from_base: CommitId,
    other_from_reference: CommitId,
}

/// Rebuild the real file values on synthetic commits. The three non-carrier
/// parents have the same file changes against their bases as the real cut.
#[allow(
    clippy::too_many_lines,
    reason = "the fixture constructs one complete historical release"
)]
fn hand_fix_f9_case((cut_file, change_moved_line): (&str, bool)) -> F9History {
    const PATH: &str = "packages/coding-agent/CHANGELOG.md";
    let intermediate = hand_fix_f9_fixture("base", "5784d37ca382edbe0ee29bf9c59f181104a76186");
    let mut member = hand_fix_f9_fixture("member", "1221bac523cf01e4d6975055c1bfb130736727a1");
    let base_file = hand_fix_f9_fixture("adopt-base", "50f188daebf68350f2ad2b7cb0709877403994ee");
    let actual_adopt_base = hand_fix_f9_fixture(
        "actual-adopt-base",
        "06ffb52da5f220cc0f23753d2833ab4ef71a837e",
    );
    let adopted = hand_fix_f9_fixture("adopt", "ad5a9ba11caa3e3c47edd4d1ff75236f2f52b261");
    let reference = hand_fix_f9_fixture("reference", "ea2ad846fda75d665d4bb2dda7f89d3fa33d2220");
    let actual_cut = hand_fix_f9_fixture("cut", "512df8c75a0f1a3d86148f8e1415ffdf8b6ad7b4");
    let context = "- Context hooks allocate less memory when processing long conversations without changing their message isolation\n";
    assert_eq!(reference.matches(context).count(), 1);
    assert_eq!(reference.replacen(context, "", 1), actual_cut);
    assert_eq!(git_merge_file(&reference, &base_file, &member).0, Some(1));
    if change_moved_line {
        let old = "`SqlSessionStorage` on PostgreSQL runs every transaction";
        let new = "`SqlSessionStorage` on PostgreSQL changes every transaction";
        assert_eq!(member.matches(old).count(), 1);
        member = member.replacen(old, new, 1);
    }
    let lab = Lab::new();
    lab.jj_work(["new", "-r", "main@origin", "-m", "historical base"]);
    std::fs::create_dir_all(lab.work_path().join("packages/coding-agent")).expect("create path");
    std::fs::write(lab.work_path().join(PATH), &base_file).expect("write historical base");
    lab.jj_work(["new", "-m", "feat/alpha"]);
    let base =
        CommitId::new(lab.jj_work_output(["log", "--no-graph", "-r", "@-", "-T", "commit_id"]));
    std::fs::write(lab.work_path().join(PATH), &actual_adopt_base)
        .expect("write actual automerge baseline");
    std::fs::write(lab.work_path().join("alpha.txt"), "alpha\n").expect("write alpha");
    lab.jj_work(["bookmark", "create", "feat/alpha", "-r", "@"]);
    lab.jj_work(["new", "-r", base.as_str(), "-m", "feat/beta"]);
    std::fs::write(lab.work_path().join("beta.txt"), "beta\n").expect("write beta");
    lab.jj_work(["bookmark", "create", "feat/beta", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(went_ahead(&first), "fixture first cut: {}", both(&first));
    let before_adopt = commit_at(&lab, "integration");
    lab::edit_by_hand(&lab, "integration", &[(PATH, &adopted)]);
    let adopt = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "resolve by hand"],
    );
    assert!(adopt.status.success(), "fixture adopt: {}", both(&adopt));
    let adopt = publish(&lab);
    lab.branch("feat/delta", "delta.txt", "delta\n");
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(
        included.status.success(),
        "fixture include: {}",
        both(&included)
    );
    lab::edit_by_hand(&lab, "integration", &[(PATH, &reference)]);
    let later = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "reference additions"],
    );
    assert!(
        later.status.success(),
        "fixture reference: {}",
        both(&later)
    );
    let a2 = recipe_publish(&lab, &home);
    assert_eq!(lab::file_at_revision(&lab, a2.as_str(), PATH), reference);
    let member_parent = commit_files(&lab, "feat/gamma", base.as_str(), &[(PATH, &intermediate)]);
    let member = commit_files(
        &lab,
        "feat/gamma",
        member_parent.as_str(),
        &[(PATH, &member)],
    );
    // f9's b4881bc02f4e changes this file from 34ab001f5330.
    // d9788071bf6e has the same file as 34ab001f5330, and
    // 6919bebfd33e has the same file as its base 919c8ff85574.
    let other_from_base = commit_on(&lab, "feat/other-base", base.as_str(), "other-base.txt");
    let other_from_reference = commit_on(
        &lab,
        "feat/other-reference",
        a2.as_str(),
        "other-reference.txt",
    );
    let p2 = compose(
        &lab,
        &[
            a2.as_str(),
            member.as_str(),
            other_from_base.as_str(),
            other_from_reference.as_str(),
        ],
        |work| {
            std::fs::write(work.join(PATH), cut_file).expect("resolve historical conflict");
        },
    );
    assert_eq!(publish(&lab), p2);
    F9History {
        lab,
        home,
        cut: p2,
        before_adopt,
        adopt,
        reference: a2,
        member,
        other_from_base,
        other_from_reference,
    }
}

fn hand_fix_f9_cut(
    cut_file: &str,
    change_moved_line: bool,
    allow_loss: bool,
) -> (
    std::process::Output,
    Vec<knives::ledger::Entry>,
    CommitId,
    CommitId,
) {
    let F9History {
        lab,
        home,
        cut: p2,
        adopt,
        ..
    } = hand_fix_f9_case((cut_file, change_moved_line));
    let before = entries(&home);
    let mut args = vec!["cut", "--at", p2.as_str()];
    if allow_loss {
        args.extend(["--allow-loss", "the member intentionally deleted the line"]);
    }
    let output = knives_release(&lab, &home, &args);
    let after = entries(&home);
    if went_ahead(&output) {
        assert_eq!(after.len(), before.len() + 1, "{}", both(&output));
    } else {
        assert_eq!(after, before, "{}", both(&output));
    }
    (output, after, p2, adopt)
}

#[test]
fn the_real_f9f5_cut_refuses_an_unproved_synthetic_baseline() {
    let cut = hand_fix_f9_fixture("cut", "512df8c75a0f1a3d86148f8e1415ffdf8b6ad7b4");
    let (output, _, cut_id, adopt) = hand_fix_f9_cut(&cut, false, true);
    assert_eq!(output.status.code(), Some(3), "{}", both(&output));
    assert!(
        both(&output).contains(&format!("adopt {}", adopt.short())),
        "{}",
        both(&output)
    );
    let out = both(&output);
    assert!(out.contains("undecided"), "{out}");
    // The refusal names the cause it hit: the members' changes conflict in
    // every order, and the cut does not read their placements, because the
    // adopt's baseline is the write it replaced rebuilt on its members,
    // which no commit holds, so the changing member's base has no proved
    // line origins.
    assert!(
        out.contains(
            "its members' changes conflict in every order, and the cut does not read their \
             placements, since the origins of their lines are not proved: feat/gamma's base "
        ),
        "{out}"
    );
    assert!(
        out.contains("cannot be traced to the adopt's baseline, the write "),
        "{out}"
    );
    assert!(
        out.contains(" rebuilt on its members, which no commit holds"),
        "{out}"
    );
    // And: the refusal names the decision record that settles it, with the
    // cut's full commit and the file filled in.
    assert!(
        out.contains(&format!(
            "`knives release decide integration --at {} --path {F9_PATH} --evidence <link>`",
            cut_id.as_str()
        )),
        "{out}"
    );
    assert!(out.contains("--allow-drop does not settle this"), "{out}");
}

/// A graph-certified hand fix: the adopt inserts `fix` after `a` in
/// `notes.txt`, the one member deletes `b` from the same base commit, and the
/// cut holds both. The member base is the adopt's recorded baseline commit,
/// and no member order merges cleanly. The adopt, the member, the cut and
/// their shared base.
fn graph_certified_hand_fix(lab: &Lab) -> [CommitId; 4] {
    let root = commit_at(lab, "main@origin");
    let base = commit_files(
        lab,
        "proof/base",
        root.as_str(),
        &[("notes.txt", "a\nb\nc\nd\n")],
    );
    let adopt = commit_files(
        lab,
        "proof/adopt",
        base.as_str(),
        &[("notes.txt", "a\nfix\nb\nc\nd\n")],
    );
    let member = commit_files(
        lab,
        "proof/member",
        base.as_str(),
        &[("notes.txt", "a\nc\nd\n")],
    );
    let held = commit_files(
        lab,
        "proof/cut",
        base.as_str(),
        &[("notes.txt", "a\nfix\nc\nd\n")],
    );
    [adopt, member, held, base]
}

#[test]
fn a_graph_certified_member_base_carries_the_unique_hand_fix() {
    use knives::jj::{self, ReferenceHold, ResolutionBaseline, Undecided};
    let lab = Lab::new();
    let [adopt, member, held, base] = graph_certified_hand_fix(&lab);
    let repo = jj::Repo::open(lab.work_path()).expect("open repo");
    let members = [("proof/member".to_owned(), member)];
    let ordinary = repo
        .reference_hold(
            &held,
            (&adopt, &members),
            ("notes.txt", (&adopt, ResolutionBaseline::Written(&base))),
        )
        .expect("read ordinary fix");
    assert!(
        matches!(
            ordinary,
            ReferenceHold::Undecided(Undecided::NoCleanOrder(_))
        ),
        "{ordinary:?}"
    );
    let result = repo
        .cut_reference_hold(
            &held,
            (&adopt, &members),
            ("notes.txt", (&adopt, ResolutionBaseline::Written(&base))),
        )
        .expect("read graph-certified fix");
    assert!(matches!(result, ReferenceHold::Carried), "{result:?}");
}

/// The cut hold of `notes.txt` where the adopt, each member and the cut are
/// commits on one base commit, the adopt's recorded baseline, so every
/// member's origins are graph-certified: `base` there, `adopt` the adopt's
/// file, `members` each member's file, named `proof/m0`, `proof/m1`, and so
/// on, and `cut` the cut's.
fn certified_cut_hold(
    base: &str,
    adopt: &str,
    members: &[&str],
    cut: &str,
) -> knives::jj::ReferenceHold {
    cut_hold_on_one_base((base, adopt, members, cut), false)
}

/// [`certified_cut_hold`], with the adopt measured against the automerge of
/// the base commit, which no commit holds, where `automerge` says so.
fn cut_hold_on_one_base(
    (base, adopt, members, cut): (&str, &str, &[&str], &str),
    automerge: bool,
) -> knives::jj::ReferenceHold {
    use knives::jj::{self, ResolutionBaseline};
    let lab = Lab::new();
    let root = commit_at(&lab, "main@origin");
    let file = |name: &str, on: &CommitId, text: &str| {
        commit_files(&lab, name, on.as_str(), &[("notes.txt", text)])
    };
    let base = file("proof/base", &root, base);
    let adopt = file("proof/adopt", &base, adopt);
    let members: Vec<(String, CommitId)> = members
        .iter()
        .enumerate()
        .map(|(index, text)| {
            let name = format!("proof/m{index}");
            let commit = file(&name, &base, text);
            (name, commit)
        })
        .collect();
    let held = file("proof/cut", &base, cut);
    let repo = jj::Repo::open(lab.work_path()).expect("open repo");
    let parents = [base.clone()];
    let baseline = if automerge {
        ResolutionBaseline::Automerge(&parents)
    } else {
        ResolutionBaseline::Written(&base)
    };
    repo.cut_reference_hold(&held, (&adopt, &members), ("notes.txt", (&adopt, baseline)))
        .expect("read cut on one base")
}

#[test]
fn a_cut_reads_the_files_shape_before_member_origins() {
    use knives::jj::{OriginGap, ReferenceHold, Undecided};
    // Two members insert a line between the same two lines; a leading NUL
    // line makes every value binary, which the cut-only proof never reads.
    let hold = |prefix: &str, automerge: bool| {
        let with = |text: &str| format!("{prefix}{text}");
        cut_hold_on_one_base(
            (
                &with("a\nb\n"),
                &with("a\nb\nfix\n"),
                &[&with("a\nx\nb\n"), &with("a\ny\nb\n")],
                &with("a\ny\nx\nb\nfix\n"),
            ),
            automerge,
        )
    };
    let text_automerge = hold("", true);
    let ReferenceHold::Undecided(Undecided::UnprovenOrigin(_, origin)) = &text_automerge else {
        panic!("{text_automerge:?}");
    };
    assert_eq!(origin.gap, OriginGap::Automerge, "{text_automerge:?}");
    for automerge in [true, false] {
        let binary = hold("\0\n", automerge);
        assert!(
            matches!(binary, ReferenceHold::Undecided(Undecided::NoCleanOrder(_))),
            "automerge {automerge}: {binary:?}"
        );
    }
}

#[test]
fn a_certified_cut_names_the_cause_of_an_undecided_fix() {
    use knives::jj::{Placements, ReferenceHold, Undecided};
    let both = || vec!["proof/m0".to_owned(), "proof/m1".to_owned()];
    // Two members insert a line between the same two lines. Once `x` is in,
    // `y` fits on either side of it, so one member order gives two files.
    assert_eq!(
        certified_cut_hold(
            "a\nb\n",
            "a\nb\nfix\n",
            &["a\nx\nb\n", "a\ny\nb\n"],
            "a\ny\nx\nb\nfix\n"
        ),
        ReferenceHold::Undecided(Undecided::Placements(
            both(),
            Placements {
                order: both(),
                line: 2,
                placed: Some("x\n".to_owned()),
                held: Some("y\n".to_owned()),
                matched: Some(both()),
                exhaustive: false,
            }
        ))
    );
    // One member, one placement, and a cut line that neither side holds.
    assert_eq!(
        certified_cut_hold(
            "a\nb\nc\nd\n",
            "a\nfix\nb\nc\nd\n",
            &["a\nc\nd\n"],
            "a\nfix\nc\nforeign\nd\n"
        ),
        ReferenceHold::Undecided(Undecided::Placements(
            vec!["proof/m0".to_owned()],
            Placements {
                order: vec!["proof/m0".to_owned()],
                line: 4,
                placed: Some("d\n".to_owned()),
                held: Some("foreign\n".to_owned()),
                matched: None,
                exhaustive: true,
            }
        ))
    );
    // Each member deletes the other's context: no placement completes.
    assert_eq!(
        certified_cut_hold(
            "a\nb\nc\nd\n",
            "a\nfix\nb\nc\nd\n",
            &["a\nc\nd\n", "a\nb\nd\n"],
            "a\nfix\nd\n"
        ),
        ReferenceHold::Undecided(Undecided::NoCleanOrder(both()))
    );
}

/// The cut hold of `notes.txt` where the adopt is a commit on the base
/// commit, its recorded baseline, and the file's reference; each member a
/// commit on the adopt, named `proof/m0`, `proof/m1`, and so on; and the cut
/// a commit on the base: `base`, `adopt`, `members` and `cut` are their
/// files.
fn cut_hold_on_the_adopt(
    (base, adopt, members, cut): (&str, &str, &[&str], &str),
) -> knives::jj::ReferenceHold {
    use knives::jj::{self, ResolutionBaseline};
    let lab = Lab::new();
    let root = commit_at(&lab, "main@origin");
    let file = |name: &str, on: &CommitId, text: &str| {
        commit_files(&lab, name, on.as_str(), &[("notes.txt", text)])
    };
    let base = file("proof/base", &root, base);
    let adopt = file("proof/adopt", &base, adopt);
    let members: Vec<(String, CommitId)> = members
        .iter()
        .enumerate()
        .map(|(index, text)| {
            let name = format!("proof/m{index}");
            let commit = file(&name, &adopt, text);
            (name, commit)
        })
        .collect();
    let held = file("proof/cut", &base, cut);
    let repo = jj::Repo::open(lab.work_path()).expect("open repo");
    let baseline = ResolutionBaseline::Written(&base);
    repo.cut_reference_hold(&held, (&adopt, &members), ("notes.txt", (&adopt, baseline)))
        .expect("read cut on the adopt")
}

/// Assert that `hold` charges lost lines of the fix in `notes.txt` to
/// exactly the members `charged` names, in that order, and that the lines
/// charged to each hold each text of `texts` and none of `kept`. Returns
/// the losses.
fn assert_charged<'h>(
    hold: &'h knives::jj::ReferenceHold,
    charged: &[&str],
    texts: &[&str],
    kept: &[&str],
) -> &'h [knives::jj::FixLineLoss] {
    let knives::jj::ReferenceHold::Lost(losses) = hold else {
        panic!("not lost: {hold:?}");
    };
    let members: Vec<&str> = losses.iter().map(|loss| loss.member.as_str()).collect();
    assert_eq!(members, charged, "{hold:?}");
    for loss in losses {
        assert!(
            loss.lines.iter().all(|lost| lost.path == "notes.txt"),
            "{hold:?}"
        );
        let lines: Vec<&str> = loss
            .lines
            .iter()
            .filter_map(|lost| lost.text.as_deref())
            .collect();
        for text in texts {
            assert!(lines.contains(text), "{text}: {hold:?}");
        }
        for text in kept {
            assert!(!lines.contains(text), "{text}: {hold:?}");
        }
    }
    losses
}

#[test]
fn a_member_that_reverts_a_fix_by_hand_loses_the_fix_line() {
    use knives::own_lines::LostKind;
    // Given: the baseline `old`, `s`; the adopt changes `old` to `new`; the
    // one member, a commit on the adopt, changes `new` back to `old`; the
    // cut holds the member's file, which the one clean order gives.
    let hold = cut_hold_on_the_adopt(("old\ns\n", "new\ns\n", &["old\ns\n"], "old\ns\n"));

    // Then: the fix's line is lost, charged to the member whose own commit
    // changed it, as a member's line is read: the added `new` lacked and
    // the removed `old` put back, each at line 1; the fix is not carried.
    let losses = assert_charged(&hold, &["proof/m0"], &["new", "old"], &["s"]);
    let lines: Vec<(LostKind, Option<u32>, Option<&str>)> = losses[0]
        .lines
        .iter()
        .map(|lost| (lost.kind, lost.line, lost.text.as_deref()))
        .collect();
    assert_eq!(
        lines,
        [
            (LostKind::Added, Some(1), Some("new")),
            (LostKind::Removed, Some(1), Some("old")),
        ],
        "{hold:?}"
    );
}

#[test]
fn a_member_that_reverts_a_fix_line_beside_its_own_change_loses_it() {
    // Given (reviewer case A): the adopt changes `old` to `new`; the member,
    // on the adopt, puts `old` back and changes `c` to `C`.
    let hold = cut_hold_on_the_adopt((
        "a\nold\nc\nd\ne\n",
        "a\nnew\nc\nd\ne\n",
        &["a\nold\nC\nd\ne\n"],
        "a\nold\nC\nd\ne\n",
    ));

    // Then: `new` is lost, charged to the member.
    assert_charged(&hold, &["proof/m0"], &["new"], &["C"]);
}

#[test]
fn a_member_that_removes_one_line_of_a_fix_loses_that_line_alone() {
    // Given (reviewer case B): the adopt adds `L1` and `L2`; the member, on
    // the adopt, removes `L1` and keeps `L2`.
    let hold = cut_hold_on_the_adopt((
        "p\nq\nr\ns\nt\n",
        "p\nL1\nq\nr\ns\nL2\nt\n",
        &["p\nq\nr\ns\nL2\nt\n"],
        "p\nq\nr\ns\nL2\nt\n",
    ));

    // Then: `L1` is lost, charged to the member; `L2` is not.
    assert_charged(&hold, &["proof/m0"], &["L1"], &["L2"]);
}

#[test]
fn of_two_members_only_the_one_that_reverts_the_fix_is_charged() {
    // Given: two members on the adopt: `proof/m0` puts `old` back, and
    // `proof/m1` changes `e` to `E`; the cut holds both changes.
    let hold = cut_hold_on_the_adopt((
        "a\nold\nc\nd\ne\n",
        "a\nnew\nc\nd\ne\n",
        &["a\nold\nc\nd\ne\n", "a\nnew\nc\nd\nE\n"],
        "a\nold\nc\nd\nE\n",
    ));

    // Then: `new` is lost, charged to `proof/m0` alone.
    assert_charged(&hold, &["proof/m0"], &["new"], &["E"]);
}

#[test]
fn a_member_that_changes_the_line_next_to_a_fix_carries_it() {
    use knives::jj::ReferenceHold;
    // Given: the member, on the adopt, changes `s`, the line after the fix's
    // `new`, to `t`.
    let hold = cut_hold_on_the_adopt(("old\ns\n", "new\ns\n", &["new\nt\n"], "new\nt\n"));

    // Then: every line of the fix is in the cut, so the fix is carried.
    assert_eq!(hold, ReferenceHold::Carried);
}

#[test]
fn a_fix_line_that_no_member_changes_and_the_cut_lacks_is_lacked() {
    use knives::jj::ReferenceHold;
    // Given: the member, on the adopt, changes `e` to `E` and leaves the
    // fix's `new`; the cut holds `old` all the same.
    let hold = cut_hold_on_the_adopt((
        "a\nold\nc\nd\ne\n",
        "a\nnew\nc\nd\ne\n",
        &["a\nnew\nc\nd\nE\n"],
        "a\nold\nc\nd\nE\n",
    ));

    // Then: no member's commit changed the line, so it is no loss that
    // `--allow-loss` records: the cut lacks the fix.
    assert_eq!(hold, ReferenceHold::Lacked);
}

#[test]
fn a_member_rebuilt_on_the_other_side_of_a_resolved_conflict_carries_the_resolution() {
    use knives::jj::{self, ReferenceHold, ResolutionBaseline};
    // Given: C; P and Q, each a commit on C that changes `c`, to `x` and to
    // `y`; the adopt, a merge of P and Q resolved to `x` then `y`, measured
    // against their automerge, which conflicts; P2, P rebuilt on Q, which
    // holds the resolution and adds `E` before `7`. The members are P2 and
    // Q, and the cut is P2.
    let lab = Lab::new();
    let root = commit_at(&lab, "main@origin");
    let file = |name: &str, on: &CommitId, text: &str| {
        commit_files(&lab, name, on.as_str(), &[("notes.txt", text)])
    };
    let c = file("proof/c", &root, "1\n2\nc\n4\n5\n6\n7\n");
    let p = file("proof/p", &c, "1\n2\nx\n4\n5\n6\n7\n");
    let q = file("proof/q", &c, "1\n2\ny\n4\n5\n6\n7\n");
    lab.jj_work([
        "new",
        "-r",
        p.as_str(),
        "-r",
        q.as_str(),
        "-m",
        "proof/adopt",
    ]);
    std::fs::write(
        lab.work_path().join("notes.txt"),
        "1\n2\nx\ny\n4\n5\n6\n7\n",
    )
    .expect("resolve notes.txt");
    lab.jj_work(["bookmark", "set", "proof/adopt", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopt = commit_at(&lab, "proof/adopt");
    let p2 = file("proof/p2", &q, "1\n2\nx\ny\n4\n5\n6\nE\n7\n");
    let repo = jj::Repo::open(lab.work_path()).expect("open repo");
    let members = [
        ("proof/p2".to_owned(), p2.clone()),
        ("proof/q".to_owned(), q.clone()),
    ];
    let parents = [p, q];

    // When: the cut's hold of the adopt's fix in `notes.txt` is read.
    let hold = repo
        .cut_reference_hold(
            &p2,
            (&adopt, &members),
            (
                "notes.txt",
                (&adopt, ResolutionBaseline::Automerge(&parents)),
            ),
        )
        .expect("read the rebuilt member");

    // Then: P2 holds each line of the resolution, so the fix is carried,
    // although P2's own commit adds `x` again over Q.
    assert_eq!(hold, ReferenceHold::Carried);
}

/// A commit on `base` named `name` whose `notes.txt` is `text`, or that
/// deletes `notes.txt` where `text` is `None`; its bookmark `name` set
/// there; the working copy off it. Its commit.
fn notes_commit(lab: &Lab, name: &str, base: &str, text: Option<&str>) -> CommitId {
    let Some(text) = text else {
        lab.jj_work(["new", "-r", base, "-m", name]);
        std::fs::remove_file(lab.work_path().join("notes.txt")).expect("delete notes.txt");
        lab.jj_work(["bookmark", "set", name, "-r", "@", "--allow-backwards"]);
        lab.jj_work(["new", "-r", "main@origin"]);
        return commit_at(lab, name);
    };
    commit_files(lab, name, base, &[("notes.txt", text)])
}

/// The cut hold of `notes.txt` over a conflict resolved by hand: C, a
/// commit whose file is `c`; P and Q, each a commit on C whose file is `p`
/// and `q`, `None` for one that deletes it; the adopt, a merge of P and Q
/// whose file is `resolution`, measured against their automerge; and M, a
/// commit on the adopt whose file is `member`, `None` for one that deletes
/// it. The adopt is the file's reference, M the one member, and the cut M.
fn cut_hold_over_a_resolved_conflict(
    (c, p, q): (&str, Option<&str>, Option<&str>),
    (resolution, member): (&str, Option<&str>),
) -> knives::jj::ReferenceHold {
    use knives::jj::{self, ResolutionBaseline};
    let lab = Lab::new();
    let root = commit_at(&lab, "main@origin");
    let c = notes_commit(&lab, "proof/c", root.as_str(), Some(c));
    let p = notes_commit(&lab, "proof/p", c.as_str(), p);
    let q = notes_commit(&lab, "proof/q", c.as_str(), q);
    lab.jj_work([
        "new",
        "-r",
        p.as_str(),
        "-r",
        q.as_str(),
        "-m",
        "proof/adopt",
    ]);
    std::fs::write(lab.work_path().join("notes.txt"), resolution).expect("resolve notes.txt");
    lab.jj_work(["bookmark", "set", "proof/adopt", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopt = commit_at(&lab, "proof/adopt");
    let m = notes_commit(&lab, "proof/m", adopt.as_str(), member);
    let repo = jj::Repo::open(lab.work_path()).expect("open repo");
    let members = [("proof/m".to_owned(), m.clone())];
    let parents = [p, q];
    repo.cut_reference_hold(
        &m,
        (&adopt, &members),
        (
            "notes.txt",
            (&adopt, ResolutionBaseline::Automerge(&parents)),
        ),
    )
    .expect("read the cut over the resolution")
}

#[test]
fn a_member_that_edits_a_line_one_side_brought_in_cleanly_carries_the_resolution() {
    use knives::jj::ReferenceHold;
    // Given: P changes `c` to `x`; Q changes `c` to `y` and, cleanly, `7` to
    // `seven`, so their automerge conflicts at `c` alone; the adopt resolves
    // it to `x` then `y`; M, on the adopt, changes `seven` to `SEVEN`.
    let hold = cut_hold_over_a_resolved_conflict(
        (
            "1\n2\nc\n4\n5\n6\n7\n8\n",
            Some("1\n2\nx\n4\n5\n6\n7\n8\n"),
            Some("1\n2\ny\n4\n5\n6\nseven\n8\n"),
        ),
        (
            "1\n2\nx\ny\n4\n5\n6\nseven\n8\n",
            Some("1\n2\nx\ny\n4\n5\n6\nSEVEN\n8\n"),
        ),
    );

    // Then: `seven` came in through Q outside the conflict, so it is no line
    // of the fix, and M's edit of it leaves the fix carried.
    assert_eq!(hold, ReferenceHold::Carried);
}

#[test]
fn a_member_that_edits_a_line_beside_a_kept_modify_delete_carries_the_resolution() {
    use knives::jj::ReferenceHold;
    // Given: P changes `c` to `x`; Q deletes the file, so their automerge
    // conflicts over the whole file; the adopt keeps P's file; M, on the
    // adopt, changes `7`, a line P never touched, to `SEVEN`.
    let hold = cut_hold_over_a_resolved_conflict(
        (
            "1\n2\nc\n4\n5\n6\n7\n8\n",
            Some("1\n2\nx\n4\n5\n6\n7\n8\n"),
            None,
        ),
        (
            "1\n2\nx\n4\n5\n6\n7\n8\n",
            Some("1\n2\nx\n4\n5\n6\nSEVEN\n8\n"),
        ),
    );

    // Then: against the side with no file, the fix's lines are the adopt's
    // changes over C, its base, so `7` is none of them: the fix is carried.
    assert_eq!(hold, ReferenceHold::Carried);
}

#[test]
fn a_member_that_reverts_the_kept_edit_of_a_modify_delete_loses_that_fix_line() {
    use knives::own_lines::LostKind;
    let base = "1\n2\nc\n4\n5\n6\n7\n8\n";
    let kept = "1\n2\nx\n4\n5\n6\n7\n8\n";
    // Given: as above, but M, on the adopt, changes P's kept `x` back to C's
    // `c`.
    let reverted = cut_hold_over_a_resolved_conflict((base, Some(kept), None), (kept, Some(base)));

    // Then: the fix's lines over C are lost, the added `x` and the removed
    // `c` put back, each at line 3, charged to M.
    let losses = assert_charged(&reverted, &["proof/m"], &["x", "c"], &["7"]);
    let lines: Vec<(LostKind, Option<u32>, Option<&str>)> = losses[0]
        .lines
        .iter()
        .map(|lost| (lost.kind, lost.line, lost.text.as_deref()))
        .collect();
    assert_eq!(
        lines,
        [
            (LostKind::Added, Some(3), Some("x")),
            (LostKind::Removed, Some(3), Some("c")),
        ],
        "{reverted:?}"
    );

    // And: M that deletes the file again loses the fix's line too.
    let deleted = cut_hold_over_a_resolved_conflict((base, Some(kept), None), (kept, None));
    assert_charged(&deleted, &["proof/m"], &["x"], &["7"]);
}

/// [`cut_hold_over_a_resolved_conflict`], with the executable bit of each
/// commit's `notes.txt` set as `bits` says, for C, P, the adopt and M in
/// that order; Q deletes the file. Each commit's bit is written explicitly,
/// so a commit on one that has the bit clears it where its own bit is unset.
fn cut_hold_over_a_kept_modify_delete_with_bits(
    (c, p): (&str, &str),
    (resolution, member): (&str, &str),
    bits: [bool; 4],
) -> knives::jj::ReferenceHold {
    use knives::jj::{self, ResolutionBaseline};
    use std::os::unix::fs::PermissionsExt;
    let lab = Lab::new();
    let path = lab.work_path().join("notes.txt");
    let write = |text: &str, executable: bool| {
        std::fs::write(&path, text).expect("write notes.txt");
        let mode = if executable { 0o755 } else { 0o644 };
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
            .expect("set the executable bit");
    };
    let commit = |name: &str, parent: &CommitId, text: &str, executable: bool| {
        lab.jj_work(["new", "-r", parent.as_str(), "-m", name]);
        write(text, executable);
        lab.jj_work(["bookmark", "set", name, "-r", "@", "--allow-backwards"]);
        lab.jj_work(["new", "-r", "main@origin"]);
        commit_at(&lab, name)
    };
    let root = commit_at(&lab, "main@origin");
    let c = commit("proof/c", &root, c, bits[0]);
    let p = commit("proof/p", &c, p, bits[1]);
    let q = notes_commit(&lab, "proof/q", c.as_str(), None);
    lab.jj_work([
        "new",
        "-r",
        p.as_str(),
        "-r",
        q.as_str(),
        "-m",
        "proof/adopt",
    ]);
    write(resolution, bits[2]);
    lab.jj_work(["bookmark", "set", "proof/adopt", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopt = commit_at(&lab, "proof/adopt");
    let m = commit("proof/m", &adopt, member, bits[3]);
    let repo = jj::Repo::open(lab.work_path()).expect("open repo");
    let members = [("proof/m".to_owned(), m.clone())];
    let parents = [p, q];
    repo.cut_reference_hold(
        &m,
        (&adopt, &members),
        (
            "notes.txt",
            (&adopt, ResolutionBaseline::Automerge(&parents)),
        ),
    )
    .expect("read the cut over the resolution")
}

#[test]
fn a_member_that_clears_the_executable_bit_a_modify_delete_kept_loses_it() {
    use knives::own_lines::LostKind;
    let base = "1\n2\nc\n4\n5\n6\n7\n8\n";
    let kept = "1\n2\nx\n4\n5\n6\n7\n8\n";
    // Given: C's file has no executable bit; P, on C, changes `c` to `x`
    // and sets the bit; Q deletes the file; the adopt keeps P's file with
    // the bit; M, on the adopt, clears the bit and nothing else.
    let cleared = cut_hold_over_a_kept_modify_delete_with_bits(
        (base, kept),
        (kept, kept),
        [false, true, true, false],
    );

    // Then: against C, the base of the side with no file, the bit is a
    // change of the fix, so M's clearing of it is lost and charged to M.
    let knives::jj::ReferenceHold::Lost(losses) = &cleared else {
        panic!("not lost: {cleared:?}");
    };
    let lost: Vec<(&str, LostKind, Option<&str>)> = losses
        .iter()
        .flat_map(|loss| {
            loss.lines
                .iter()
                .map(|lost| (loss.member.as_str(), lost.kind, lost.text.as_deref()))
        })
        .collect();
    assert_eq!(
        lost,
        [("proof/m", LostKind::Mode, Some("executable yes"))],
        "{cleared:?}"
    );

    // And: an M that keeps the bit and edits `7`, a line P never touched,
    // still carries the fix.
    let edited = cut_hold_over_a_kept_modify_delete_with_bits(
        (base, kept),
        (kept, "1\n2\nx\n4\n5\n6\nSEVEN\n8\n"),
        [false, true, true, true],
    );
    assert_eq!(edited, knives::jj::ReferenceHold::Carried);
}

#[test]
fn a_member_that_edits_a_line_after_a_modify_delete_of_only_the_bit_carries_the_fix() {
    use knives::own_lines::LostKind;
    let base = "1\n2\nc\n4\n5\n6\n7\n8\n";
    // Given: C's file has no executable bit; P, on C, only sets the bit, so
    // P and C hold the same file and jj cancels them when it writes the
    // conflict; Q deletes the file; the adopt keeps P's file with the bit;
    // M, on the adopt, changes `7` and keeps the bit.
    let edited = cut_hold_over_a_kept_modify_delete_with_bits(
        (base, base),
        (base, "1\n2\nc\n4\n5\n6\nSEVEN\n8\n"),
        [false, true, true, true],
    );

    // Then: against C, the base of the side with no file, the fix changes
    // the bit alone, so M's edit of `7` leaves the fix carried.
    assert_eq!(edited, knives::jj::ReferenceHold::Carried);

    // And: an M that clears the bit loses the fix's one change.
    let cleared = cut_hold_over_a_kept_modify_delete_with_bits(
        (base, base),
        (base, base),
        [false, true, true, false],
    );
    let knives::jj::ReferenceHold::Lost(losses) = &cleared else {
        panic!("not lost: {cleared:?}");
    };
    let lost: Vec<(&str, LostKind, Option<&str>)> = losses
        .iter()
        .flat_map(|loss| {
            loss.lines
                .iter()
                .map(|lost| (loss.member.as_str(), lost.kind, lost.text.as_deref()))
        })
        .collect();
    assert_eq!(
        lost,
        [("proof/m", LostKind::Mode, Some("executable yes"))],
        "{cleared:?}"
    );
}

#[test]
fn a_member_that_edits_a_line_beside_a_kept_modify_delete_of_three_parents_carries_the_fix() {
    use knives::jj::{self, ReferenceHold, ResolutionBaseline};
    let base = "1\n2\nc\n4\n5\n6\n7\n8\n";
    let kept = "1\n2\nx\n4\n5\n6\n7\n8\n";
    // Given: C holds `notes.txt` and `y.txt`; R, on C, changes only `y.txt`;
    // Q, on C, deletes `notes.txt`; P, on C, changes `c` to `x` and `y.txt`.
    // The adopt merges R, Q and P in that order, keeps P's `notes.txt` and
    // resolves `y.txt`, so jj stores `notes.txt` with more terms than it
    // materializes. M, on the adopt, changes `7`, a line no side touched.
    let lab = Lab::new();
    let root = commit_at(&lab, "main@origin");
    let trunk = commit_files(
        &lab,
        "proof/c",
        root.as_str(),
        &[("notes.txt", base), ("y.txt", "y0\n")],
    );
    let leaves = commit_files(&lab, "proof/r", trunk.as_str(), &[("y.txt", "yR\n")]);
    let deletes = notes_commit(&lab, "proof/q", trunk.as_str(), None);
    let changes = commit_files(
        &lab,
        "proof/p",
        trunk.as_str(),
        &[("notes.txt", kept), ("y.txt", "yP\n")],
    );
    lab.jj_work([
        "new",
        "-r",
        leaves.as_str(),
        "-r",
        deletes.as_str(),
        "-r",
        changes.as_str(),
        "-m",
        "proof/adopt",
    ]);
    std::fs::write(lab.work_path().join("notes.txt"), kept).expect("resolve notes.txt");
    std::fs::write(lab.work_path().join("y.txt"), "yR\nyP\n").expect("resolve y.txt");
    lab.jj_work(["bookmark", "set", "proof/adopt", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopt = commit_at(&lab, "proof/adopt");
    let member = commit_files(
        &lab,
        "proof/m",
        adopt.as_str(),
        &[("notes.txt", "1\n2\nx\n4\n5\n6\nSEVEN\n8\n")],
    );
    let repo = jj::Repo::open(lab.work_path()).expect("open repo");
    let members = [("proof/m".to_owned(), member.clone())];
    let parents = [leaves, deletes, changes];
    let hold = repo
        .cut_reference_hold(
            &member,
            (&adopt, &members),
            (
                "notes.txt",
                (&adopt, ResolutionBaseline::Automerge(&parents)),
            ),
        )
        .expect("read the cut over the resolution");

    // Then: each side is read with its own term's executable bit, so `7`
    // is no line of the fix, and M's edit of it leaves the fix carried.
    assert_eq!(hold, ReferenceHold::Carried);
}

#[test]
fn a_member_that_edits_a_trunk_line_one_side_of_a_resolved_conflict_brought_in_is_recorded() {
    // Given: `shared.txt` on the trunk, T1; `feat/alpha` on T1 changes `one`
    // to `alpha`; the trunk then changes `five` to `five-trunk`, T2;
    // `feat/beta` on T2 changes `one` to `beta`; W0, the first cut, leaves
    // `shared.txt` conflicted at its first line alone; the conflict resolved
    // by hand to `alpha` then `beta` and adopted as A1, pushed; `feat/gamma`
    // on A1 changes `five-trunk` to `five-gamma`; P2, published by hand as a
    // merge of A1 and `feat/gamma`.
    let lab = lab::trunk_with(&[("shared.txt", "one\ntwo\nthree\nfour\nfive\nsix\n")]);
    lab.branch(
        "feat/alpha",
        "shared.txt",
        "alpha\ntwo\nthree\nfour\nfive\nsix\n",
    );
    lab.upstream_trunk_file("shared.txt", "one\ntwo\nthree\nfour\nfive-trunk\nsix\n");
    lab.mirror_upstream_trunk_to_origin();
    lab.branch(
        "feat/beta",
        "shared.txt",
        "beta\ntwo\nthree\nfour\nfive-trunk\nsix\n",
    );
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        went_ahead(&first)
            && lab::conflicts_of(&lab, "integration") == vec!["shared.txt".to_owned()],
        "fixture: the first cut leaves shared.txt conflicted: {}",
        both(&first)
    );
    lab.jj_work(["edit", "integration"]);
    std::fs::write(
        lab.work_path().join("shared.txt"),
        "alpha\nbeta\ntwo\nthree\nfour\nfive-trunk\nsix\n",
    )
    .expect("resolve");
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
    commit_files(
        &lab,
        "feat/gamma",
        a1.as_str(),
        &[(
            "shared.txt",
            "alpha\nbeta\ntwo\nthree\nfour\nfive-gamma\nsix\n",
        )],
    );
    let p2 = compose(&lab, &["integration", "feat/gamma"], |_| {});
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");

    // When: a plain cut runs, with no reason.
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: `five-trunk` reached the file outside the conflict, so it is no
    // line of the fix: the cut records P2 and names no lost line.
    let out = both(&cut);
    assert!(went_ahead(&cut), "{out}");
    assert!(!out.contains("line lost"), "{out}");
    assert_eq!(
        newest_event(&home).evidence.first(),
        Some(&p2.as_str().to_owned()),
        "{out}"
    );
}

#[test]
fn the_real_f9f5_resolution_missing_one_adopted_line_is_refused() {
    let cut = hand_fix_f9_fixture("cut", "512df8c75a0f1a3d86148f8e1415ffdf8b6ad7b4");
    let line = "- Fixed the browser extension opening multiple connections at startup and reconnecting after saving its browser id, which could make newly opened tabs disappear\n";
    assert_eq!(cut.matches(line).count(), 1);
    let (output, _, _, adopt) = hand_fix_f9_cut(&cut.replacen(line, "", 1), false, true);
    assert_eq!(output.status.code(), Some(3), "{}", both(&output));
    assert!(
        both(&output).contains(&format!("adopt {}", adopt.short())),
        "{}",
        both(&output)
    );
    assert!(both(&output).contains("undecided"), "{}", both(&output));
}

#[test]
fn the_real_f9f5_resolution_with_an_unrelated_added_line_is_refused() {
    let mut cut = hand_fix_f9_fixture("cut", "512df8c75a0f1a3d86148f8e1415ffdf8b6ad7b4");
    cut.push_str("- A line from neither side.\n");
    let (output, _, _, adopt) = hand_fix_f9_cut(&cut, false, true);
    assert_eq!(output.status.code(), Some(3), "{}", both(&output));
    assert!(
        both(&output).contains(&format!("adopt {}", adopt.short())),
        "{}",
        both(&output)
    );
    assert!(both(&output).contains("undecided"), "{}", both(&output));
}

#[test]
fn the_real_f9f5_resolution_with_the_moved_block_back_in_its_old_place_is_refused() {
    let mut cut = hand_fix_f9_fixture("cut", "512df8c75a0f1a3d86148f8e1415ffdf8b6ad7b4");
    let first = "- Fixed the browser extension opening multiple connections at startup and reconnecting after saving its browser id, which could make newly opened tabs disappear\n";
    let last = "- Fixed an attach that Chrome did not answer in time hiding the tab as refused until it navigated\n";
    let start = cut.find(first).expect("first moved line");
    let end = cut.find(last).expect("last moved line") + last.len();
    let moved = cut[start..end].to_owned();
    cut.replace_range(start..end, "");
    let old_place = cut.find("\n### Security\n").expect("old block position");
    cut.insert_str(old_place + 1, &moved);
    let (output, _, _, adopt) = hand_fix_f9_cut(&cut, false, true);
    assert_eq!(output.status.code(), Some(3), "{}", both(&output));
    assert!(
        both(&output).contains(&format!("adopt {}", adopt.short())),
        "{}",
        both(&output)
    );
    assert!(both(&output).contains("undecided"), "{}", both(&output));
}

#[test]
fn the_real_f9f5_resolution_with_a_member_changing_a_moved_line_is_refused() {
    let cut = hand_fix_f9_fixture("cut", "512df8c75a0f1a3d86148f8e1415ffdf8b6ad7b4");
    let old = "`SqlSessionStorage` on PostgreSQL runs every transaction";
    let new = "`SqlSessionStorage` on PostgreSQL changes every transaction";
    assert_eq!(cut.matches(old).count(), 1);
    let (output, _, _, adopt) = hand_fix_f9_cut(&cut.replacen(old, new, 1), true, true);
    assert_eq!(output.status.code(), Some(3), "{}", both(&output));
    assert!(
        both(&output).contains(&format!("adopt {}", adopt.short())),
        "{}",
        both(&output)
    );
    assert!(both(&output).contains("undecided"), "{}", both(&output));
}

#[test]
fn an_undecided_fix_does_not_repeat_a_given_loss_reason() {
    let mut cut = hand_fix_f9_fixture("cut", "512df8c75a0f1a3d86148f8e1415ffdf8b6ad7b4");
    cut.push_str("- A line from neither side.\n");
    let (without, _, _, _) = hand_fix_f9_cut(&cut, false, false);
    assert_eq!(without.status.code(), Some(3), "{}", both(&without));
    let without = both(&without);
    assert!(without.contains("undecided"), "{without}");
    assert!(
        without.contains("re-run with --allow-loss <reason>"),
        "{without}"
    );

    let (with, _, cut_id, _) = hand_fix_f9_cut(&cut, false, true);
    assert_eq!(with.status.code(), Some(3), "{}", both(&with));
    let with = both(&with);
    assert!(with.contains("undecided"), "{with}");
    assert!(with.contains("--allow-loss gives the reason for"), "{with}");
    let loss_line = with
        .lines()
        .find(|line| line.contains("--allow-loss gives the reason for"))
        .expect("loss line");
    assert!(
        loss_line.contains(&format!("this cut of {}", cut_id.short())),
        "{with}"
    );
    assert!(!with.contains("lacks lines of 2 member(s)"), "{with}");
    assert!(
        !with.contains("re-run with --allow-loss <reason>"),
        "{with}"
    );
}

/// The f9 case's changelog, the one file of its fix by hand.
const F9_PATH: &str = "packages/coding-agent/CHANGELOG.md";

/// The review that ruled the f9 cut's changelog correct, as a decision
/// record's evidence.
const F9_REVIEW: &str = "dispatch://INFRA-9003/comment/34c4379c-39c0-464b-9827-aac003268c1f";

/// The SHA-256 of `bytes` in lowercase hex, as a decision record gives it,
/// computed here apart from knives' own.
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    use std::fmt::Write as _;
    sha2::Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// `knives release decide integration --at <cut> --path <path> --evidence
/// <F9_REVIEW>`.
fn decide(lab: &Lab, home: &tempfile::TempDir, cut: &str, path: &str) -> std::process::Output {
    knives_release(
        lab,
        home,
        &[
            "decide",
            "integration",
            "--at",
            cut,
            "--path",
            path,
            "--evidence",
            F9_REVIEW,
        ],
    )
}

/// `cut --at <the f9 case's cut>` with the reason for its lost lines given,
/// as [`hand_fix_f9_cut`] runs it.
fn cut_f9(history: &F9History) -> std::process::Output {
    knives_release(
        &history.lab,
        &history.home,
        &[
            "cut",
            "--at",
            history.cut.as_str(),
            "--allow-loss",
            "the member intentionally deleted the line",
        ],
    )
}

/// The f9 case with its real cut, and its changelog decided at that cut
/// through `knives release decide`; the decision record it wrote.
fn decided_f9_case() -> (F9History, knives::ledger::Entry) {
    let cut = hand_fix_f9_fixture("cut", "512df8c75a0f1a3d86148f8e1415ffdf8b6ad7b4");
    let history = hand_fix_f9_case((&cut, false));
    let before = entries(&history.home);
    let decided = decide(&history.lab, &history.home, history.cut.as_str(), F9_PATH);
    assert_eq!(decided.status.code(), Some(0), "{}", both(&decided));
    let mut after = entries(&history.home);
    assert_eq!(after.len(), before.len() + 1, "{}", both(&decided));
    let record = after.pop().expect("the decision record");
    (history, record)
}

/// Replace the one decision record of the ledger in `home` with the same
/// record changed by `change`: written straight into the ledger, as a hand
/// or another writer may write it, since `decide` computes what it records.
fn rewrite_decision(home: &tempfile::TempDir, change: impl FnOnce(&mut knives::ledger::Entry)) {
    let ledger = knives::ledger::Ledger::at(lab::ledger_path(home.path()));
    let mut decisions = ledger
        .entry_reads()
        .expect("list the ledger")
        .into_iter()
        .filter_map(|(path, read)| {
            let entry = read.expect("read an entry");
            (!entry.decided_files.is_empty()).then_some((path, entry))
        });
    let (path, mut record) = decisions.next().expect("a decision record");
    assert!(decisions.next().is_none(), "one decision record");
    std::fs::remove_file(path).expect("remove the decision record");
    change(&mut record);
    ledger.append(&record).expect("write the changed record");
}

#[test]
fn the_real_f9f5_cut_records_with_a_decision_record_for_its_changelog() {
    // Given: the real f9 case, whose cut leaves its changelog's fix by hand
    // undecided, and the release owner's decision record for that file at
    // that cut, written through `knives release decide`.
    let (history, record) = decided_f9_case();
    let cut = hand_fix_f9_fixture("cut", "512df8c75a0f1a3d86148f8e1415ffdf8b6ad7b4");
    let others = entries(&history.home);
    let adopt_event = others
        .iter()
        .rev()
        .find(|entry| entry.text.contains("adopted:"))
        .expect("the adopt's event");

    // Then: the record is a ledger event of the release, by the owner as
    // every event records them, with the review as its evidence, and it binds
    // the path whole, the cut's full commit and the SHA-256 of the file's
    // bytes there.
    assert_eq!(record.subject.as_deref(), Some("integration"), "{record:?}");
    assert_eq!(record.kind, knives::ledger::Kind::Event, "{record:?}");
    assert_eq!(record.owner, adopt_event.owner, "{record:?}");
    assert_eq!(record.email, adopt_event.email, "{record:?}");
    assert_eq!(record.evidence, vec![F9_REVIEW.to_owned()], "{record:?}");
    assert_eq!(history.cut.as_str().len(), 40, "a full commit id");
    assert_eq!(
        record.decided_files,
        vec![knives::ledger::DecidedFile {
            path: F9_PATH.to_owned(),
            sha256: sha256_hex(cut.as_bytes()),
            cut: history.cut.as_str().to_owned(),
        }],
        "{record:?}"
    );
    assert!(
        record.parents.is_empty() && record.fix_files.is_empty(),
        "{record:?}"
    );

    // When: the cut of that commit runs.
    let before = entries(&history.home);
    let output = cut_f9(&history);

    // Then: the record decides the file, the cut says so, and the cut goes
    // ahead and records the commit.
    let out = both(&output);
    assert!(
        out.contains(&format!(
            "recorded published composition integration@origin ({}) as the cut",
            history.cut.short()
        )),
        "{out}"
    );
    assert!(went_ahead(&output), "{out}");
    assert!(!out.contains("undecided"), "{out}");
    assert!(
        out.contains(&format!(
            "{F9_PATH}: decided at {} by a decision record",
            history.cut.short()
        )),
        "{out}"
    );
    let after = entries(&history.home);
    assert_eq!(after.len(), before.len() + 1, "{out}");
    let event = after.last().expect("the cut event");
    assert!(event.text.starts_with("cut integration as "), "{event:?}");
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(history.cut.as_str()),
        "{event:?}"
    );
}

#[test]
fn a_decision_record_whose_sha256_differs_leaves_the_f9_fix_undecided() {
    // Given: the f9 case's decision record, its SHA-256 written over by
    // another file's: the reference's changelog.
    let (history, _) = decided_f9_case();
    let cut = hand_fix_f9_fixture("cut", "512df8c75a0f1a3d86148f8e1415ffdf8b6ad7b4");
    let reference = hand_fix_f9_fixture("reference", "ea2ad846fda75d665d4bb2dda7f89d3fa33d2220");
    let wrong = sha256_hex(reference.as_bytes());
    rewrite_decision(&history.home, |record| {
        record.decided_files[0].sha256.clone_from(&wrong);
    });

    // When: the cut runs.
    let before = entries(&history.home);
    let output = cut_f9(&history);

    // Then: the fix stays undecided, the cut is refused and records nothing,
    // and the refusal says that the record's SHA-256 is not the file's.
    let out = both(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert_eq!(entries(&history.home), before, "{out}");
    assert!(out.contains("leaves undecided"), "{out}");
    assert!(
        out.contains(&format!(
            "a decision record of integration names {F9_PATH} at {} with sha256 {wrong}, but the \
             file there has sha256 {}, so it decides nothing",
            history.cut.short(),
            sha256_hex(cut.as_bytes())
        )),
        "{out}"
    );
}

#[test]
fn a_decision_record_for_another_path_does_not_decide_the_f9_changelog() {
    // Given: the f9 case's decision record moved to another path, its
    // commit and SHA-256 those of the changelog at the cut.
    let (history, _) = decided_f9_case();
    rewrite_decision(&history.home, |record| {
        record.decided_files[0].path = "packages/coding-agent/README.md".to_owned();
    });

    // When: the cut runs.
    let before = entries(&history.home);
    let output = cut_f9(&history);

    // Then: the changelog stays undecided and the cut is refused.
    let out = both(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert_eq!(entries(&history.home), before, "{out}");
    assert!(out.contains("leaves undecided"), "{out}");
    assert!(!out.contains("by a decision record"), "{out}");
    assert!(
        !out.contains("a decision record of integration names"),
        "{out}"
    );
}

#[test]
fn a_decision_record_for_another_cut_commit_does_not_decide_the_f9_cut() {
    // Given: the f9 case's decision record moved to another commit, the
    // reference, its path and SHA-256 those of the changelog at the cut.
    let (history, _) = decided_f9_case();
    let reference = history.reference.as_str().to_owned();
    rewrite_decision(&history.home, |record| {
        record.decided_files[0].cut.clone_from(&reference);
    });

    // When: the cut runs.
    let before = entries(&history.home);
    let output = cut_f9(&history);

    // Then: the changelog stays undecided and the cut is refused.
    let out = both(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert_eq!(entries(&history.home), before, "{out}");
    assert!(out.contains("leaves undecided"), "{out}");
    assert!(!out.contains("by a decision record"), "{out}");
}

#[test]
fn a_decision_record_of_another_release_does_not_decide_the_f9_cut() {
    // Given: the f9 case's decision record moved to another release, its
    // commit, path and SHA-256 those of the changelog at the cut.
    let (history, _) = decided_f9_case();
    rewrite_decision(&history.home, |record| {
        record.subject = Some("release/2026-12-01".to_owned());
    });

    // When: the cut of `integration` runs.
    let before = entries(&history.home);
    let output = cut_f9(&history);

    // Then: the changelog stays undecided and the cut is refused: a record
    // of another release names nothing of this one.
    let out = both(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert_eq!(entries(&history.home), before, "{out}");
    assert!(out.contains("leaves undecided"), "{out}");
    assert!(!out.contains("by a decision record"), "{out}");
    assert!(
        !out.contains("a decision record of integration names"),
        "{out}"
    );
}

/// The f9 case composed with `cut_file`, its ledger holding the real case's
/// decision record, made through `decide` for the real cut's changelog at
/// the real cut, and that record bound to this case's cut, written straight
/// into the ledger; the cut of it then, and the SHA-256 of the real cut's
/// changelog.
fn f9_variant_with_the_real_decision(cut_file: &str) -> (std::process::Output, String) {
    let (_real, record) = decided_f9_case();
    let history = hand_fix_f9_case((cut_file, false));
    let ledger = knives::ledger::Ledger::at(lab::ledger_path(history.home.path()));
    ledger
        .append(&record)
        .expect("copy the real decision record");
    let mut rebound = record.clone();
    rebound.decided_files[0].cut = history.cut.as_str().to_owned();
    ledger
        .append(&rebound)
        .expect("write the record bound to this cut");
    let output = cut_f9(&history);
    (output, record.decided_files[0].sha256.clone())
}

#[test]
fn the_real_decision_does_not_decide_an_f9_cut_missing_one_adopted_line() {
    // Given: the INFRA-3368 control whose changelog lacks one line the fix
    // added, with the real case's decision record.
    let cut = hand_fix_f9_fixture("cut", "512df8c75a0f1a3d86148f8e1415ffdf8b6ad7b4");
    let line = "- Fixed the browser extension opening multiple connections at startup and reconnecting after saving its browser id, which could make newly opened tabs disappear\n";
    assert_eq!(cut.matches(line).count(), 1);

    // When: its cut runs.
    let (output, real) = f9_variant_with_the_real_decision(&cut.replacen(line, "", 1));

    // Then: the fix stays undecided, and the record bound to this cut does
    // not match its bytes.
    let out = both(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains("leaves undecided"), "{out}");
    assert!(!out.contains("by a decision record"), "{out}");
    assert!(
        out.contains(&format!(
            "with sha256 {real}, but the file there has sha256 "
        )),
        "{out}"
    );
}

#[test]
fn the_real_decision_does_not_decide_an_f9_cut_with_a_line_from_neither_side() {
    // Given: the INFRA-3368 control whose changelog holds a line neither
    // side holds, with the real case's decision record.
    let mut cut = hand_fix_f9_fixture("cut", "512df8c75a0f1a3d86148f8e1415ffdf8b6ad7b4");
    cut.push_str("- A line from neither side.\n");

    // When: its cut runs.
    let (output, real) = f9_variant_with_the_real_decision(&cut);

    // Then: the fix stays undecided, and the record bound to this cut does
    // not match its bytes.
    let out = both(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains("leaves undecided"), "{out}");
    assert!(!out.contains("by a decision record"), "{out}");
    assert!(
        out.contains(&format!(
            "with sha256 {real}, but the file there has sha256 "
        )),
        "{out}"
    );
}

#[test]
fn a_decision_record_refuses_a_path_that_is_no_regular_file_at_the_commit() {
    // Given: the f9 case, whose cut holds `packages/coding-agent` as a
    // directory and no `packages/absent.md`.
    let cut = hand_fix_f9_fixture("cut", "512df8c75a0f1a3d86148f8e1415ffdf8b6ad7b4");
    let history = hand_fix_f9_case((&cut, false));
    let before = entries(&history.home);

    for path in ["packages/coding-agent", "packages/absent.md"] {
        // When: a decision record is asked for that path at the cut.
        let output = decide(&history.lab, &history.home, history.cut.as_str(), path);

        // Then: it is refused, and nothing is recorded.
        let out = both(&output);
        assert_eq!(output.status.code(), Some(3), "{path}: {out}");
        assert!(
            out.contains(&format!(
                "refusing to decide {path} at {}: it is not one regular file there",
                history.cut.short()
            )),
            "{path}: {out}"
        );
        assert_eq!(entries(&history.home), before, "{path}: {out}");
    }

    // And: a commit that cannot be read is refused, and so is a name that is
    // no release of the fork, which is a usage error.
    let unread = decide(&history.lab, &history.home, "0123456789ab", F9_PATH);
    assert_eq!(unread.status.code(), Some(3), "{}", both(&unread));
    assert!(
        both(&unread).contains("refusing to decide"),
        "{}",
        both(&unread)
    );
    let foreign = knives_release(
        &history.lab,
        &history.home,
        &[
            "decide",
            "feat/gamma",
            "--at",
            history.cut.as_str(),
            "--path",
            F9_PATH,
            "--evidence",
            F9_REVIEW,
        ],
    );
    assert_eq!(foreign.status.code(), Some(2), "{}", both(&foreign));
    assert!(
        both(&foreign).contains(
            "feat/gamma is no release of any series of this fork, whose releases are named \
             integration"
        ),
        "{}",
        both(&foreign)
    );
    assert_eq!(entries(&history.home), before);
}

fn assert_f9_automerge(
    repo: &knives::jj::Repo,
    history: &F9History,
    members: &[(String, CommitId)],
) {
    use knives::jj::{self, OriginGap, ReferenceHold, ResolutionBaseline, Undecided};

    let adopt_members = repo
        .parent_commits(history.adopt.as_str())
        .expect("adopt members");
    let measured = jj::resolution_changes(
        repo,
        ResolutionBaseline::Automerge(&adopt_members),
        &history.adopt,
    )
    .expect("measure automerge baseline");
    let path = "packages/coding-agent/CHANGELOG.md";
    let actual = hand_fix_f9_fixture(
        "actual-adopt-base",
        "06ffb52da5f220cc0f23753d2833ab4ef71a837e",
    );
    assert_eq!(
        measured.baseline.get(path),
        Some(&vec![actual.into_bytes()])
    );
    let carried = repo
        .cut_reference_hold(
            &history.cut,
            (&history.reference, members),
            (
                path,
                (
                    &history.adopt,
                    ResolutionBaseline::Automerge(&adopt_members),
                ),
            ),
        )
        .expect("read actual automerge baseline");
    // The automerge has no commit, so the cut does not read placements.
    let ReferenceHold::Undecided(Undecided::UnprovenOrigin(_, origin)) = &carried else {
        panic!("{carried:?}");
    };
    assert_eq!(origin.member, "feat/gamma", "{carried:?}");
    assert_eq!(origin.gap, OriginGap::Automerge, "{carried:?}");
}

#[test]
fn adopt_reference_read_does_not_use_the_cut_only_fix_proof() {
    use knives::commands::release::CutSubject;
    use knives::jj::{self, CompositionTree as _, ReferenceHold, ResolutionBaseline, Undecided};

    let cut = hand_fix_f9_fixture("cut", "512df8c75a0f1a3d86148f8e1415ffdf8b6ad7b4");
    let history = hand_fix_f9_case((&cut, false));
    let repo = knives::jj::Repo::open(history.lab.work_path()).expect("open fixture");
    let members = [
        ("feat/gamma".to_owned(), history.member.clone()),
        (
            "feat/other-base".to_owned(),
            history.other_from_base.clone(),
        ),
        (
            "feat/other-reference".to_owned(),
            history.other_from_reference.clone(),
        ),
    ];
    assert_f9_automerge(&repo, &history, &members);
    let input = (
        "packages/coding-agent/CHANGELOG.md",
        (
            &history.adopt,
            ResolutionBaseline::Written(&history.before_adopt),
        ),
    );
    let adopt = CutSubject::Adopted(&history.cut)
        .reference_hold(&repo, (&history.reference, &members), input)
        .expect("read ordinary hand-fix hold");
    assert!(
        matches!(adopt, ReferenceHold::Undecided(Undecided::NoCleanOrder(_))),
        "{adopt:?}"
    );
    // The cut reads farther than the adopt, and names why it stops: the
    // member's base holds a different file from the adopt's baseline.
    let file_differs = |hold: &ReferenceHold| {
        matches!(
            hold,
            ReferenceHold::Undecided(Undecided::UnprovenOrigin(
                _,
                jj::UnprovenOrigin {
                    gap: jj::OriginGap::FileDiffers { .. },
                    ..
                }
            ))
        )
    };
    let cut = CutSubject::Committed(&history.cut)
        .reference_hold(&repo, (&history.reference, &members), input)
        .expect("read cut hand-fix hold");
    assert!(file_differs(&cut), "{cut:?}");
    let parents = repo
        .parent_commits(history.cut.as_str())
        .expect("cut parents");
    let candidate = jj::candidate_release(
        history.lab.work_path(),
        jj::CutSpec {
            source: Some(history.cut.clone()),
            parents: parents.clone(),
            carriers: Vec::new(),
            message: "fixture cut".to_owned(),
        },
    )
    .expect("construct cut candidate");
    assert!(
        candidate
            .same_path_value(&history.cut, input.0)
            .expect("read candidate file")
    );
    let candidate_read = candidate
        .reference_hold((&history.reference, &members), input)
        .expect("read candidate hold");
    assert!(file_differs(&candidate_read), "{candidate_read:?}");

    let write = jj::ReleaseWrite {
        source: Some(&history.cut),
        parents: &parents,
        measured: jj::Measured::WithoutCarriers(&[]),
        message: None,
        bookmark: None,
        publish_remote: None,
        earlier: &[],
        operation: "fixture edit",
    };
    let edit =
        jj::edit_candidate(history.lab.work_path(), &write).expect("construct edit candidate");
    assert!(
        edit.same_path_value(&repo, &history.cut, input.0)
            .expect("read edit file")
    );
    let edit_read = edit
        .reference_hold(&repo, (&history.reference, &members), input)
        .expect("read edit hold");
    assert!(
        matches!(
            edit_read,
            ReferenceHold::Undecided(Undecided::NoCleanOrder(_))
        ),
        "{edit_read:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_cut_with_an_unexpected_executable_mode_is_not_proved() {
    use std::os::unix::fs::PermissionsExt as _;

    use knives::jj::{ReferenceHold, ResolutionBaseline, Undecided};
    const PATH: &str = "notes.txt";
    let lab = Lab::new();
    let [adopt, member, held, base] = graph_certified_hand_fix(&lab);
    let members = [("proof/member".to_owned(), member)];
    let input = (PATH, (&adopt, ResolutionBaseline::Written(&base)));
    let repo = knives::jj::Repo::open(lab.work_path()).expect("open fixture");
    let carried = repo
        .cut_reference_hold(&held, (&adopt, &members), input)
        .expect("read same-mode cut");
    assert!(matches!(carried, ReferenceHold::Carried), "{carried:?}");
    lab.jj_work(["new", "-r", held.as_str(), "-m", "different mode"]);
    std::fs::set_permissions(
        lab.work_path().join(PATH),
        std::fs::Permissions::from_mode(0o755),
    )
    .expect("change executable bit");
    lab.jj_work(["bookmark", "create", "mode-fixture", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let mode_cut = commit_at(&lab, "mode-fixture");
    let repo = knives::jj::Repo::open(lab.work_path()).expect("reopen fixture");
    let changed = repo
        .cut_reference_hold(&mode_cut, (&adopt, &members), input)
        .expect("read changed mode");
    assert!(
        matches!(
            changed,
            ReferenceHold::Undecided(Undecided::NoCleanOrder(_))
        ),
        "{changed:?}"
    );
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

/// The trunk holds `notes.txt` (`old`, `s`); `feat/alpha` adds `alpha.txt`;
/// W0, its cut, pushed; `old` changed to `new` in `notes.txt` by hand and
/// adopted as A1, a fix by hand, pushed; then `feat/gamma`, one commit on A1
/// that adds `gamma.txt` and, where `gamma_notes` gives it, writes it to
/// `notes.txt`; then P2, published by hand as a merge of A1, its carrier,
/// and `feat/gamma`, whose `notes.txt` is `p2_notes` where that gives one.
/// Returns the lab, its home, A1 and P2.
fn a_member_on_a_fix_by_hand(
    gamma_notes: Option<&str>,
    p2_notes: Option<&str>,
) -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let lab = lab::trunk_with(&[("notes.txt", "old\ns\n")]);
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: the first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab::edit_by_hand(&lab, "integration", &[("notes.txt", "new\ns\n")]);
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fixture: new by hand"],
    );
    assert!(
        went_ahead(&adopted),
        "fixture: the adopt of the fix: {}",
        both(&adopted)
    );
    let a1 = publish(&lab);
    let mut files = vec![("gamma.txt", "gamma\n")];
    files.extend(gamma_notes.map(|notes| ("notes.txt", notes)));
    commit_files(&lab, "feat/gamma", a1.as_str(), &files);
    let p2 = compose(&lab, &["integration", "feat/gamma"], |work| {
        if let Some(notes) = p2_notes {
            std::fs::write(work.join("notes.txt"), notes).expect("write notes.txt");
        }
    });
    assert_eq!(publish(&lab), p2, "fixture: P2 is the published commit");
    (lab, home, a1, p2)
}

#[test]
fn a_member_that_reverts_a_fix_by_hand_refuses_the_cut_until_allow_loss_records_the_line() {
    // Given: [`a_member_on_a_fix_by_hand`], `feat/gamma` changing the fix's
    // `new` back to `old`, and P2 holding `feat/gamma`'s `notes.txt`, the
    // one file the clean order of the members' changes gives.
    let (lab, home, a1, p2) = a_member_on_a_fix_by_hand(Some("old\ns\n"), None);
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "notes.txt"),
        "old\ns\n",
        "fixture: P2 holds the member's revert of the fix"
    );
    let before = entries(&home);

    // When: a plain cut runs, with no reason.
    let refused = knives_release(&lab, &home, &["cut"]);

    // Then: it writes nothing and exits 3. It names the fix's lost line,
    // the fix and the member whose own commit changed the line, and asks
    // for `--allow-loss`, not for a drop of the file.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert_eq!(entries(&home), before, "{out}");
    assert!(
        out.contains("lacks lines of 1 member(s) that it merges"),
        "{out}"
    );
    assert!(out.contains("feat/gamma@"), "{out}");
    assert!(out.contains("notes.txt:1: added line lost ‹new›"), "{out}");
    let fix = format!("the fix by hand of integration's adopt {}", a1.short());
    assert!(out.contains(&fix), "{out}");
    assert!(out.contains("--allow-loss"), "{out}");
    assert!(!out.contains("--allow-drop notes.txt"), "{out}");

    // When: the cut runs again with a reason that names the member.
    let reason = "feat/gamma puts old back on purpose";
    let recorded = knives_release(&lab, &home, &["cut", "--allow-loss", reason]);

    // Then: it records P2, with the fix's line lost, charged to the member,
    // and the reason.
    let out = both(&recorded);
    assert!(went_ahead(&recorded), "{out}");
    let event = newest_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&p2.as_str().to_owned()),
        "{out}"
    );
    assert!(event.text.contains("; lost: notes.txt:1"), "{event:?}");
    assert!(event.text.contains("(feat/gamma@"), "{event:?}");
    assert!(event.text.contains(&format!("of {fix}")), "{event:?}");
    assert!(
        event.text.contains(&format!("; why lost: {reason}")),
        "{event:?}"
    );
    assert!(!event.text.contains("without the fix by hand"), "{event:?}");
}

#[test]
fn a_fix_line_no_members_commit_changes_stays_refused_whatever_allow_loss_gives() {
    // Given: [`a_member_on_a_fix_by_hand`], `feat/gamma` leaving
    // `notes.txt` as A1 holds it, and P2 putting `old` back by hand.
    let (lab, home, a1, p2) = a_member_on_a_fix_by_hand(None, Some("old\ns\n"));
    assert_eq!(
        lab::file_at_revision(&lab, p2.as_str(), "notes.txt"),
        "old\ns\n",
        "fixture: P2 reverts the fix by hand"
    );
    let before = entries(&home);

    // When: the cut runs with a reason for a loss.
    let refused = knives_release(
        &lab,
        &home,
        &["cut", "--allow-loss", "no member changed it"],
    );

    // Then: no member's commit changed the line, so the reason records
    // nothing: the cut is refused for the fix it lacks and writes nothing.
    let out = assert_refused_for_the_fix_at(&refused, "notes.txt");
    assert!(out.contains(&format!("adopt {}", a1.short())), "{out}");
    assert_eq!(entries(&home), before, "{out}");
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
