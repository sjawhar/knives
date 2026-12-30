//! Where a branch's workspace goes when the registry entry says where.
//!
//! The `<name>/default` layout puts each branch's workspace beside `default`. A
//! checkout at `~/<name>` has no such room: siblings would land in `~` itself, one
//! directory per branch across every repository. An entry's `workspaces` names
//! the directory instead, and `start` and `finish` both honour it.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

#[cfg(target_os = "linux")]
#[path = "common/bind_mount.rs"]
mod bind_mount;

#[cfg(target_os = "linux")]
#[path = "common/race.rs"]
mod race;

#[cfg(target_os = "linux")]
use bind_mount::{Mount, Through};
use lab::Lab;
use std::path::{Path, PathBuf};

/// A registry naming a workspaces directory for the lab checkout, and that directory.
fn home_with_workspaces(lab: &Lab) -> (tempfile::TempDir, PathBuf) {
    let home = tempfile::tempdir().expect("create config home");
    let workspaces = home.path().join("worktrees").join("demo");
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.demo]\nupstream = \"{}\"\n\
             origin = \"https://forge.invalid/acme/work.git\"\nworkspaces = \"{}\"\n",
            lab.upstream.display(),
            workspaces.display(),
        ),
    )
    .expect("write registry");
    (home, workspaces)
}

fn knives(lab: &Lab, home: &tempfile::TempDir, args: &[&str]) -> std::process::Output {
    lab::knives_command(&lab.work, home.path(), lab.temp_path(), args)
        .env("KNIVES_OWNER", "ses_fff688")
        .output()
        .expect("run knives")
}

/// Start `feat/gamma` into the configured directory; the fixture every test shares.
fn start_gamma(lab: &Lab, home: &tempfile::TempDir) -> std::process::Output {
    knives(
        lab,
        home,
        &[
            "--text",
            "start",
            "feat/gamma",
            "--repo",
            "demo",
            "--why",
            "port it",
        ],
    )
}

/// Whether `directory` is `checkout`'s workspace named `name`.
fn is_workspace_named(directory: &Path, checkout: &Path, name: &str) -> bool {
    knives::jj::is_workspace_named(directory, checkout, &knives::ids::WorkspaceName::new(name))
}

/// The workspace names the checkout's repository lists.
fn workspaces_of(checkout: &Path) -> Vec<String> {
    knives::jj::Repo::open(checkout)
        .expect("open checkout")
        .workspaces()
        .expect("list workspaces")
        .into_iter()
        .map(|(name, _)| name.to_string())
        .collect()
}

#[test]
fn start_opens_the_workspace_under_the_configured_directory() {
    // Given: an entry whose workspaces directory does not exist yet
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);

    // When: a branch is started
    let started = start_gamma(&lab, &home);

    // Then: the workspace is there, attached to the checkout, and nothing landed beside it
    assert!(
        started.status.success(),
        "start failed: {}",
        String::from_utf8_lossy(&started.stderr)
    );
    let workspace = workspaces.join("feat-gamma");
    assert!(
        is_workspace_named(&workspace, &lab.work, "feat-gamma"),
        "{} is not the checkout's workspace feat-gamma",
        workspace.display()
    );
    assert_eq!(
        workspaces_of(&lab.work),
        vec!["default".to_owned(), "feat-gamma".to_owned()]
    );
    assert!(
        !lab.work
            .parent()
            .expect("checkout parent")
            .join("feat-gamma")
            .exists(),
        "a sibling workspace was created despite the configured directory"
    );
    let stdout = String::from_utf8_lossy(&started.stdout);
    assert!(
        stdout.contains(&workspace.display().to_string()),
        "start did not name the workspace it opened: {stdout}"
    );
}

#[test]
fn finish_removes_the_workspace_from_the_configured_directory() {
    // Given: a branch started into the configured directory
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    let started = start_gamma(&lab, &home);
    assert!(started.status.success(), "{started:?}");
    let workspace = workspaces.join("feat-gamma");
    assert!(workspace.is_dir(), "fixture: workspace not created");

    // When: the branch is finished
    let finished = knives(
        &lab,
        &home,
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    );

    // Then: the directory is gone and the workspace is no longer registered
    assert!(
        finished.status.success(),
        "finish failed: {}",
        String::from_utf8_lossy(&finished.stderr)
    );
    assert!(
        !workspace.exists(),
        "finish left {} on disk",
        workspace.display()
    );
    assert_eq!(
        workspaces_of(&lab.work),
        vec!["default".to_owned()],
        "the workspace is still registered"
    );
}

#[test]
fn a_measurement_workspace_opens_under_the_workspace_root_and_leaves_nothing_behind() {
    // Given: a checkout and a workspace root that does not exist yet
    let lab = Lab::new();
    let scratch = tempfile::tempdir().expect("create scratch home");
    let root = scratch.path().join("worktrees").join("demo");

    // When: a command is measured at a revision
    let output = knives::jj::output_at_revision(&lab.work, &root, "main@upstream", "pwd -P")
        .expect("measure at revision");

    // Then: it ran under the root and the workspace is gone. The root itself
    // survives: knives created it as the destination's parent, and only the
    // measurement directory under it is removed.
    let ran_in = PathBuf::from(output.trim());
    assert!(
        ran_in.starts_with(root.canonicalize().expect("canonical root")),
        "ran in {} rather than under {}",
        ran_in.display(),
        root.display()
    );
    assert!(
        !ran_in.exists(),
        "measurement workspace {} was left behind",
        ran_in.display()
    );
}

#[test]
fn finish_leaves_a_directory_that_is_not_a_workspace_of_the_checkout_alone() {
    // Given: something else at the path a branch's workspace would take. With
    // `workspaces` free to point anywhere, `jj workspace forget` exiting 0 for an
    // unknown name is all that stood between `finish` and `remove_dir_all`.
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    let bystander = workspaces.join("feat-gamma");
    std::fs::create_dir_all(&bystander).expect("create bystander");
    std::fs::write(bystander.join("notes.txt"), "keep\n").expect("write bystander file");

    // When: the never-started branch is finished
    let finished = knives(
        &lab,
        &home,
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    );

    // Then: the directory and its contents survive, and the output says why
    assert!(finished.status.success(), "{finished:?}");
    assert!(
        bystander.join("notes.txt").is_file(),
        "finish removed a directory that was never a workspace of the checkout"
    );
    let stdout = String::from_utf8_lossy(&finished.stdout);
    assert!(
        stdout.contains("not a workspace of") && !stdout.contains("forgotten"),
        "finish misdescribed a directory that was never its workspace: {stdout}"
    );
}

#[test]
fn finish_says_when_there_is_no_directory_to_remove() {
    // Given: a started branch whose workspace directory was removed by hand
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    assert!(start_gamma(&lab, &home).status.success());
    let workspace = workspaces.join("feat-gamma");
    std::fs::remove_dir_all(&workspace).expect("remove workspace by hand");

    // When: the branch is finished
    let finished = knives(
        &lab,
        &home,
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    );

    // Then: the registration is gone and the output does not claim a directory was left
    assert!(finished.status.success(), "{finished:?}");
    assert_eq!(workspaces_of(&lab.work), vec!["default".to_owned()]);
    let stdout = String::from_utf8_lossy(&finished.stdout);
    assert!(
        stdout.contains("no directory at") && !stdout.contains("left on disk"),
        "finish described a directory that does not exist: {stdout}"
    );
}

#[test]
fn start_refuses_to_adopt_a_directory_that_is_not_a_workspace_of_the_checkout() {
    // Given: a plain directory where the branch's workspace would go
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    let bystander = workspaces.join("feat-gamma");
    std::fs::create_dir_all(&bystander).expect("create bystander");
    std::fs::write(bystander.join("notes.txt"), "keep\n").expect("write bystander file");

    // When: the branch is started
    let started = start_gamma(&lab, &home);

    // Then: nothing is claimed or adopted, and the directory is untouched
    assert_eq!(started.status.code(), Some(2), "{started:?}");
    let stderr = String::from_utf8_lossy(&started.stderr);
    assert!(stderr.contains("cannot adopt"), "was: {stderr}");
    assert!(bystander.join("notes.txt").is_file());
    assert!(
        !home.path().join("state.json").exists(),
        "a claim was recorded for a workspace that was never adopted"
    );
}

#[test]
fn finish_from_inside_the_configured_workspace_releases_only_to_the_claims_owner() {
    // Given: a branch started by one owner into the configured directory
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    assert!(start_gamma(&lab, &home).status.success());
    let workspace = workspaces.join("feat-gamma");
    let finish_as = |owner: &str| {
        lab::knives_command(
            &workspace,
            home.path(),
            lab.temp_path(),
            &["--text", "finish", "feat/gamma"],
        )
        .env("KNIVES_OWNER", owner)
        .output()
        .expect("run finish from inside")
    };

    // When: another owner finishes it from inside, naming no repository
    let refused = finish_as("someone-else");

    // Then: standing in the directory is no permission to hand back a claim
    // taken under another name; nothing is released and nothing removed
    assert_eq!(
        refused.status.code(),
        Some(2),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("is claimed by ses_fff688"),
        "stderr: {}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(workspace.is_dir(), "the workspace directory was removed");
    assert_eq!(
        workspaces_of(&lab.work),
        vec!["default".to_owned(), "feat-gamma".to_owned()]
    );

    // When: the claim's own owner finishes it from inside, naming no repository
    let finished = finish_as("ses_fff688");

    // Then: the repository is inferred through the pointer and the claim is released
    assert!(
        finished.status.success(),
        "finish from inside failed: {}",
        String::from_utf8_lossy(&finished.stderr)
    );
    assert!(!workspace.exists(), "the workspace directory survived");
    assert_eq!(workspaces_of(&lab.work), vec!["default".to_owned()]);
}

#[test]
fn a_cut_measures_tests_under_the_configured_workspaces_directory() {
    // Given: two branches, a workspaces directory, and a test counter that records
    // where it ran. The measurement workspace used to open beside the checkout,
    // which for a `~/<name>` checkout is `~`.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, workspaces) = home_with_workspaces(&lab);
    let measured = home.path().join("measured");
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.demo]\nupstream = \"{}\"\n\
             origin = \"https://forge.invalid/acme/work.git\"\nworkspaces = \"{}\"\n\
             test_count_command = \"pwd -P >> {}; printf 10\"\n",
            lab.upstream.display(),
            workspaces.display(),
            measured.display(),
        ),
    )
    .expect("configure test counter");

    // When: a release is cut
    let cut = lab::knives_command(
        &lab.work,
        home.path(),
        lab.temp_path(),
        &[
            "--text",
            "release",
            "--repo",
            "demo",
            "cut",
            "release/2026-08-05",
        ],
    )
    .output()
    .expect("run cut");

    // Then: both measurements ran under the configured directory
    assert!(
        cut.status.success(),
        "cut failed: {}\n{}",
        String::from_utf8_lossy(&cut.stdout),
        String::from_utf8_lossy(&cut.stderr)
    );
    let root = workspaces.canonicalize().expect("canonical workspaces");
    let ran_in: Vec<PathBuf> = std::fs::read_to_string(&measured)
        .expect("read measurements")
        .lines()
        .map(PathBuf::from)
        .collect();
    assert_eq!(ran_in.len(), 2, "was: {ran_in:?}");
    assert!(
        ran_in.iter().all(|directory| directory.starts_with(&root)),
        "a measurement ran outside {}: {ran_in:?}",
        root.display()
    );
}

#[test]
fn finish_leaves_a_workspace_of_the_checkout_registered_under_another_name_alone() {
    // Given: this checkout's workspace `other` sitting where feat/gamma's would go.
    // Store identity alone would call it ours and remove a live workspace.
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    let occupied = workspaces.join("feat-gamma");
    knives::jj::add_workspace(&lab.work, "other", &occupied, "main@upstream")
        .expect("open workspace `other` at feat/gamma's path");

    // When: feat/gamma is finished
    let finished = knives(
        &lab,
        &home,
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    );

    // Then: `other` survives on disk and in the repository, and the output names it
    assert!(finished.status.success(), "{finished:?}");
    assert!(
        occupied.join(".jj").is_dir(),
        "finish removed workspace `other`"
    );
    assert_eq!(
        workspaces_of(&lab.work),
        vec!["default".to_owned(), "other".to_owned()]
    );
    let stdout = String::from_utf8_lossy(&finished.stdout);
    assert!(
        stdout.contains("other") && stdout.contains("left alone") && !stdout.contains("forgotten"),
        "finish misdescribed a workspace registered under another name: {stdout}"
    );
}

#[test]
fn start_refuses_to_adopt_a_plain_directory_even_when_the_name_is_registered() {
    // Given: feat/gamma's workspace registered, its directory replaced by hand with
    // something that is not a workspace, and no claim left to resume
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    assert!(start_gamma(&lab, &home).status.success());
    let workspace = workspaces.join("feat-gamma");
    std::fs::remove_dir_all(&workspace).expect("remove the workspace by hand");
    std::fs::create_dir_all(&workspace).expect("put a plain directory in its place");
    std::fs::write(workspace.join("notes.txt"), "keep\n").expect("write bystander file");
    std::fs::remove_file(home.path().join("state.json")).expect("drop the claim");

    // When: the branch is started again
    let started = start_gamma(&lab, &home);

    // Then: the registered name does not make the directory adoptable
    assert_eq!(started.status.code(), Some(2), "{started:?}");
    assert!(
        String::from_utf8_lossy(&started.stderr).contains("cannot adopt"),
        "{started:?}"
    );
    assert!(workspace.join("notes.txt").is_file());
}

#[test]
fn finish_through_a_symlinked_workspaces_directory_releases_only_to_the_claims_owner() {
    // Given: `workspaces` spelled through a symlink, as a directory on another disk
    // would be. The shell's cwd is the physical path; the registry's is not.
    let lab = Lab::new();
    let home = tempfile::tempdir().expect("create config home");
    let physical = home.path().join("disk").join("worktrees");
    std::fs::create_dir_all(&physical).expect("create physical worktrees");
    let link = home.path().join("worktrees");
    std::os::unix::fs::symlink(&physical, &link).expect("symlink worktrees");
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.demo]\nupstream = \"{}\"\n\
             origin = \"https://forge.invalid/acme/work.git\"\nworkspaces = \"{}\"\n",
            lab.upstream.display(),
            link.join("demo").display(),
        ),
    )
    .expect("write registry");
    assert!(start_gamma(&lab, &home).status.success());
    let workspace = physical.join("demo").join("feat-gamma");
    assert!(
        workspace.is_dir(),
        "fixture: workspace not created through the link"
    );

    let finish_as = |owner: &str| {
        lab::knives_command(
            &workspace,
            home.path(),
            lab.temp_path(),
            &["--text", "finish", "feat/gamma", "--repo", "demo"],
        )
        .env("KNIVES_OWNER", owner)
        .output()
        .expect("run finish from inside")
    };

    // When: another owner finishes from inside, standing on the physical path
    let refused = finish_as("someone-else");

    // Then: possession of a directory claimed under another name releases
    // nothing and removes nothing
    assert_eq!(
        refused.status.code(),
        Some(2),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("is claimed by ses_fff688"),
        "stderr: {}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(workspace.is_dir(), "the workspace directory was removed");

    // When: the claim's own owner finishes from inside, on the physical path
    let finished = finish_as("ses_fff688");

    // Then: possession is recognised through the link and the claim released
    assert!(
        finished.status.success(),
        "possession through a symlink was not recognised: {}",
        String::from_utf8_lossy(&finished.stderr)
    );
    assert!(!workspace.exists());
}

#[test]
fn finish_removes_the_directory_before_the_forget_and_a_retry_forgets_what_jj_would_not() {
    // Given: a started branch, and a `jj` whose `workspace forget` fails (a lock
    // held elsewhere, a broken store). The registration goes only once the
    // directory is gone, so a directory that cannot be removed keeps it.
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    assert!(start_gamma(&lab, &home).status.success());
    let workspace = workspaces.join("feat-gamma");
    let real_jj = which_jj();
    let shim = tempfile::tempdir().expect("create jj shim directory");
    let jj = shim.path().join("jj");
    std::fs::write(
        &jj,
        format!(
            "#!/bin/sh\nfor arg in \"$@\"; do [ \"$arg\" = forget ] && \
             {{ echo 'simulated lock failure' >&2; exit 1; }}; done\nexec {} \"$@\"\n",
            real_jj.display()
        ),
    )
    .expect("write jj shim");
    let mut permissions = std::fs::metadata(&jj).expect("shim metadata").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    std::fs::set_permissions(&jj, permissions).expect("chmod shim");
    let path = std::env::join_paths(std::iter::once(shim.path().to_owned()).chain(
        std::env::split_paths(&std::env::var_os("PATH").expect("PATH is set")),
    ))
    .expect("construct shim PATH");

    // When: the branch is finished
    let finished = lab::knives_command(
        &lab.work,
        home.path(),
        lab.temp_path(),
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    )
    .env("KNIVES_OWNER", "ses_fff688")
    .env("PATH", path)
    .output()
    .expect("run finish with a failing jj");

    // Then: the claim is released, the directory is removed, and the failed
    // forget is reported: the registration stays, with no directory
    assert!(finished.status.success(), "{finished:?}");
    let stdout = String::from_utf8_lossy(&finished.stdout);
    assert!(
        stdout.contains("workspace feat-gamma not forgotten (") && stdout.contains(" removed;"),
        "finish did not report the removal and the failed forget: {stdout}"
    );
    assert!(!workspace.exists(), "{stdout}");
    assert_eq!(
        workspaces_of(&lab.work),
        vec!["default".to_owned(), "feat-gamma".to_owned()]
    );

    // When: finish runs again, with jj whole
    let retried = knives(
        &lab,
        &home,
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    );

    // Then: it forgets the registration the first finish could not
    let stdout = String::from_utf8_lossy(&retried.stdout);
    assert!(retried.status.success(), "{retried:?}");
    assert!(
        stdout.contains("workspace feat-gamma forgotten; no directory at"),
        "{stdout}"
    );
    assert_eq!(workspaces_of(&lab.work), vec!["default".to_owned()]);
}

fn which_jj() -> PathBuf {
    let output = std::process::Command::new("sh")
        .args(["-c", "command -v jj"])
        .output()
        .expect("locate jj");
    PathBuf::from(String::from_utf8_lossy(&output.stdout).trim())
}

#[test]
fn start_refuses_a_branch_named_for_the_primary_workspace_under_a_configured_directory() {
    // Given: a configured directory, where `default` no longer maps to the
    // checkout itself but to `<dir>/default`. Nothing sits there, so without the
    // shared collision rule `start` reaches `jj workspace add --name default`
    // and dies on jj's "already exists".
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);

    // When: the branch `default` is started
    let started = knives(
        &lab,
        &home,
        &["--text", "start", "default", "--repo", "demo", "--why", "x"],
    );

    // Then: refused as the checkout collision it is, with nothing claimed or created
    assert_eq!(started.status.code(), Some(2), "{started:?}");
    let stderr = String::from_utf8_lossy(&started.stderr);
    assert!(stderr.contains("registered checkout"), "was: {stderr}");
    assert!(!workspaces.join("default").exists());
    assert!(!home.path().join("state.json").exists());
}

#[test]
fn finish_refuses_a_symbolic_link_at_the_workspace_path_to_a_directory_start_did_not_record() {
    // Given: a real workspace of this branch, moved away from the path jj
    // recorded, and a symbolic link to it at that path, with no `start` that
    // recorded the directory. `remove_dir_all` unlinks a symlink rather than
    // following it, and forgetting the registration would leave a live
    // directory nothing names.
    let lab = Lab::new();
    let (home, _workspaces) = home_with_workspaces(&lab);
    let recorded = home.path().join("elsewhere").join("feat-gamma");
    let moved = home.path().join("moved").join("feat-gamma");
    knives::jj::add_workspace(&lab.work, "feat-gamma", &recorded, "main@upstream")
        .expect("open the real workspace");
    std::fs::create_dir_all(moved.parent().expect("parent")).expect("create moved parent");
    std::fs::rename(&recorded, &moved).expect("move the workspace");
    std::os::unix::fs::symlink(&moved, &recorded).expect("link");

    // When: the branch is finished
    let finished = knives(
        &lab,
        &home,
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    );

    // Then: it refuses, naming the link and its target; both survive, and
    // so does the registration
    assert_eq!(finished.status.code(), Some(3), "{finished:?}");
    assert!(
        std::fs::symlink_metadata(&recorded)
            .expect("link metadata")
            .file_type()
            .is_symlink(),
        "finish removed the link"
    );
    assert!(
        moved.join(".jj").is_dir(),
        "finish removed the link's target"
    );
    let stderr = String::from_utf8_lossy(&finished.stderr);
    let target = moved.canonicalize().expect("resolve the target");
    assert!(
        stderr.contains(&format!(
            "{} is a symbolic link to {}",
            recorded.display(),
            target.display()
        )),
        "finish did not name the link and its target: {finished:?}"
    );
    assert_eq!(
        workspaces_of(&lab.work),
        vec!["default".to_owned(), "feat-gamma".to_owned()]
    );
}

/// Point the registry's `workspaces` at a second directory, as moving the root
/// to another disk does, and return it.
fn move_workspaces_root(lab: &Lab, home: &tempfile::TempDir) -> PathBuf {
    let moved = home.path().join("elsewhere").join("demo");
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.demo]\nupstream = \"{}\"\n\
             origin = \"https://forge.invalid/acme/work.git\"\nworkspaces = \"{}\"\n",
            lab.upstream.display(),
            moved.display(),
        ),
    )
    .expect("rewrite registry");
    moved
}

#[test]
fn a_workspace_made_under_an_earlier_root_is_still_found_where_it_is() {
    // Given: feat/gamma started under root A, then the registry moved to root B
    let lab = Lab::new();
    let (home, old_root) = home_with_workspaces(&lab);
    let started = start_gamma(&lab, &home);
    assert!(started.status.success(), "{started:?}");
    let workspace = old_root.join("feat-gamma");
    assert!(workspace.is_dir(), "fixture: workspace not created");
    let new_root = move_workspaces_root(&lab, &home);

    // When: another identity starts the branch from inside the old workspace
    let resumed = lab::knives_command(
        &workspace,
        home.path(),
        lab.temp_path(),
        &[
            "--text",
            "start",
            "feat/gamma",
            "--repo",
            "demo",
            "--why",
            "take over",
        ],
    )
    .env("KNIVES_OWNER", "ses_aaa111")
    .output()
    .expect("run knives");

    // Then: standing in the workspace is possession, and nothing opened under B
    assert!(
        resumed.status.success(),
        "start from inside the old workspace was refused: {}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert!(
        !new_root.join("feat-gamma").exists(),
        "start opened a second workspace under the new root"
    );

    // When: status runs
    let status = knives(&lab, &home, &["--text", "status", "demo"]);

    // Then: the workspace counts as the branch's, not an unnamed one
    let shown = String::from_utf8_lossy(&status.stdout);
    assert!(
        shown.contains("feat/gamma")
            && !shown
                .lines()
                .any(|line| line.contains("not named for a branch") && line.contains("feat-gamma")),
        "status lost the workspace: {shown}\n{}",
        String::from_utf8_lossy(&status.stderr)
    );

    // When: the branch is finished
    let finished = knives(
        &lab,
        &home,
        &[
            "--text",
            "finish",
            "feat/gamma",
            "--repo",
            "demo",
            "--force",
            "--why",
            "done",
        ],
    );

    // Then: the workspace under A is removed and forgotten
    assert!(
        finished.status.success(),
        "finish failed: {}",
        String::from_utf8_lossy(&finished.stderr)
    );
    assert!(
        !workspace.exists(),
        "finish left {}: {}",
        workspace.display(),
        String::from_utf8_lossy(&finished.stdout)
    );
    assert_eq!(workspaces_of(&lab.work), vec!["default".to_owned()]);

    // When: the branch is started again
    let restarted = start_gamma(&lab, &home);

    // Then: the new workspace lands under B
    assert!(restarted.status.success(), "{restarted:?}");
    assert!(
        is_workspace_named(&new_root.join("feat-gamma"), &lab.work, "feat-gamma"),
        "the new workspace did not land under the new root"
    );
}

#[test]
fn a_vanished_workspace_under_an_earlier_root_is_rebuilt_and_finished_there() {
    // Given: feat/gamma started under root A, its directory removed, and the
    // registry moved to root B
    let lab = Lab::new();
    let (home, old_root) = home_with_workspaces(&lab);
    let started = start_gamma(&lab, &home);
    assert!(started.status.success(), "{started:?}");
    let workspace = old_root.join("feat-gamma");
    std::fs::remove_dir_all(&workspace).expect("remove the workspace directory");
    let new_root = move_workspaces_root(&lab, &home);

    // When: the printed rebuild runs
    let rebuilt = knives(
        &lab,
        &home,
        &[
            "--text",
            "start",
            "feat/gamma",
            "--repo",
            "demo",
            "--force",
            "--why",
            "rebuild",
        ],
    );

    // Then: the workspace is rebuilt where jj recorded it, not under B
    assert!(rebuilt.status.success(), "{rebuilt:?}");
    assert!(
        is_workspace_named(&workspace, &lab.work, "feat-gamma"),
        "the rebuild did not restore {}",
        workspace.display()
    );
    assert!(!new_root.join("feat-gamma").exists());

    // When: its directory vanishes again and the branch is finished
    std::fs::remove_dir_all(&workspace).expect("remove the workspace directory");
    let finished = knives(
        &lab,
        &home,
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    );

    // Then: the registration is forgotten
    assert!(finished.status.success(), "{finished:?}");
    let stdout = String::from_utf8_lossy(&finished.stdout);
    assert!(
        stdout.contains("workspace feat-gamma forgotten"),
        "{stdout}"
    );
    assert_eq!(workspaces_of(&lab.work), vec!["default".to_owned()]);
}

#[test]
fn a_forgotten_workspace_left_on_disk_is_not_found_by_its_stale_record() {
    // Given: feat/gamma started under root A, forgotten with its directory
    // kept (jj keeps the path in its store), and the registry moved to root B
    let lab = Lab::new();
    let (home, old_root) = home_with_workspaces(&lab);
    let started = start_gamma(&lab, &home);
    assert!(started.status.success(), "{started:?}");
    let finished = knives(
        &lab,
        &home,
        &[
            "--text",
            "finish",
            "feat/gamma",
            "--repo",
            "demo",
            "--no-cleanup",
        ],
    );
    assert!(finished.status.success(), "{finished:?}");
    let old = old_root.join("feat-gamma");
    assert!(old.is_dir(), "fixture: directory not kept");
    let new_root = move_workspaces_root(&lab, &home);

    // When: the branch is started again
    let restarted = start_gamma(&lab, &home);

    // Then: the new workspace lands under B and the old directory is untouched
    assert!(restarted.status.success(), "{restarted:?}");
    assert!(is_workspace_named(
        &new_root.join("feat-gamma"),
        &lab.work,
        "feat-gamma"
    ));
    assert!(old.is_dir(), "the old directory was touched");
}

#[test]
fn a_root_inside_the_checkout_refuses_new_workspaces_only() {
    // Given: feat/gamma started under root A, then the registry's root moved
    // inside the checkout
    let lab = Lab::new();
    let (home, old_root) = home_with_workspaces(&lab);
    let started = start_gamma(&lab, &home);
    assert!(started.status.success(), "{started:?}");
    let workspace = old_root.join("feat-gamma");
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.demo]\nupstream = \"{}\"\n\
             origin = \"https://forge.invalid/acme/work.git\"\nworkspaces = \"{}\"\n",
            lab.upstream.display(),
            lab.work.join("future-workspaces").display(),
        ),
    )
    .expect("rewrite registry");

    // When: the existing branch is resumed, and a new branch is started
    let resumed = start_gamma(&lab, &home);
    let fresh = knives(
        &lab,
        &home,
        &[
            "--text",
            "start",
            "feat/delta",
            "--repo",
            "demo",
            "--why",
            "new",
        ],
    );

    // Then: the existing one opens where it is; the new one is refused
    assert!(resumed.status.success(), "{resumed:?}");
    assert!(!fresh.status.success(), "{fresh:?}");
    assert!(
        String::from_utf8_lossy(&fresh.stderr).contains("is inside the checkout"),
        "{fresh:?}"
    );

    // When: the existing branch is finished
    let finished = knives(
        &lab,
        &home,
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    );

    // Then: it is removed from where it is
    assert!(finished.status.success(), "{finished:?}");
    assert!(!workspace.exists(), "finish left {}", workspace.display());
}

/// The lab's directory under a second spelling ([`bind_mount`]): a clone
/// reached as `<root>/home/src/work` is the one at `<lab>/work`, but `..`
/// above the mount point is `<root>/home`, not the lab's parent.
#[cfg(target_os = "linux")]
struct BindMounted {
    lab: Lab,
    /// The config home.
    home: tempfile::TempDir,
    /// The scan root of a caller outside every checkout: `<root>/home`.
    scan_home: PathBuf,
    /// Where the lab's directory is mounted again: `<root>/home/src`.
    mount_point: PathBuf,
    /// The configured workspace root.
    workspaces: PathBuf,
    _root: tempfile::TempDir,
}

#[cfg(target_os = "linux")]
impl BindMounted {
    /// Workspaces rooted outside the lab's directory, at
    /// `<root>/knives-ws/demo`, as a container roots them at
    /// `/data/worktrees/<name>` beside the bind-mounted `/data/src`:
    /// reachable by one spelling only.
    fn new() -> Self {
        Self::build(|root, _| root.join("knives-ws").join("demo"))
    }

    /// Workspaces rooted inside the lab's directory, at `<lab>/ws/demo`, so
    /// that the mount shows them too, as it shows workspaces made beside a
    /// clone in `/data/src`.
    fn with_workspaces_under_the_mount() -> Self {
        Self::build(|_, lab| lab.temp_path().join("ws").join("demo"))
    }

    fn build(workspaces_of: impl FnOnce(&Path, &Lab) -> PathBuf) -> Self {
        bind_mount::assert_available();
        let root = tempfile::tempdir().expect("create root");
        let lab = Lab::new_in(root.path());
        let scan_home = root.path().join("home");
        let mount_point = scan_home.join("src");
        std::fs::create_dir_all(&mount_point).expect("create mount point");
        let workspaces = workspaces_of(root.path(), &lab);
        let home = tempfile::tempdir().expect("create config home");
        let mounted = Self {
            lab,
            home,
            scan_home,
            mount_point,
            workspaces,
            _root: root,
        };
        mounted.root_workspaces_at(&mounted.workspaces);
        mounted
    }

    /// Point the registry's `workspaces` at `workspaces`.
    fn root_workspaces_at(&self, workspaces: &Path) {
        std::fs::write(
            self.home.path().join("repos.toml"),
            format!(
                "[repos.demo]\nupstream = \"{}\"\n\
                 origin = \"https://forge.invalid/acme/work.git\"\nworkspaces = \"{}\"\n",
                self.lab.upstream.display(),
                workspaces.display(),
            ),
        )
        .expect("write registry");
    }

    /// The lab's directory shown at [`Self::mount_point`].
    fn mount(&self) -> Mount<'_> {
        Mount {
            source: self.lab.temp_path(),
            mount_point: &self.mount_point,
        }
    }

    /// `path`, inside the lab's directory, as the mount spells it.
    fn through_mount(&self, path: &Path) -> PathBuf {
        self.mount().spell(path)
    }

    /// knives run by `owner` from the scan root, outside every checkout, in
    /// a user and mount namespace of its own where the lab's directory is
    /// mounted at [`Self::mount_point`]: the scan of `HOME` finds the clone
    /// only through the mount.
    fn knives_through_mount(&self, owner: &str, args: &[&str]) -> std::process::Output {
        self.knives_through_mount_as(
            Through {
                owner: Some(owner),
                directory: &self.scan_home,
                sleeper: None,
            },
            args,
        )
    }

    /// [`Self::knives_through_mount`], run as `through` says.
    fn knives_through_mount_as(&self, through: Through<'_>, args: &[&str]) -> std::process::Output {
        let knives = lab::knives_command(&self.scan_home, self.home.path(), &self.scan_home, args);
        self.run_through_mount(&knives, through)
    }

    /// `jj` with `args`, run in `directory` as the mount spells it, as a
    /// person or an older knives working through `~/src` ran it.
    fn jj_through_mount(&self, directory: &Path, args: &[&str]) -> std::process::Output {
        let mut jj = std::process::Command::new("jj");
        jj.args(args);
        self.run_through_mount(
            &jj,
            Through {
                owner: None,
                directory,
                sleeper: None,
            },
        )
    }

    /// `command` run as `through` says, where the lab's directory is mounted
    /// at [`Self::mount_point`] ([`Mount::run`]).
    fn run_through_mount(
        &self,
        command: &std::process::Command,
        through: Through<'_>,
    ) -> std::process::Output {
        self.mount().run(command, through)
    }
}

#[cfg(target_os = "linux")]
#[test]
fn finish_through_a_bind_mounted_clone_removes_the_workspace_start_made() {
    // Given: feat/gamma started from the clone's own spelling, into the
    // configured root outside the lab's directory
    let mounted = BindMounted::new();
    let started = start_gamma(&mounted.lab, &mounted.home);
    assert!(started.status.success(), "{started:?}");
    let workspace = mounted.workspaces.join("feat-gamma");
    assert!(workspace.is_dir(), "fixture: workspace not created");

    // When: the owner finishes it by name from outside every checkout, where
    // the clone is found through the bind mount
    let finished = mounted.knives_through_mount(
        "ses_fff688",
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    );

    // Then: the directory start made is removed, not looked for under the
    // mount point's parent, and the workspace is no longer registered
    assert!(
        finished.status.success(),
        "finish failed: {}",
        String::from_utf8_lossy(&finished.stderr)
    );
    assert!(
        !workspace.exists(),
        "finish left {}: {}",
        workspace.display(),
        String::from_utf8_lossy(&finished.stdout)
    );
    assert_eq!(workspaces_of(&mounted.lab.work), vec!["default".to_owned()]);
}

#[cfg(target_os = "linux")]
#[test]
fn start_through_a_bind_mounted_clone_resumes_the_workspace_where_it_is() {
    // Given: feat/gamma started from the clone's own spelling, into the
    // configured root outside the lab's directory
    let mounted = BindMounted::new();
    let started = start_gamma(&mounted.lab, &mounted.home);
    assert!(started.status.success(), "{started:?}");
    let workspace = mounted.workspaces.join("feat-gamma");
    assert!(workspace.is_dir(), "fixture: workspace not created");

    // When: the owner starts it again by name from outside every checkout,
    // where the clone is found through the bind mount
    let resumed = mounted.knives_through_mount(
        "ses_fff688",
        &[
            "--text",
            "start",
            "feat/gamma",
            "--repo",
            "demo",
            "--why",
            "port it",
        ],
    );

    // Then: it resumes in the workspace start made, rather than calling it
    // missing under the mount point's parent and offering a `--force` rebuild
    // that would forget it
    let stdout = String::from_utf8_lossy(&resumed.stdout);
    assert!(
        resumed.status.success(),
        "start failed: {}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert!(
        stdout.contains(&format!("workspace {} at ", workspace.display())),
        "start did not resume in {}: {stdout}",
        workspace.display()
    );
    assert_eq!(
        workspaces_of(&mounted.lab.work),
        vec!["default".to_owned(), "feat-gamma".to_owned()]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn finish_through_a_bind_mounted_clone_finds_a_workspace_made_under_an_earlier_root() {
    // Given: feat/gamma started from the clone's own spelling under root A,
    // then the registry moved to root B, so that only the path jj recorded
    // says where the workspace is
    let mounted = BindMounted::new();
    let started = start_gamma(&mounted.lab, &mounted.home);
    assert!(started.status.success(), "{started:?}");
    let workspace = mounted.workspaces.join("feat-gamma");
    assert!(workspace.is_dir(), "fixture: workspace not created");
    let moved = mounted
        .workspaces
        .parent()
        .expect("root parent")
        .join("moved");
    mounted.root_workspaces_at(&moved);

    // When: the owner finishes it by name from outside every checkout, where
    // the clone is found through the bind mount
    let finished = mounted.knives_through_mount(
        "ses_fff688",
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    );

    // Then: jj's record is read against the clone's one spelling, and names
    // the directory start made
    assert!(
        finished.status.success(),
        "finish failed: {}",
        String::from_utf8_lossy(&finished.stderr)
    );
    assert!(
        !workspace.exists(),
        "finish left {}: {}",
        workspace.display(),
        String::from_utf8_lossy(&finished.stdout)
    );
    assert_eq!(workspaces_of(&mounted.lab.work), vec!["default".to_owned()]);
}

#[cfg(target_os = "linux")]
#[test]
fn finish_refuses_while_a_process_works_in_the_workspace_through_a_bind_mount() {
    // Given: feat/gamma started from the clone's own spelling, and a process
    // working in its workspace as the bind mount spells it
    let mounted = BindMounted::with_workspaces_under_the_mount();
    let started = start_gamma(&mounted.lab, &mounted.home);
    assert!(started.status.success(), "{started:?}");
    let workspace = mounted.workspaces.join("feat-gamma");
    assert!(workspace.is_dir(), "fixture: workspace not created");
    let through_mount = mounted.through_mount(&workspace);
    let finish = ["--text", "finish", "feat/gamma", "--repo", "demo"];

    // When: the owner finishes it while that process runs
    let refused = mounted.knives_through_mount_as(
        Through {
            owner: Some("ses_fff688"),
            directory: &mounted.scan_home,
            sleeper: Some(&through_mount),
        },
        &finish,
    );

    // Then: the process counts, whichever spelling it entered by: finish
    // refuses and names it, and the workspace stays
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(
        refused.status.code(),
        Some(2),
        "stdout: {}\nstderr: {stderr}",
        String::from_utf8_lossy(&refused.stdout)
    );
    assert!(stderr.contains("(sleep 120)"), "stderr: {stderr}");
    assert!(workspace.is_dir(), "the workspace directory was removed");
    assert_eq!(
        workspaces_of(&mounted.lab.work),
        vec!["default".to_owned(), "feat-gamma".to_owned()]
    );

    // When: the process is gone
    let finished = mounted.knives_through_mount("ses_fff688", &finish);

    // Then: finish goes through and removes the workspace
    assert!(
        finished.status.success(),
        "finish failed: {}",
        String::from_utf8_lossy(&finished.stderr)
    );
    assert!(
        !workspace.exists(),
        "finish left {}: {}",
        workspace.display(),
        String::from_utf8_lossy(&finished.stdout)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn standing_in_the_workspace_through_a_bind_mount_is_possession() {
    // Given: feat/gamma started by one owner from the clone's own spelling
    let mounted = BindMounted::with_workspaces_under_the_mount();
    let started = start_gamma(&mounted.lab, &mounted.home);
    assert!(started.status.success(), "{started:?}");
    let workspace = mounted.workspaces.join("feat-gamma");
    assert!(workspace.is_dir(), "fixture: workspace not created");
    let through_mount = mounted.through_mount(&workspace);

    // When: another identity starts the branch from inside the workspace, as
    // the bind mount spells it
    let resumed = mounted.knives_through_mount_as(
        Through {
            owner: Some("ses_aaa111"),
            directory: &through_mount,
            sleeper: None,
        },
        &[
            "--text",
            "start",
            "feat/gamma",
            "--repo",
            "demo",
            "--why",
            "take over",
        ],
    );

    // Then: standing in the workspace is possession, whichever spelling the
    // shell entered by
    assert!(
        resumed.status.success(),
        "start from inside the workspace was refused: {}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert!(
        String::from_utf8_lossy(&resumed.stdout).contains("resumed via workspace possession"),
        "{}",
        String::from_utf8_lossy(&resumed.stdout)
    );

    // When: the claim's owner finishes the branch from inside the workspace,
    // the same way
    let finished = mounted.knives_through_mount_as(
        Through {
            owner: Some("ses_fff688"),
            directory: &through_mount,
            sleeper: None,
        },
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    );

    // Then: the workspace is removed
    assert!(
        finished.status.success(),
        "finish from inside the workspace failed: {}",
        String::from_utf8_lossy(&finished.stderr)
    );
    assert!(
        !workspace.exists(),
        "finish left {}: {}",
        workspace.display(),
        String::from_utf8_lossy(&finished.stdout)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_workspace_jj_added_through_a_bind_mount_is_adopted_and_finished() {
    // Given: feat-gamma's workspace added by jj run in the clone as the bind
    // mount spells it, as a person or an older knives working through `~/src`
    // left one: its pointer to the repository names the store through the
    // mount, and jj recorded its path relative to that spelling
    let mounted = BindMounted::new();
    let workspace = mounted.workspaces.join("feat-gamma");
    std::fs::create_dir_all(&mounted.workspaces).expect("create workspaces root");
    let added = mounted.jj_through_mount(
        &mounted.through_mount(&mounted.lab.work),
        &[
            "workspace",
            "add",
            "--name",
            "feat-gamma",
            workspace.to_str().expect("utf-8 path"),
        ],
    );
    assert!(added.status.success(), "{added:?}");

    // When: the owner starts the branch, then finishes it, by name from
    // outside every checkout
    let started = mounted.knives_through_mount(
        "ses_fff688",
        &[
            "--text",
            "start",
            "feat/gamma",
            "--repo",
            "demo",
            "--why",
            "port it",
        ],
    );
    let finished = mounted.knives_through_mount(
        "ses_fff688",
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    );

    // Then: the workspace is this checkout's whichever spelling its pointer
    // used: it is adopted, then removed
    assert!(
        started.status.success()
            && String::from_utf8_lossy(&started.stdout).contains("adopted existing workspace"),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&started.stdout),
        String::from_utf8_lossy(&started.stderr)
    );
    assert!(
        finished.status.success(),
        "finish failed: {}",
        String::from_utf8_lossy(&finished.stderr)
    );
    assert!(
        !workspace.exists(),
        "finish left {}: {}",
        workspace.display(),
        String::from_utf8_lossy(&finished.stdout)
    );
    assert_eq!(workspaces_of(&mounted.lab.work), vec!["default".to_owned()]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_workspace_jj_added_through_a_bind_mount_and_forgotten_is_registered_again() {
    // Given: feat-gamma's workspace added by jj run in the clone as the bind
    // mount spells it, with work in it, then forgotten with its directory
    // left on disk, as `finish --no-cleanup` leaves one: its pointer to the
    // repository names the store through the mount, so jj reads it only
    // where the mount is
    let mounted = BindMounted::new();
    let workspace = mounted.workspaces.join("feat-gamma");
    std::fs::create_dir_all(&mounted.workspaces).expect("create workspaces root");
    let added = mounted.jj_through_mount(
        &mounted.through_mount(&mounted.lab.work),
        &[
            "workspace",
            "add",
            "--name",
            "feat-gamma",
            workspace.to_str().expect("utf-8 path"),
        ],
    );
    assert!(added.status.success(), "{added:?}");
    std::fs::write(workspace.join("in-progress.txt"), "keep this\n").expect("write work");
    let change_of = || {
        let log = mounted.jj_through_mount(
            &workspace,
            &["log", "--no-graph", "-r", "@", "-T", "change_id"],
        );
        assert!(log.status.success(), "{log:?}");
        String::from_utf8(log.stdout).expect("utf-8 change id")
    };
    let change = change_of();
    mounted.lab.jj_work(["workspace", "forget", "feat-gamma"]);
    assert_eq!(workspaces_of(&mounted.lab.work), vec!["default".to_owned()]);

    // When: the owner starts the branch by name from outside every checkout
    let started = mounted.knives_through_mount(
        "ses_fff688",
        &[
            "--text",
            "start",
            "feat/gamma",
            "--repo",
            "demo",
            "--why",
            "resume it",
        ],
    );

    // Then: the directory is this checkout's workspace whichever spelling its
    // pointer used: jj is told about it again, on the working copy it had
    assert!(
        started.status.success()
            && String::from_utf8_lossy(&started.stdout).contains("adopted existing workspace"),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&started.stdout),
        String::from_utf8_lossy(&started.stderr)
    );
    assert_eq!(
        workspaces_of(&mounted.lab.work),
        vec!["default".to_owned(), "feat-gamma".to_owned()]
    );
    assert_eq!(change_of(), change);
    assert!(workspace.join("in-progress.txt").is_file());
}

#[cfg(target_os = "linux")]
#[test]
fn a_root_spelled_through_a_bind_mount_into_the_checkout_refuses_new_workspaces() {
    // Given: `workspaces` naming a directory inside the checkout, spelled
    // through the bind mount
    let mounted = BindMounted::new();
    let inside = mounted.lab.work.join(".worktrees");
    std::fs::create_dir(&inside).expect("create the directory inside the checkout");
    mounted.root_workspaces_at(&mounted.through_mount(&inside));

    // When: a new branch is started by name from outside every checkout
    let refused = mounted.knives_through_mount(
        "ses_fff688",
        &[
            "--text",
            "start",
            "feat/delta",
            "--repo",
            "demo",
            "--why",
            "new",
        ],
    );

    // Then: the root is judged where it lands, inside the checkout, and refused
    assert!(
        !refused.status.success()
            && String::from_utf8_lossy(&refused.stderr).contains("is inside the checkout"),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(!inside.join("feat-delta").exists());
}

/// `knives finish feat/gamma --repo demo`, as text.
#[cfg(target_os = "linux")]
const FINISH_GAMMA: [&str; 5] = ["--text", "finish", "feat/gamma", "--repo", "demo"];

/// `knives start feat/gamma --repo demo --why "port it"`, as text.
#[cfg(target_os = "linux")]
const START_GAMMA: [&str; 7] = [
    "--text",
    "start",
    "feat/gamma",
    "--repo",
    "demo",
    "--why",
    "port it",
];

#[cfg(target_os = "linux")]
impl BindMounted {
    /// Workspaces rooted beside the mount point, at `<root>/home/old-root`:
    /// jj's record of one, written through the mount, reads
    /// `<root>/old-root/<name>` against the clone's own spelling, a directory
    /// beside the lab's that nothing made.
    fn with_workspaces_beside_the_mount_point() -> Self {
        Self::build(|root, _| root.join("home").join("old-root"))
    }

    /// Where jj's record of a workspace at `workspace`, written through the
    /// mount, lands when read against the clone's own spelling: the lab's
    /// directory sits one level above the clone, where the mount point sits
    /// two, so the record's walk up lands one level higher.
    fn misread(&self, workspace: &Path) -> PathBuf {
        let root = self.scan_home.parent().expect("root");
        root.join(
            workspace
                .strip_prefix(&self.scan_home)
                .expect("a workspace under the scan root"),
        )
    }

    /// feat-gamma's workspace added at `workspace` by jj run in the clone as
    /// the mount spells it, as a person or an older knives working through
    /// `~/src` left one.
    fn add_gamma_through_mount(&self, workspace: &Path) {
        std::fs::create_dir_all(workspace.parent().expect("workspace parent"))
            .expect("create workspaces root");
        let added = self.jj_through_mount(
            &self.through_mount(&self.lab.work),
            &[
                "workspace",
                "add",
                "--name",
                "feat-gamma",
                workspace.to_str().expect("utf-8 path"),
            ],
        );
        assert!(added.status.success(), "{added:?}");
    }

    /// knives run by `owner` from the scan root, where `before` are mounted,
    /// then the lab's directory at [`Self::mount_point`], then `after`.
    fn knives_through_mounts(
        &self,
        owner: &str,
        (before, after): (&[Mount<'_>], &[Mount<'_>]),
        args: &[&str],
    ) -> std::process::Output {
        let knives = lab::knives_command(&self.scan_home, self.home.path(), &self.scan_home, args);
        let mounts: Vec<Mount<'_>> = before
            .iter()
            .copied()
            .chain([self.mount()])
            .chain(after.iter().copied())
            .collect();
        bind_mount::run_mounted(
            &mounts,
            &knives,
            Through {
                owner: Some(owner),
                directory: &self.scan_home,
                sleeper: None,
            },
        )
    }
}

/// Whether the state file in `home` holds a claim of `branch`.
#[cfg(target_os = "linux")]
fn claimed(home: &tempfile::TempDir, branch: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(home.path().join("state.json")) else {
        return false;
    };
    let state: serde_json::Value = serde_json::from_str(&text).expect("the state file is JSON");
    state
        .get("claims")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|claims| {
            claims
                .values()
                .any(|claim| claim.get("branch").is_some_and(|name| name == branch))
        })
}

/// The state file in `home` without what `start` recorded of its
/// workspaces, as an older knives that recorded none left it.
#[cfg(target_os = "linux")]
fn drop_workspace_records(home: &tempfile::TempDir) {
    let path = home.path().join("state.json");
    let mut state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read the state file"))
            .expect("the state file is JSON");
    state
        .as_object_mut()
        .expect("the state file is an object")
        .remove("workspaces");
    std::fs::write(&path, state.to_string()).expect("write the state file");
}

/// A separate copy of the workspace at `from`, put at `to`, that reads as
/// `checkout`'s workspace of the same name wherever it sits: its pointer to
/// the repository names the store by its absolute path. Returns a file only
/// the copy holds.
#[cfg(target_os = "linux")]
fn copy_workspace(from: &Path, to: &Path, checkout: &Path) -> PathBuf {
    std::fs::create_dir_all(to.parent().expect("copy parent")).expect("create the copy's parent");
    let copied = std::process::Command::new("cp")
        .arg("-a")
        .arg(from)
        .arg(to)
        .status()
        .expect("run cp");
    assert!(copied.success(), "fixture: cp -a {} failed", from.display());
    let store = checkout
        .join(".jj/repo")
        .canonicalize()
        .expect("the checkout's store");
    std::fs::write(to.join(".jj/repo"), store.as_os_str().as_encoded_bytes())
        .expect("point the copy at the store");
    let only = to.join("copy-only.txt");
    std::fs::write(&only, "the copy's own\n").expect("mark the copy");
    only
}

#[cfg(target_os = "linux")]
#[test]
fn finish_through_a_bind_mount_removes_a_workspace_jj_recorded_through_it_under_an_earlier_root() {
    // Given: feat-gamma's workspace added by jj through the bind mount under
    // `<root>/home/old-root`, adopted by `start`, and the registry then moved
    // to another root, so that only jj's record says where the workspace is
    let mounted = BindMounted::with_workspaces_beside_the_mount_point();
    let workspace = mounted.workspaces.join("feat-gamma");
    mounted.add_gamma_through_mount(&workspace);
    let started = mounted.knives_through_mount("ses_fff688", &START_GAMMA);
    assert!(
        String::from_utf8_lossy(&started.stdout).contains("adopted existing workspace"),
        "{started:?}"
    );
    mounted.root_workspaces_at(&mounted.scan_home.join("new-root"));

    // When: the owner finishes it through the mount
    let finished = mounted.knives_through_mount("ses_fff688", &FINISH_GAMMA);

    // Then: jj's record is read against the spelling that wrote it, and the
    // workspace is removed, not looked for beside the lab's directory
    let out = format!("{finished:?}");
    assert!(finished.status.success(), "{out}");
    assert!(
        !workspace.exists(),
        "finish left {}: {out}",
        workspace.display()
    );
    assert_eq!(workspaces_of(&mounted.lab.work), vec!["default".to_owned()]);
}

#[cfg(target_os = "linux")]
#[test]
fn finish_through_a_bind_mount_removes_the_workspace_start_opened_and_not_a_copy_of_it() {
    // Given: the workspace of the case above, and a separate copy of it
    // where jj's record lands when read against the clone's own spelling
    let mounted = BindMounted::with_workspaces_beside_the_mount_point();
    let workspace = mounted.workspaces.join("feat-gamma");
    mounted.add_gamma_through_mount(&workspace);
    let started = mounted.knives_through_mount("ses_fff688", &START_GAMMA);
    assert!(started.status.success(), "{started:?}");
    mounted.root_workspaces_at(&mounted.scan_home.join("new-root"));
    let copy = mounted.misread(&workspace);
    let copy_only = copy_workspace(&workspace, &copy, &mounted.lab.work);

    // When: the owner finishes it through the mount
    let finished = mounted.knives_through_mount("ses_fff688", &FINISH_GAMMA);

    // Then: the directory start opened is the one removed; the copy and the
    // file only it holds stay
    let out = format!("{finished:?}");
    assert!(finished.status.success(), "{out}");
    assert!(
        !workspace.exists(),
        "finish left {}: {out}",
        workspace.display()
    );
    assert!(copy_only.is_file(), "finish removed the copy: {out}");
    assert_eq!(workspaces_of(&mounted.lab.work), vec!["default".to_owned()]);
}

#[cfg(target_os = "linux")]
#[test]
fn finish_refuses_two_directories_jj_records_for_a_claim_that_names_neither() {
    // Given: the workspace and its copy of the case above, under a claim
    // whose state records no directory, as an older knives took it
    let mounted = BindMounted::with_workspaces_beside_the_mount_point();
    let workspace = mounted.workspaces.join("feat-gamma");
    mounted.add_gamma_through_mount(&workspace);
    let started = mounted.knives_through_mount("ses_fff688", &START_GAMMA);
    assert!(started.status.success(), "{started:?}");
    mounted.root_workspaces_at(&mounted.scan_home.join("new-root"));
    let copy = mounted.misread(&workspace);
    let copy_only = copy_workspace(&workspace, &copy, &mounted.lab.work);
    drop_workspace_records(&mounted.home);

    // When: the owner finishes it through the mount
    let refused = mounted.knives_through_mount("ses_fff688", &FINISH_GAMMA);

    // Then: nothing says which directory is the claim's: finish names both
    // and changes nothing, the claim and the registration included
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    for directory in [&workspace, &copy] {
        assert!(
            stderr.contains(&directory.display().to_string()),
            "the refusal does not name {}: {stderr}",
            directory.display()
        );
        assert!(
            directory.join(".jj").is_dir(),
            "{} was removed",
            directory.display()
        );
    }
    assert!(copy_only.is_file(), "{stderr}");
    assert!(
        claimed(&mounted.home, "feat/gamma"),
        "the claim was released"
    );
    assert_eq!(
        workspaces_of(&mounted.lab.work),
        vec!["default".to_owned(), "feat-gamma".to_owned()]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn finish_refuses_a_copy_put_in_place_of_the_workspace_start_opened() {
    // Given: feat/gamma started, then its directory replaced by a copy of
    // it at the same path
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    assert!(start_gamma(&lab, &home).status.success());
    let workspace = workspaces.join("feat-gamma");
    let aside = workspaces.join("feat-gamma.copy");
    let copy_only = copy_workspace(&workspace, &aside, &lab.work);
    std::fs::remove_dir_all(&workspace).expect("remove the workspace start opened");
    std::fs::rename(&aside, &workspace).expect("put the copy in its place");
    let copy_only = workspace.join(copy_only.file_name().expect("file name"));

    // When: the owner finishes the branch
    let refused = knives(&lab, &home, &FINISH_GAMMA);

    // Then: the copy is not the directory start opened: finish says so,
    // names the path, and changes nothing
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    assert!(
        stderr.contains("a copy of it, or one made since")
            && stderr.contains(&workspace.display().to_string()),
        "{stderr}"
    );
    assert!(copy_only.is_file(), "{stderr}");
    assert!(claimed(&home, "feat/gamma"), "the claim was released");
    assert_eq!(
        workspaces_of(&lab.work),
        vec!["default".to_owned(), "feat-gamma".to_owned()]
    );

    // When: the owner takes the copy as the workspace with `start`, then
    // finishes again
    assert!(start_gamma(&lab, &home).status.success());
    let finished = knives(&lab, &home, &FINISH_GAMMA);

    // Then: the copy is the workspace now, and finish removes it
    assert!(finished.status.success(), "{finished:?}");
    assert!(!workspace.exists(), "{finished:?}");
    assert_eq!(workspaces_of(&lab.work), vec!["default".to_owned()]);
}

#[cfg(target_os = "linux")]
#[test]
fn finish_refuses_to_remove_a_workspace_that_holds_another_owners_workspace_bound_in_it() {
    // Given: feat/gamma and feat/delta started by two owners, and feat/delta's
    // workspace bound at an ignored `nested` directory inside feat-gamma's,
    // in the namespace where the lab's directory is mounted
    let mounted = BindMounted::new();
    assert!(start_gamma(&mounted.lab, &mounted.home).status.success());
    let delta_started = lab::knives_command(
        &mounted.lab.work,
        mounted.home.path(),
        mounted.lab.temp_path(),
        &[
            "--text",
            "start",
            "feat/delta",
            "--repo",
            "demo",
            "--why",
            "theirs",
        ],
    )
    .env("KNIVES_OWNER", "ses_aaa111")
    .output()
    .expect("start feat/delta");
    assert!(delta_started.status.success(), "{delta_started:?}");
    let gamma = mounted.workspaces.join("feat-gamma");
    let delta = mounted.workspaces.join("feat-delta");
    let theirs = delta.join("theirs.txt");
    std::fs::write(&theirs, "feat/delta's work\n").expect("write feat/delta's work");
    let nested = gamma.join("nested");
    std::fs::create_dir(&nested).expect("create the mount point");
    std::fs::write(gamma.join(".gitignore"), "nested/\n").expect("ignore the mount point");

    // When: feat/gamma's owner finishes it through the mounts
    let refused = mounted.knives_through_mounts(
        "ses_fff688",
        (
            &[],
            &[Mount {
                source: &delta,
                mount_point: &nested,
            }],
        ),
        &FINISH_GAMMA,
    );

    // Then: finish names the mount and removes nothing: feat/delta's files,
    // feat-gamma's directory, both registrations and the claim stay
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    assert!(
        stderr.contains("holds a mount at") && stderr.contains(&nested.display().to_string()),
        "{stderr}"
    );
    assert!(theirs.is_file(), "feat/delta's work was deleted: {stderr}");
    assert!(delta.join(".jj/repo").is_file(), "{stderr}");
    assert!(gamma.join(".jj").is_dir(), "{stderr}");
    assert!(
        claimed(&mounted.home, "feat/gamma"),
        "the claim was released"
    );
    assert_eq!(
        workspaces_of(&mounted.lab.work),
        vec![
            "default".to_owned(),
            "feat-delta".to_owned(),
            "feat-gamma".to_owned()
        ]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn finish_through_a_bind_mount_over_a_mount_at_the_clone_removes_the_workspace() {
    // Given: feat/gamma started from the clone's own spelling, the registry
    // then moved to another root, and, in the namespace, a directory mounted
    // at `<root>/home/src/work` before the lab's directory is mounted over
    // `<root>/home/src`: the mount table still lists the hidden mount, at
    // the longer point
    let mounted = BindMounted::new();
    assert!(start_gamma(&mounted.lab, &mounted.home).status.success());
    let workspace = mounted.workspaces.join("feat-gamma");
    let hidden_point = mounted.mount_point.join("work");
    std::fs::create_dir(&hidden_point).expect("create the hidden mount point");
    let hidden = tempfile::tempdir().expect("create the hidden directory");
    mounted.root_workspaces_at(&mounted.scan_home.join("new-root"));

    // When: the owner finishes it through the mounts
    let finished = mounted.knives_through_mounts(
        "ses_fff688",
        (
            &[Mount {
                source: hidden.path(),
                mount_point: &hidden_point,
            }],
            &[],
        ),
        &FINISH_GAMMA,
    );

    // Then: the clone is read through the mount that serves it, and the
    // workspace is removed
    let out = format!("{finished:?}");
    assert!(finished.status.success(), "{out}");
    assert!(
        !workspace.exists(),
        "finish left {}: {out}",
        workspace.display()
    );
    assert_eq!(workspaces_of(&mounted.lab.work), vec!["default".to_owned()]);
}

#[cfg(target_os = "linux")]
#[test]
fn finish_keeps_the_registration_of_a_workspace_a_covering_mount_hides() {
    // Given: feat/gamma started from the clone's own spelling, and, in the
    // namespace, the workspaces' parent mounted on itself and then covered
    // by an empty directory mounted at the same point
    let mounted = BindMounted::new();
    assert!(start_gamma(&mounted.lab, &mounted.home).status.success());
    let workspace = mounted.workspaces.join("feat-gamma");
    let parent = mounted
        .workspaces
        .parent()
        .expect("workspaces parent")
        .to_owned();
    let empty = tempfile::tempdir().expect("create the covering directory");

    // When: the owner finishes it through the mounts
    let refused = mounted.knives_through_mounts(
        "ses_fff688",
        (
            &[],
            &[
                Mount {
                    source: &parent,
                    mount_point: &parent,
                },
                Mount {
                    source: empty.path(),
                    mount_point: &parent,
                },
            ],
        ),
        &FINISH_GAMMA,
    );

    // Then: the workspace cannot be reached, so it is not forgotten: finish
    // names the covered mount and changes nothing
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    assert!(
        stderr.contains("covered by a later mount")
            && stderr.contains(&parent.display().to_string()),
        "{stderr}"
    );
    assert!(workspace.join(".jj").is_dir(), "{stderr}");
    assert!(
        claimed(&mounted.home, "feat/gamma"),
        "the claim was released"
    );
    assert_eq!(
        workspaces_of(&mounted.lab.work),
        vec!["default".to_owned(), "feat-gamma".to_owned()]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn finish_keeps_the_registration_while_the_workspace_directory_remains() {
    // Given: feat/gamma started from the clone's own spelling, and, in the
    // namespace, its workspace mounted on itself: the directory is the mount
    // it is reached through, and the kernel refuses to remove a mount point
    let mounted = BindMounted::new();
    assert!(start_gamma(&mounted.lab, &mounted.home).status.success());
    let workspace = mounted.workspaces.join("feat-gamma");

    // When: the owner finishes it through the mounts
    let finished = mounted.knives_through_mounts(
        "ses_fff688",
        (
            &[],
            &[Mount {
                source: &workspace,
                mount_point: &workspace,
            }],
        ),
        &FINISH_GAMMA,
    );

    // Then: the directory is a mount point, which no removal takes, so
    // nothing in it is removed, its registration and the claim are kept and
    // the exit says the finish is not done
    let stdout = String::from_utf8_lossy(&finished.stdout);
    assert_eq!(finished.status.code(), Some(3), "{finished:?}");
    assert!(
        stdout.contains("not forgotten (its directory is still there")
            && stdout.contains("could not be removed")
            && stdout.contains("claim kept;"),
        "{stdout}"
    );
    assert!(workspace.join(".jj").is_dir(), "{stdout}");
    assert_eq!(
        workspaces_of(&mounted.lab.work),
        vec!["default".to_owned(), "feat-gamma".to_owned()]
    );
    assert!(
        claimed(&mounted.home, "feat/gamma"),
        "the claim was released: {stdout}"
    );
}

/// `finish feat/gamma` by its owner where one empty directory is mounted at
/// `covered`, a directory at or above its workspace.
#[cfg(target_os = "linux")]
fn finish_under_one_mount(mounted: &BindMounted, covered: &Path) -> std::process::Output {
    let empty = tempfile::tempdir().expect("create the covering directory");
    mounted.knives_through_mounts(
        "ses_fff688",
        (
            &[],
            &[Mount {
                source: empty.path(),
                mount_point: covered,
            }],
        ),
        &FINISH_GAMMA,
    )
}

/// Asserts that `refused` named the mount at `covered` and changed nothing:
/// the edit at `edit`, the claim and the registration stay.
#[cfg(target_os = "linux")]
fn assert_refused_under_mount(
    mounted: &BindMounted,
    refused: &std::process::Output,
    (covered, edit): (&Path, &Path),
) {
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    assert!(
        stderr.contains(&format!("the mount at {} now", covered.display())),
        "{stderr}"
    );
    assert!(edit.is_file(), "{stderr}");
    assert!(
        claimed(&mounted.home, "feat/gamma"),
        "the claim was released: {stderr}"
    );
    assert_eq!(
        workspaces_of(&mounted.lab.work),
        vec!["default".to_owned(), "feat-gamma".to_owned()]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn finish_keeps_the_registration_of_a_workspace_one_mount_over_its_parent_hides() {
    // Given: feat/gamma started from the clone's own spelling, with an edit
    // no jj command has seen
    let mounted = BindMounted::new();
    assert!(start_gamma(&mounted.lab, &mounted.home).status.success());
    let workspace = mounted.workspaces.join("feat-gamma");
    let edit = workspace.join("notes.txt");
    std::fs::write(&edit, "draft\n").expect("write the edit");

    // When: the owner finishes it where one empty directory is mounted over
    // the workspace's parent
    let refused = finish_under_one_mount(&mounted, &mounted.workspaces);

    // Then: the workspace cannot be seen, and nothing says it is gone, so
    // finish names the mount and changes nothing
    assert_refused_under_mount(&mounted, &refused, (&mounted.workspaces, &edit));

    // When: it is finished again, as the refusal says, with nothing mounted
    let finished = knives(&mounted.lab, &mounted.home, &FINISH_GAMMA);

    // Then: the workspace goes, then its registration
    assert!(finished.status.success(), "{finished:?}");
    assert!(
        std::fs::symlink_metadata(&workspace).is_err(),
        "{finished:?}"
    );
    assert_eq!(workspaces_of(&mounted.lab.work), vec!["default".to_owned()]);
}

#[cfg(target_os = "linux")]
#[test]
fn finish_keeps_the_registration_of_a_workspace_one_mount_over_it_hides() {
    // Given: feat/gamma started from the clone's own spelling, with an edit
    // no jj command has seen
    let mounted = BindMounted::new();
    assert!(start_gamma(&mounted.lab, &mounted.home).status.success());
    let workspace = mounted.workspaces.join("feat-gamma");
    let edit = workspace.join("notes.txt");
    std::fs::write(&edit, "draft\n").expect("write the edit");

    // When: the owner finishes it where one empty directory is mounted over
    // the workspace itself
    let refused = finish_under_one_mount(&mounted, &workspace);

    // Then: finish names the mount and changes nothing
    assert_refused_under_mount(&mounted, &refused, (&workspace, &edit));
}

/// Whether the state file in `home` records which directory `start` opened
/// as a workspace.
#[cfg(target_os = "linux")]
fn stamped(home: &tempfile::TempDir) -> bool {
    let text =
        std::fs::read_to_string(home.path().join("state.json")).expect("read the state file");
    let state: serde_json::Value = serde_json::from_str(&text).expect("the state file is JSON");
    state
        .get("workspaces")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|recorded| !recorded.is_empty())
}

/// `finish feat/gamma` by its owner while `workspaces`, the directory its
/// workspace is in, cannot be written, so the workspace cannot be removed;
/// the directory is made writable again after.
#[cfg(target_os = "linux")]
fn finish_where_the_workspace_cannot_go(
    lab: &Lab,
    home: &tempfile::TempDir,
    workspaces: &Path,
) -> std::process::Output {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = |bits| std::fs::Permissions::from_mode(bits);
    std::fs::set_permissions(workspaces, mode(0o555)).expect("make the directory read-only");
    let finished = knives(lab, home, &FINISH_GAMMA);
    std::fs::set_permissions(workspaces, mode(0o755)).expect("make the directory writable");
    finished
}

#[cfg(target_os = "linux")]
#[test]
fn finish_keeps_the_record_of_a_workspace_its_removal_left_and_leaves_a_copy_put_there() {
    // Given: feat/gamma started, a separate copy of its workspace beside it,
    // and a finish that could not remove the workspace: the directory it is
    // in could not be written
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    assert!(start_gamma(&lab, &home).status.success());
    let workspace = workspaces.join("feat-gamma");
    let opened = knives::spelling::FileId::of(&workspace).expect("read the workspace");
    let copy = workspaces.join("copy");
    let only = copy_workspace(&workspace, &copy, &lab.work);
    let failed = finish_where_the_workspace_cannot_go(&lab, &home, &workspaces);
    assert_eq!(failed.status.code(), Some(3), "{failed:?}");
    assert_eq!(knives::spelling::FileId::of(&workspace), Some(opened));

    // Then: the record of which directory `start` opened stays with the
    // registration
    assert!(stamped(&home), "the record was cleared: {failed:?}");
    assert!(workspaces_of(&lab.work).contains(&"feat-gamma".to_owned()));

    // When: the directory is moved aside, the copy put in its place, and
    // the branch finished again
    let aside = workspaces.join("moved-aside");
    std::fs::rename(&workspace, &aside).expect("move the workspace aside");
    std::fs::rename(&copy, &workspace).expect("put the copy in its place");
    let refused = knives(&lab, &home, &FINISH_GAMMA);

    // Then: the copy is refused and kept, and so is the registration
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    let kept = workspace.join(only.file_name().expect("the copy's file"));
    assert!(kept.is_file(), "the copy was removed: {refused:?}");
    assert!(aside.join(".jj").is_dir());
    assert!(workspaces_of(&lab.work).contains(&"feat-gamma".to_owned()));
}

#[cfg(target_os = "linux")]
#[test]
fn a_finish_after_a_removal_that_could_not_go_through_removes_the_workspace() {
    // Given: feat/gamma started, and a finish that could not remove its
    // workspace: the directory it is in could not be written
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    assert!(start_gamma(&lab, &home).status.success());
    let workspace = workspaces.join("feat-gamma");
    let failed = finish_where_the_workspace_cannot_go(&lab, &home, &workspaces);
    assert_eq!(failed.status.code(), Some(3), "{failed:?}");
    assert!(workspace.join(".jj").is_dir(), "{failed:?}");
    assert!(
        claimed(&home, "feat/gamma"),
        "the claim was released: {failed:?}"
    );

    // When: the branch is finished again, the directory writable
    let finished = knives(&lab, &home, &FINISH_GAMMA);

    // Then: the workspace goes, then its registration and the record of it
    assert!(finished.status.success(), "{finished:?}");
    assert!(
        std::fs::symlink_metadata(&workspace).is_err(),
        "{finished:?}"
    );
    assert_eq!(workspaces_of(&lab.work), vec!["default".to_owned()]);
    assert!(!stamped(&home), "{finished:?}");
}

/// knives run by its owner in the clone as its own spelling reads it, where
/// the lab's directory is mounted at [`BindMounted::mount_point`] and an
/// empty directory covers `/proc`, so no mount table can be read.
#[cfg(target_os = "linux")]
fn knives_with_no_mount_table(mounted: &BindMounted, args: &[&str]) -> std::process::Output {
    let empty = tempfile::tempdir().expect("create the directory that covers /proc");
    let knives = lab::knives_command(
        &mounted.lab.work,
        mounted.home.path(),
        mounted.lab.temp_path(),
        args,
    );
    bind_mount::run_mounted(
        &[
            mounted.mount(),
            Mount {
                source: empty.path(),
                mount_point: Path::new("/proc"),
            },
        ],
        &knives,
        Through {
            owner: Some("ses_fff688"),
            directory: &mounted.lab.work,
            sleeper: None,
        },
    )
}

#[cfg(target_os = "linux")]
#[test]
fn a_workspace_named_through_a_bind_mount_is_finished_where_no_mount_table_can_be_read() {
    // Given: feat-gamma's workspace added by jj run in the clone as the bind
    // mount spells it, so its pointer names the store through the mount
    let mounted = BindMounted::new();
    let workspace = mounted.workspaces.join("feat-gamma");
    mounted.add_gamma_through_mount(&workspace);

    // When: the owner starts the branch, then finishes it, from the clone's
    // own spelling, where the mount is made but no mount table can be read
    // to join the two spellings
    let started = knives_with_no_mount_table(&mounted, &START_GAMMA);
    let finished = knives_with_no_mount_table(&mounted, &FINISH_GAMMA);

    // Then: the store the pointer names and the clone's store are one
    // directory, by device and inode, so the workspace is this checkout's:
    // it is adopted, then removed with its registration
    assert!(
        started.status.success()
            && String::from_utf8_lossy(&started.stdout).contains("adopted existing workspace"),
        "{started:?}"
    );
    assert!(finished.status.success(), "{finished:?}");
    assert!(
        std::fs::symlink_metadata(&workspace).is_err(),
        "finish left {}: {}",
        workspace.display(),
        String::from_utf8_lossy(&finished.stdout)
    );
    assert_eq!(workspaces_of(&mounted.lab.work), vec!["default".to_owned()]);
}

#[cfg(target_os = "linux")]
#[test]
fn finish_removes_a_workspace_whose_pointer_names_the_clone_through_a_symbolic_link() {
    // Given: a symbolic link to the lab's directory, as `~/src` links to
    // `/data/src` on some machines, and feat-gamma's workspace with its
    // pointer to the repository naming the store through the link
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    let link = home.path().join("src");
    std::os::unix::fs::symlink(lab.temp_path(), &link).expect("link the lab's directory");
    let workspace = workspaces.join("feat-gamma");
    std::fs::create_dir_all(&workspaces).expect("create workspaces root");
    knives::jj::add_workspace(&lab.work, "feat-gamma", &workspace, "main@upstream")
        .expect("add the workspace");
    let store = link
        .join(
            lab.work
                .strip_prefix(lab.temp_path())
                .expect("the clone is in the lab"),
        )
        .join(".jj/repo");
    std::fs::write(
        workspace.join(".jj/repo"),
        store.as_os_str().as_encoded_bytes(),
    )
    .expect("point the workspace at the store through the link");

    // When: the owner starts the branch, then finishes it
    let started = start_gamma(&lab, &home);
    let finished = knives(&lab, &home, &FINISH_GAMMA);

    // Then: the workspace is this checkout's whichever spelling its pointer
    // used: it is adopted, then removed with its registration
    assert!(
        started.status.success()
            && String::from_utf8_lossy(&started.stdout).contains("adopted existing workspace"),
        "{started:?}"
    );
    assert!(finished.status.success(), "{finished:?}");
    assert!(
        std::fs::symlink_metadata(&workspace).is_err(),
        "{finished:?}"
    );
    assert_eq!(workspaces_of(&lab.work), vec!["default".to_owned()]);
}

#[cfg(target_os = "linux")]
#[test]
fn finish_through_a_bind_mount_clears_the_git_registration_made_through_it() {
    // Given: workspaces rooted inside the lab's directory, which the mount
    // shows too, and feat-gamma's workspace added by jj through the mount, so
    // git registered its worktree as the mount spells it; then the branch
    // started by its owner
    let mounted = BindMounted::with_workspaces_under_the_mount();
    let workspace = mounted.workspaces.join("feat-gamma");
    std::fs::create_dir_all(&mounted.workspaces).expect("create workspaces root");
    let spelled = mounted.through_mount(&workspace);
    let added = mounted.jj_through_mount(
        &mounted.through_mount(&mounted.lab.work),
        &[
            "workspace",
            "add",
            "--name",
            "feat-gamma",
            spelled.to_str().expect("utf-8 path"),
        ],
    );
    assert!(added.status.success(), "{added:?}");
    let registered = format!("worktree {}", spelled.display());
    let before = lab::git_output(&mounted.lab.work, ["worktree", "list", "--porcelain"]);
    assert!(before.contains(&registered), "fixture: {before}");
    let started = mounted.knives_through_mount("ses_fff688", &START_GAMMA);
    assert!(started.status.success(), "{started:?}");

    // When: the owner finishes it through the mount
    let finished = mounted.knives_through_mount("ses_fff688", &FINISH_GAMMA);

    // Then: the workspace goes, and git keeps no registration of it under
    // either spelling, so a later `start` there is not refused by a stale one
    assert!(finished.status.success(), "{finished:?}");
    assert!(
        std::fs::symlink_metadata(&workspace).is_err(),
        "{finished:?}"
    );
    let after = lab::git_output(&mounted.lab.work, ["worktree", "list", "--porcelain"]);
    assert!(!after.contains("feat-gamma"), "{after}\n{finished:?}");
}

/// `finish feat/gamma` by its owner in a user and mount namespace of its
/// own, where the race fixture ([`race::RACE`]) mounts `foreign` at
/// `nested`, inside the workspace at `workspace`, right before the removal
/// opens the workspace: after every check of the mount table. With
/// `no_mount_id`, `statx` gives no mount ID ([`race::NO_MOUNT_ID`]); with
/// `cover_proc`, an empty directory covers `/proc` at that open too, so no
/// `/proc/self/fdinfo` entry gives one either.
#[cfg(target_os = "linux")]
fn finish_binding_late(
    lab: &Lab,
    home: &tempfile::TempDir,
    [workspace, nested, foreign]: [&Path; 3],
    (no_mount_id, cover_proc): (bool, bool),
) -> std::process::Output {
    bind_mount::assert_available();
    let fixture = tempfile::tempdir().expect("fixture directory");
    let library = race::race_fixture(fixture.path());
    let empty = fixture.path().join("empty");
    std::fs::create_dir(&empty).expect("create the directory that covers /proc");
    let binary = lab::knives_binary()
        .canonicalize()
        .expect("resolve the knives binary");
    let mut command = if no_mount_id {
        let mut launched = std::process::Command::new(race::no_mount_id_launcher(fixture.path()));
        launched.arg(&binary);
        launched
    } else {
        std::process::Command::new(&binary)
    };
    command.args(FINISH_GAMMA);
    let template = lab::knives_command(&lab.work, home.path(), lab.temp_path(), &FINISH_GAMMA);
    for (name, value) in template.get_envs() {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    let mut settings = vec![
        ("EXE", binary.as_path()),
        ("AT", Path::new("open")),
        ("CHECKED", workspace),
        ("BIND_SOURCE", foreign),
        ("BIND_AT", nested),
    ];
    if cover_proc {
        settings.push(("COVER_PROC", &empty));
    }
    race::with_race(&mut command, &library, &settings);
    bind_mount::run_mounted(
        &[],
        &command,
        Through {
            owner: Some("ses_fff688"),
            directory: &lab.work,
            sleeper: None,
        },
    )
}

/// feat/gamma started into the configured directory, with an ignored
/// directory `nested` in its workspace, and beside it a directory of
/// another owner with a file in it: the workspace, `nested`, that directory
/// and its file.
#[cfg(target_os = "linux")]
fn gamma_beside_a_foreign_directory(
    lab: &Lab,
    home: &tempfile::TempDir,
    workspaces: &Path,
) -> [PathBuf; 4] {
    assert!(start_gamma(lab, home).status.success());
    let workspace = workspaces.join("feat-gamma");
    let nested = workspace.join("nested");
    std::fs::create_dir(&nested).expect("create the mount point");
    std::fs::write(workspace.join(".gitignore"), "nested/\n").expect("ignore the mount point");
    let foreign = lab.temp_path().join("foreign");
    std::fs::create_dir(&foreign).expect("create the other owner's directory");
    let sentinel = foreign.join("theirs.txt");
    std::fs::write(&sentinel, "another owner's work\n").expect("write their file");
    [workspace, nested, foreign, sentinel]
}

/// Asserts that `refused`, a finish with the late mount, kept the other
/// owner's file at `sentinel` and the registration, and said `why`.
#[cfg(target_os = "linux")]
fn assert_late_mount_refused(
    refused: &std::process::Output,
    checkout: &Path,
    (sentinel, why): (&Path, &str),
) {
    let stderr = String::from_utf8_lossy(&refused.stderr);
    let stdout = String::from_utf8_lossy(&refused.stdout);
    assert!(
        stderr.contains("race fixture: acted at the open"),
        "the fixture did not act: {refused:?}"
    );
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    assert!(
        sentinel.is_file(),
        "the other owner's file was deleted: {refused:?}"
    );
    assert!(stdout.contains(why), "{stdout}");
    assert_eq!(
        workspaces_of(checkout),
        vec!["default".to_owned(), "feat-gamma".to_owned()]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn finish_does_not_enter_a_mount_made_in_the_workspace_after_its_checks_without_statx_mount_ids() {
    // Given: feat/gamma started, a directory of another owner, and the race
    // fixture mounting it inside the workspace right before the removal
    // opens the workspace, where `statx` gives no mount ID
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    let [workspace, nested, foreign, sentinel] =
        gamma_beside_a_foreign_directory(&lab, &home, &workspaces);

    // When: the owner finishes it
    let refused = finish_binding_late(&lab, &home, [&workspace, &nested, &foreign], (true, false));

    // Then: the mount is read from the descriptor's fdinfo entry, so the
    // removal does not enter it: the other owner's file, the registration
    // and the claim stay, and finish names the mount
    assert!(
        claimed(&home, "feat/gamma"),
        "the claim was released: {refused:?}"
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .contains("no_mount_id: statx refuses the mount ID query"),
        "the launcher did not hold: {refused:?}"
    );
    assert_late_mount_refused(
        &refused,
        &lab.work,
        (&sentinel, &format!("holds a mount at {}", nested.display())),
    );
}

#[cfg(target_os = "linux")]
#[test]
fn finish_removes_nothing_where_no_mount_id_can_be_read_and_a_mount_is_made_in_the_workspace() {
    // Given: the case above, where an empty directory also covers `/proc` at
    // the removal's open, so that neither `statx` nor fdinfo gives a mount ID
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    let [workspace, nested, foreign, sentinel] =
        gamma_beside_a_foreign_directory(&lab, &home, &workspaces);

    // When: the owner finishes it
    let refused = finish_binding_late(&lab, &home, [&workspace, &nested, &foreign], (true, true));

    // Then: nothing says which mount the workspace is on, so nothing in it
    // is removed: its `.jj`, the other owner's file, the registration and
    // the claim stay
    assert!(
        claimed(&home, "feat/gamma"),
        "the claim was released: {refused:?}"
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .contains("no_mount_id: statx refuses the mount ID query"),
        "the launcher did not hold: {refused:?}"
    );
    assert_late_mount_refused(
        &refused,
        &lab.work,
        (
            &sentinel,
            &format!(
                "the system does not say which mount {} is on, so nothing in it was removed",
                workspace.display()
            ),
        ),
    );
    assert!(workspace.join(".jj").is_dir(), "{refused:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn finish_does_not_enter_a_mount_made_in_the_workspace_after_its_checks() {
    // Given: the case above, where `statx` gives mount IDs
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    let [workspace, nested, foreign, sentinel] =
        gamma_beside_a_foreign_directory(&lab, &home, &workspaces);

    // When: the owner finishes it
    let refused = finish_binding_late(&lab, &home, [&workspace, &nested, &foreign], (false, false));

    // Then: the removal does not enter the mount; the other owner's file
    // and the registration stay
    assert_late_mount_refused(
        &refused,
        &lab.work,
        (&sentinel, &format!("holds a mount at {}", nested.display())),
    );
}

/// knives run by its owner in a user and mount namespace of its own where
/// each of `mounts` is made.
#[cfg(target_os = "linux")]
fn knives_under_mounts(
    lab: &Lab,
    home: &tempfile::TempDir,
    mounts: &[Mount<'_>],
    args: &[&str],
) -> std::process::Output {
    bind_mount::assert_available();
    let knives = lab::knives_command(&lab.work, home.path(), lab.temp_path(), args);
    bind_mount::run_mounted(
        mounts,
        &knives,
        Through {
            owner: Some("ses_fff688"),
            directory: &lab.work,
            sleeper: None,
        },
    )
}

/// feat/gamma started where an empty directory covers `/proc`, so that no
/// mount table can be read and `start` records no mount for its workspace;
/// the workspace, with an edit no jj command has seen.
#[cfg(target_os = "linux")]
fn gamma_started_with_no_mount_table(
    lab: &Lab,
    home: &tempfile::TempDir,
    workspaces: &Path,
) -> PathBuf {
    let empty = tempfile::tempdir().expect("create the directory that covers /proc");
    let started = knives_under_mounts(
        lab,
        home,
        &[Mount {
            source: empty.path(),
            mount_point: Path::new("/proc"),
        }],
        &START_GAMMA,
    );
    assert!(started.status.success(), "{started:?}");
    let text =
        std::fs::read_to_string(home.path().join("state.json")).expect("read the state file");
    let state: serde_json::Value = serde_json::from_str(&text).expect("the state file is JSON");
    let recorded = state
        .get("workspaces")
        .and_then(serde_json::Value::as_object)
        .expect("start recorded its workspace");
    assert!(
        recorded
            .values()
            .all(|stamp| stamp.get("placement").is_none()),
        "fixture: start recorded a mount: {recorded:?}"
    );
    let workspace = workspaces.join("feat-gamma");
    std::fs::write(workspace.join("notes.txt"), "draft\n").expect("write the edit");
    workspace
}

/// `finish feat/gamma --force --why …`: a claim taken where no mount table
/// could be read records no process namespace, so the owner forces it.
#[cfg(target_os = "linux")]
const FORCE_FINISH_GAMMA: [&str; 8] = [
    "--text",
    "finish",
    "feat/gamma",
    "--repo",
    "demo",
    "--force",
    "--why",
    "no process works there",
];

#[cfg(target_os = "linux")]
#[test]
fn finish_keeps_a_workspace_a_mount_hides_where_start_recorded_no_mount_for_it() {
    // Given: feat/gamma started where no mount table could be read, with an
    // edit no jj command has seen
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    let workspace = gamma_started_with_no_mount_table(&lab, &home, &workspaces);

    // When: the owner forces the finish where an empty directory is mounted
    // over the workspace's parent
    let empty = tempfile::tempdir().expect("create the covering directory");
    let refused = knives_under_mounts(
        &lab,
        &home,
        &[Mount {
            source: empty.path(),
            mount_point: &workspaces,
        }],
        &FORCE_FINISH_GAMMA,
    );

    // Then: the place is on a mount other than the checkout's, and nothing
    // says that mount was there when `start` opened the workspace, so it is
    // not forgotten: the edit, the registration and the claim stay
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    assert!(
        stderr.contains(&format!(
            "is reached through the mount at {}, not the one the checkout",
            workspaces.display()
        )),
        "{stderr}"
    );
    assert!(workspace.join("notes.txt").is_file(), "{stderr}");
    assert!(
        claimed(&home, "feat/gamma"),
        "the claim was released: {stderr}"
    );
    assert_eq!(
        workspaces_of(&lab.work),
        vec!["default".to_owned(), "feat-gamma".to_owned()]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn finish_forgets_a_gone_workspace_start_recorded_no_mount_for() {
    // Given: feat/gamma started where no mount table could be read, and its
    // workspace then deleted, with nothing mounted anywhere
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    let workspace = gamma_started_with_no_mount_table(&lab, &home, &workspaces);
    std::fs::remove_dir_all(&workspace).expect("delete the workspace");

    // When: the owner forces the finish
    let finished = knives(&lab, &home, &FORCE_FINISH_GAMMA);

    // Then: the place is on the checkout's mount, so the workspace is gone:
    // its registration is forgotten and the claim released
    assert!(finished.status.success(), "{finished:?}");
    assert_eq!(workspaces_of(&lab.work), vec!["default".to_owned()]);
    assert!(!claimed(&home, "feat/gamma"), "{finished:?}");
}

/// Asserts that feat/gamma's workspace `workspace`, its edit `notes.txt`,
/// its registration, the record of the directory `start` opened, and the
/// claim are all still there after `refused`.
#[cfg(target_os = "linux")]
fn assert_all_kept(
    lab: &Lab,
    home: &tempfile::TempDir,
    workspace: &Path,
    refused: &std::process::Output,
) {
    assert!(workspace.join("notes.txt").is_file(), "{refused:?}");
    assert!(
        claimed(home, "feat/gamma"),
        "the claim was released: {refused:?}"
    );
    assert!(stamped(home), "the record was cleared: {refused:?}");
    assert_eq!(
        workspaces_of(&lab.work),
        vec!["default".to_owned(), "feat-gamma".to_owned()]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn finish_keeps_a_workspace_a_mount_hides_where_no_mount_table_can_be_read() {
    // Given: feat/gamma started, with an edit no jj command has seen
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    assert!(start_gamma(&lab, &home).status.success());
    let workspace = workspaces.join("feat-gamma");
    std::fs::write(workspace.join("notes.txt"), "draft\n").expect("write the edit");

    // When: the owner forces the finish where an empty directory is mounted
    // over the workspace's parent, and another over `/proc`, so that no
    // mount table can be read
    let cover = tempfile::tempdir().expect("create the covering directory");
    let empty = tempfile::tempdir().expect("create the directory that covers /proc");
    let refused = knives_under_mounts(
        &lab,
        &home,
        &[
            Mount {
                source: cover.path(),
                mount_point: &workspaces,
            },
            Mount {
                source: empty.path(),
                mount_point: Path::new("/proc"),
            },
        ],
        &FORCE_FINISH_GAMMA,
    );

    // Then: nothing says whether a mount covers the workspace, so it is not
    // forgotten, and finish says why: the edit, the registration, the
    // record of the directory and the claim stay
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    assert_all_kept(&lab, &home, &workspace, &refused);
    assert!(
        stderr.contains(&format!(
            "nothing is at {}, and the mount table could not be read (",
            workspace.display()
        )) && stderr.contains("finish again where `/proc/self/mountinfo` can be read"),
        "{stderr}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn finish_forgets_a_gone_workspace_where_the_mount_table_can_be_read() {
    // Given: feat/gamma started, and its workspace then deleted
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    assert!(start_gamma(&lab, &home).status.success());
    std::fs::remove_dir_all(workspaces.join("feat-gamma")).expect("delete the workspace");

    // When: the owner forces the finish, with the mount table readable
    let finished = knives(&lab, &home, &FORCE_FINISH_GAMMA);

    // Then: the workspace is gone: its registration is forgotten, the claim
    // released, and the record of the directory cleared
    assert!(finished.status.success(), "{finished:?}");
    assert_eq!(workspaces_of(&lab.work), vec!["default".to_owned()]);
    assert!(!claimed(&home, "feat/gamma"), "{finished:?}");
    assert!(!stamped(&home), "{finished:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_start_between_two_finishes_keeps_the_record_of_a_workspace_a_mount_hides() {
    // Given: feat/gamma started where no mount table could be read, with an
    // edit no jj command has seen, and an empty directory to mount over the
    // workspace's parent
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    let workspace = gamma_started_with_no_mount_table(&lab, &home, &workspaces);
    let empty = tempfile::tempdir().expect("create the covering directory");
    let cover = [Mount {
        source: empty.path(),
        mount_point: &workspaces,
    }];

    // When: under that mount, the owner forces the finish, starts the
    // branch, and forces the finish again
    let first = knives_under_mounts(&lab, &home, &cover, &FORCE_FINISH_GAMMA);
    let started = knives_under_mounts(&lab, &home, &cover, &START_GAMMA);
    let second = knives_under_mounts(&lab, &home, &cover, &FORCE_FINISH_GAMMA);

    // Then: the start finds no workspace at the path and leaves the record
    // of the directory it opened before, so the second finish is refused as
    // the first is: the edit, the registration, the record and the claim
    // stay
    assert_eq!(first.status.code(), Some(3), "{first:?}");
    assert!(started.status.success(), "{started:?}");
    assert_eq!(second.status.code(), Some(3), "{second:?}");
    assert_all_kept(&lab, &home, &workspace, &second);
}

#[cfg(target_os = "linux")]
#[test]
fn finish_disposes_of_a_workspace_rebuilt_as_its_refusal_says_where_nothing_covers_it() {
    // Given: feat/gamma started where no mount table could be read, its
    // workspace then deleted, and the workspaces' parent bound over itself:
    // a mount other than the checkout's that hides nothing
    let lab = Lab::new();
    let (home, workspaces) = home_with_workspaces(&lab);
    let workspace = gamma_started_with_no_mount_table(&lab, &home, &workspaces);
    std::fs::remove_dir_all(&workspace).expect("delete the workspace");
    let itself = [Mount {
        source: &workspaces,
        mount_point: &workspaces,
    }];

    // When: the owner forces the finish there
    let refused = knives_under_mounts(&lab, &home, &itself, &FORCE_FINISH_GAMMA);

    // Then: it is refused, and names the command that rebuilds the
    // workspace and records where it is
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    assert!(
        stderr.contains(
            "where nothing covers it, `knives start feat/gamma --force --why \"…\"` rebuilds the \
             workspace and records where it is, and finish then disposes of it"
        ),
        "{stderr}"
    );

    // When: the owner runs that command, then forces the finish again
    let rebuilt = knives_under_mounts(
        &lab,
        &home,
        &itself,
        &[
            "--text",
            "start",
            "feat/gamma",
            "--repo",
            "demo",
            "--force",
            "--why",
            "its workspace is gone",
        ],
    );
    let finished = knives_under_mounts(&lab, &home, &itself, &FORCE_FINISH_GAMMA);

    // Then: the start rebuilt the workspace, and the finish disposed of it:
    // its registration is forgotten, the claim released, and the record of
    // the directory cleared
    assert!(rebuilt.status.success(), "{rebuilt:?}");
    assert!(finished.status.success(), "{finished:?}");
    assert_eq!(workspaces_of(&lab.work), vec!["default".to_owned()]);
    assert!(!claimed(&home, "feat/gamma"), "{finished:?}");
    assert!(!stamped(&home), "{finished:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn finish_forgets_a_deleted_workspace_whose_mount_was_replaced_by_a_link_to_the_same_place() {
    // Given: feat/gamma started where its workspaces' parent is a bind
    // mount of another directory; then the workspace is deleted, and the
    // mount replaced by a symbolic link to that directory
    let lab = Lab::new();
    let real_parent = lab.temp_path().join("real-parent");
    let point = lab.temp_path().join("mounted-parent");
    std::fs::create_dir(&real_parent).expect("create the directory");
    std::fs::create_dir(&point).expect("create the mount point");
    let home = tempfile::tempdir().expect("create config home");
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.demo]\nupstream = \"{}\"\n\
             origin = \"https://forge.invalid/acme/work.git\"\nworkspaces = \"{}\"\n",
            lab.upstream.display(),
            point.join("workspaces").display(),
        ),
    )
    .expect("write registry");
    let started = knives_under_mounts(
        &lab,
        &home,
        &[Mount {
            source: &real_parent,
            mount_point: &point,
        }],
        &START_GAMMA,
    );
    assert!(started.status.success(), "{started:?}");
    let on_disk = real_parent.join("workspaces").join("feat-gamma");
    assert!(on_disk.join(".jj").is_dir(), "fixture: no workspace");
    std::fs::remove_dir_all(&on_disk).expect("delete the workspace");
    std::fs::remove_dir(&point).expect("remove the mount point");
    std::os::unix::fs::symlink(&real_parent, &point).expect("link the place");

    // When: the owner finishes it
    let finished = knives(&lab, &home, &FINISH_GAMMA);

    // Then: the place lies where it lay, so nothing covers it: the
    // workspace is gone, and its registration is forgotten
    assert!(finished.status.success(), "{finished:?}");
    assert_eq!(workspaces_of(&lab.work), vec!["default".to_owned()]);
    assert!(!claimed(&home, "feat/gamma"), "{finished:?}");
}
