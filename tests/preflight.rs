//! `knives preflight`: what a branch would face, read before starting.
//!
//! Names the configured trunk even when it is `dev`, treats a fixed release
//! branch as a release rather than a branch, hides a divergent configured trunk
//! bookmark, flags a branch whose tip is divergent, and reads the convention
//! files from upstream's trunk, the tree a pull request is opened against.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use knives::config::RepoEntry;

#[test]
fn preflight_reports_main_when_a_repo_configures_dev_as_its_trunk() {
    // Given: an upstream whose trunk is dev while main is a local work branch.
    let lab = lab::Lab::new();
    lab.jj_work(["bookmark", "set", "dev", "-r", "main"]);
    let entry = RepoEntry {
        base: Some("dev".to_owned()),
        ..RepoEntry::new(
            lab.upstream.display().to_string(),
            lab.work.display().to_string(),
        )
    };

    // When: preflight collects locally maintained branches.
    let states =
        knives::commands::preflight::branch_states(&lab::lab_fork(&lab, "demo", &entry), &[])
            .expect("branch states");

    // Then: dev is the only excluded trunk; main remains work to report.
    assert!(
        states.iter().any(|state| state.branch == "main"),
        "a non-trunk main branch must be reported, got {states:#?}"
    );
    assert!(
        !states.iter().any(|state| state.branch == "dev"),
        "the configured trunk is not a branch we maintain, got {states:#?}"
    );
}

#[test]
fn preflight_treats_a_fixed_release_branch_as_a_release_not_a_branch() {
    // Given: a fixed release bookmark and ordinary feature work.
    let lab = lab::Lab::new();
    lab.jj_work(["bookmark", "set", "integration", "-r", "main"]);
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let entry = RepoEntry {
        release_branch: Some("integration".to_owned()),
        ..RepoEntry::new(
            lab.upstream.display().to_string(),
            lab.work.display().to_string(),
        )
    };

    // When: preflight collects locally maintained branches.
    let states =
        knives::commands::preflight::branch_states(&lab::lab_fork(&lab, "demo", &entry), &[])
            .expect("branch states");

    // Then: the fixed cut is excluded while feature work remains visible.
    assert!(
        !states.iter().any(|state| state.branch == "integration"),
        "a fixed release is not a branch to preflight, got {states:#?}"
    );
    assert!(
        states.iter().any(|state| state.branch == "feat/alpha"),
        "feature work must still be preflighted, got {states:#?}"
    );
}

#[test]
fn preflight_hides_a_divergent_configured_trunk_bookmark() {
    // Given: the configured trunk has independently rewritten local and origin tips.
    let lab = lab::Lab::new();
    lab.branch("dev", "dev.txt", "dev\n");
    lab.rewrite_in_both_clones("dev");
    let entry = RepoEntry {
        base: Some("dev".to_owned()),
        ..RepoEntry::new(
            lab.upstream.display().to_string(),
            lab.work.display().to_string(),
        )
    };

    // When: preflight reads divergent bookmarks before regular branch tips.
    let states =
        knives::commands::preflight::branch_states(&lab::lab_fork(&lab, "demo", &entry), &[])
            .expect("branch states");

    // Then: the trunk is excluded even when it is divergent.
    assert!(
        !states
            .iter()
            .any(|state| state.branch == "dev" && state.divergent),
        "the trunk must not appear as divergent work, got {states:#?}"
    );
}

#[test]
fn preflight_flags_a_branch_whose_tip_is_divergent() {
    // Pins a bug that shipped silently: divergence findings carry a CHANGE id,
    // and comparing them against a branch tip's COMMIT id never matches, so
    // nothing was ever reported as divergent.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.push_branch("feat/alpha");
    lab.rewrite_in_both_clones("feat/alpha");

    let entry = knives::config::RepoEntry::new(
        lab.upstream.display().to_string(),
        lab.work.display().to_string(),
    );
    let states =
        knives::commands::preflight::branch_states(&lab::lab_fork(&lab, "demo", &entry), &[])
            .expect("branch states");
    assert!(
        states.iter().any(|state| state.divergent),
        "a branch whose tip is divergent must be reported as divergent, got {states:#?}"
    );
}

/// A config home whose registry names the lab's fork `demo`, with `extra`
/// lines appended to its entry.
fn registry_home(lab: &lab::Lab, extra: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().expect("create config home");
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.demo]\nupstream = \"{}\"\norigin = \"https://forge.invalid/acme/work.git\"\n{extra}",
            lab.upstream.display(),
        ),
    )
    .expect("write registry");
    home
}

fn preflight_text(lab: &lab::Lab, home: &tempfile::TempDir) -> String {
    String::from_utf8_lossy(&lab::knives(lab, home, &["--text", "preflight", "demo"]).stdout)
        .into_owned()
}

#[test]
fn preflight_reads_convention_files_from_upstreams_trunk_not_the_checkout() {
    // Given: upstream's trunk carries AGENTS.md, which the checkout's working
    // copy, still on an older commit, does not; and the working copy holds a
    // CONTRIBUTING.md that upstream's trunk does not.
    let lab = lab::Lab::new();
    lab.upstream_trunk_file("AGENTS.md", "# Rules\n");
    std::fs::write(lab.work_path().join("CONTRIBUTING.md"), "local notes\n")
        .expect("write a local file");
    assert!(!lab.work_path().join("AGENTS.md").exists());
    let home = registry_home(&lab, "");

    // When: preflight reports the convention files.
    let out = preflight_text(&lab, &home);

    // Then: it names the tree it read, finds upstream's AGENTS.md, and does not
    // count the checkout's own file as upstream's policy.
    assert!(
        out.contains("demo: convention files on main@upstream"),
        "{out}"
    );
    assert!(
        out.contains("  AGENTS.md: present, not seen before, read it"),
        "{out}"
    );
    assert!(out.contains("  CONTRIBUTING.md: absent"), "{out}");
}

#[test]
fn preflight_reports_unread_convention_files_as_a_problem_not_as_absent() {
    // Given: a registry whose trunk does not resolve in the checkout.
    let lab = lab::Lab::new();
    let home = registry_home(&lab, "base = \"missing\"\n");

    // When: preflight reports the convention files.
    let out = preflight_text(&lab, &home);

    // Then: it says it could not read them, rather than calling them absent,
    // which an agent would read as "this project states no rules".
    assert!(
        out.contains("! convention files unread at missing@upstream:"),
        "{out}"
    );
    assert!(!out.contains("AGENTS.md: absent"), "{out}");
}
