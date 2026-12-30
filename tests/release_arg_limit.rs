//! Release orphan detection must not depend on the operating system's argument limit.

#[path = "common/lab.rs"]
mod lab;

use std::collections::BTreeMap;

use knives::commands::release::{OrphanedCommitInput, orphaned_commits};
use lab::{Lab, commit_at};

#[test]
fn orphaned_commits_past_the_argument_limit() {
    let lab = Lab::new();
    lab.branch("feat/kept", "kept.txt", "kept\n");
    lab.branch("feat/orphan", "orphan.txt", "orphan\n");
    // A working copy holds its ancestors as a bookmark does, so step it off
    // the orphan's branch.
    lab.jj_work(["new", "main@origin"]);
    let previous = commit_at(&lab, "main@upstream");
    let kept = commit_at(&lab, "feat/kept");
    let orphan = commit_at(&lab, "feat/orphan");
    let tips = BTreeMap::new();
    let entry = knives::config::RepoEntry::new("u", "o");
    let repo = knives::jj::Repo::open(&lab.work).expect("open the work checkout");
    let query = |keep: &[_]| {
        orphaned_commits(OrphanedCommitInput {
            repo: &repo,
            previous: &previous,
            keep,
            moved: &[],
            tips: &tips,
            entry: &entry,
        })
    };
    let small = query(std::slice::from_ref(&kept)).expect("small query");
    assert!(small.contains(&orphan), "expected orphan: {small:?}");
    assert!(!small.contains(&kept), "keeper was reported: {small:?}");

    // Repeated ids are semantically the same set but produce a revset longer
    // than Linux MAX_ARG_STRLEN.
    let large = vec![kept; 3_300];
    assert!(large.iter().map(|id| id.as_str().len() + 1).sum::<usize>() > 131_072);
    assert_eq!(query(&large).expect("large query"), small);
}
