//! Small jj repositories for the binary's unit tests, made with the `jj`
//! program in a temporary directory, in the test environment that
//! `tests/common/isolation.rs` gives the process.

#![allow(
    clippy::expect_used,
    reason = "a fixture that cannot be built cannot run its test"
)]

use std::path::{Path, PathBuf};

use knives::ids::CommitId;

/// `jj` in `path`, which must succeed, and its standard output. The identity
/// comes from the command's environment, as the library's fixtures set it.
pub(crate) fn jj(path: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("jj")
        .current_dir(path)
        .args(args)
        .env("JJ_USER", "knives tests")
        .env("JJ_EMAIL", "tests@example.invalid")
        .output()
        .expect("run jj test fixture command");
    assert!(
        output.status.success(),
        "jj {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A new repository in `directory`.
pub(crate) fn repository(directory: &Path) -> PathBuf {
    let repository = directory.join("repository");
    jj(
        directory,
        &["git", "init", &repository.display().to_string()],
    );
    repository
}

/// A commit on `parents` that writes `file`, by its full id.
pub(crate) fn commit(path: &Path, parents: &[&str], file: &str) -> CommitId {
    let mut args = vec!["new", "-m", file];
    args.extend(parents);
    jj(path, &args);
    std::fs::write(path.join(file), format!("{file} line\n")).expect("write fixture file");
    CommitId::new(jj(path, &["log", "-r", "@", "--no-graph", "-T", "commit_id"]).trim())
}
