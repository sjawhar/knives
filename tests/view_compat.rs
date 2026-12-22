//! The view knives writes must carry every field the installed `jj` records.
//!
//! Opening a repository at head merges divergent operation heads and commits
//! the merged view (`RepoLoader::load_at_head`) — a read-shaped write. A
//! jj-lib older than the installed binary silently drops view fields it does
//! not know. jj 0.45.0 added a Git HEAD per colocated workspace
//! (jj-vcs/jj f3115e386); a 0.43 build deleted every such entry on merge, and
//! each workspace's next `jj` command re-imported HEAD from disk and replaced
//! its working-copy commit with a fresh empty one. Observed on sami-agents
//! 2026-09-09, 17:22–19:06Z: 54 wipes, 510 entries destroyed, 335
//! `import git head` operations across ~100 workspaces.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

use std::path::Path;
use std::process::Command;

/// The environment every git, jj and knives a test starts runs in, as for the
/// lab's tests: jj mints per-repository config directories on first contact,
/// and an inherited `JJ_CONFIG` would reach the jj knives spawns in-process.
#[path = "common/isolation.rs"]
mod isolation;

/// Runs the installed `jj` — the binary whose on-disk format knives must agree
/// with — and returns stdout, in the test process's own environment
/// ([`isolation`]): a developer's own config (commit signing, attribution
/// layers) must not reach the fixture.
fn jj(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("jj")
        .args([
            "--config",
            "fsmonitor.backend=none",
            "--config",
            "git.colocate=true",
            "--config",
            "user.name=view-compat",
            "--config",
            "user.email=view-compat@example.com",
        ])
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("spawn jj");
    assert!(
        output.status.success(),
        "jj {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("jj output is utf-8")
}

fn git_heads(view: &str) -> &str {
    view.split_once("git_heads:")
        .expect("view dump has a git_heads field")
        .1
        .split_once("wc_commit_ids:")
        .expect("view dump has a wc_commit_ids field")
        .0
}

fn operation_heads(workspace: &Path) -> Vec<String> {
    std::fs::read_dir(workspace.join(".jj/repo/op_heads/heads"))
        .expect("read operation heads")
        .map(|entry| {
            entry
                .expect("read operation head entry")
                .file_name()
                .into_string()
                .expect("operation head is UTF-8")
        })
        .filter(|name| name != "lock")
        .collect()
}

#[test]
fn merging_divergent_op_heads_preserves_per_workspace_git_heads() {
    let temp = tempfile::tempdir().expect("create temp dir");
    jj(temp.path(), &["git", "init", "--colocate", "main"]);
    let main = temp.path().join("main");
    std::fs::write(main.join("a"), "a\n").expect("write file");
    jj(&main, &["commit", "-m", "base"]);
    // Give both workspaces a Git HEAD, even when workspace add defaults to the
    // nearest immutable commit (the synthetic root in this fixture).
    jj(&main, &["workspace", "add", "-r", "@-", "../x"]);
    jj(&main, &["workspace", "add", "-r", "@-", "../y"]);
    let before = jj(&main, &["debug", "object", "view", "--op", "@"]);
    let expected = git_heads(&before);
    for workspace in ["default", "x", "y"] {
        assert!(
            expected.contains(&format!("\"{workspace}\"")),
            "the fixture must have git_heads[{workspace}] before the merge:\n{expected}"
        );
    }

    // Two operations forked from the same parent: divergent op heads, both
    // carrying the three per-workspace Git HEAD entries.
    let op = jj(
        &main,
        &["op", "log", "--limit", "1", "--no-graph", "-T", "id"],
    )
    .trim()
    .to_owned();
    jj(&main, &["--at-op", &op, "describe", "-m", "side one"]);
    jj(
        &temp.path().join("x"),
        &["--at-op", &op, "describe", "-m", "side two"],
    );
    let mut divergent = operation_heads(&main);
    divergent.sort_unstable();
    assert_eq!(
        divergent.len(),
        2,
        "fixture must still have divergent heads"
    );

    // The call under test: opening the repo resolves the divergent heads and
    // WRITES the merged view.
    drop(knives::jj::Repo::open(&main).expect("knives opens the repo"));

    let merged = operation_heads(&main);
    let [merged] = merged.as_slice() else {
        panic!("Knives did not commit the operation merge: {merged:?}");
    };
    assert!(
        !divergent.contains(merged),
        "Knives dropped an operation head"
    );
    // Resolving `@` in the CLI could merge the operations itself. Inspect an
    // explicit operation ID so the command cannot repair the state.
    let parents = jj(
        &main,
        &[
            "--at-op",
            merged,
            "op",
            "log",
            "--limit",
            "1",
            "--no-graph",
            "-T",
            "parents.map(|p| p.id()).join(\"\\n\")",
        ],
    );
    let mut parents: Vec<_> = parents.lines().collect();
    parents.sort_unstable();
    assert_eq!(parents, divergent, "Knives did not merge both operations");
    let after = jj(
        &main,
        &["--at-op", merged, "debug", "object", "view", "--op", merged],
    );
    assert_eq!(
        git_heads(&after),
        expected,
        "merging the op heads must preserve all per-workspace Git HEADs"
    );
}
