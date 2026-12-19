//! `knives register` through the real binary: a checkout the registry does not
//! list gets a paste-ready entry without `path`; one it does list is named,
//! from any directory inside it. The line under the entry names the file to
//! paste it into: the registry, or, where a render made the registry from
//! another file and its record beside the registry says which, that file.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use lab::knives;

#[test]
fn register_prints_a_snippet_for_an_unregistered_checkout() {
    let lab = lab::Lab::new();
    let home = tempfile::tempdir().expect("config home");
    std::fs::write(home.path().join("repos.toml"), "").expect("empty registry");
    let output = knives(&lab, &home, &["--text", "register"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("[repos.work]"), "{stdout}");
    assert!(
        stdout.contains(&format!("upstream = \"{}\"", lab.upstream.display())),
        "{stdout}"
    );
    // Under identity binding an entry is never replaced by a same-named one.
    assert!(!stdout.contains("replace"), "{stdout}");
    assert!(!stderr.contains("replace"), "{stderr}");
    assert!(stderr.contains("paste this into"), "{stderr}");
}

/// The record a render keeps beside the registry it wrote: four lines of what
/// the render depends on and wrote, then, where `source` is given, the line
/// naming the file it rendered.
fn render_record(source: Option<&str>) -> String {
    let lines = "sha256 0000\nworkspaces /w\nrender 1111\ncopy 2222\n";
    source.map_or_else(
        || lines.to_owned(),
        |source| format!("{lines}source {source}\n"),
    )
}

fn register_hint(home: &tempfile::TempDir, record: Option<&str>) -> String {
    let lab = lab::Lab::new();
    std::fs::write(home.path().join("repos.toml"), "").expect("empty registry");
    if let Some(record) = record {
        std::fs::write(home.path().join("repos.toml.source-sha256"), record).expect("record");
    }
    let output = knives(&lab, home, &["--text", "register"]);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{stderr}");
    stderr
}

#[test]
fn register_names_the_registry_when_nothing_renders_it() {
    let home = tempfile::tempdir().expect("config home");
    let registry = home.path().join("repos.toml");
    let stderr = register_hint(&home, None);
    assert!(
        stderr.contains(&format!(
            "paste this into {} to register",
            registry.display()
        )),
        "{stderr}"
    );
}

#[test]
fn register_names_the_registry_when_its_render_record_names_no_source() {
    // Control: the record an older render wrote names no source, so the hint is today's.
    let home = tempfile::tempdir().expect("config home");
    let registry = home.path().join("repos.toml");
    let stderr = register_hint(&home, Some(&render_record(None)));
    assert!(
        stderr.contains(&format!(
            "paste this into {} to register",
            registry.display()
        )),
        "{stderr}"
    );
}

#[test]
fn register_names_the_source_a_rendered_registry_is_made_from() {
    // A paste into a rendered copy is deleted by its next render: on 2026-12-19 a render
    // deleted a [repos.pulumi] entry pasted where this line said to paste it.
    let home = tempfile::tempdir().expect("config home");
    let registry = home.path().join("repos.toml");
    let source = home.path().join("dotfiles/knives/repos.toml");
    let stderr = register_hint(
        &home,
        Some(&render_record(Some(&source.display().to_string()))),
    );
    assert!(
        stderr.contains(&format!("paste this into {} to register", source.display())),
        "{stderr}"
    );
    assert!(
        !stderr.contains(&format!("paste this into {}", registry.display())),
        "{stderr}"
    );
    // It says why: the registry knives reads is rendered from that file.
    assert!(
        stderr.contains(&format!("{} is rendered from it", registry.display())),
        "{stderr}"
    );
}

#[test]
fn register_names_the_registry_when_the_record_names_a_relative_source() {
    // A relative path would be read against the caller's directory, not the render's.
    let home = tempfile::tempdir().expect("config home");
    let registry = home.path().join("repos.toml");
    let stderr = register_hint(&home, Some(&render_record(Some("knives/repos.toml"))));
    assert!(
        stderr.contains(&format!(
            "paste this into {} to register",
            registry.display()
        )),
        "{stderr}"
    );
}

#[test]
fn register_names_the_entry_a_registered_checkout_already_is_from_any_subdirectory() {
    let lab = lab::Lab::new();
    let (home, _consumer) = lab::release_test_home(&lab);
    let nested = lab.work.join("src");
    std::fs::create_dir_all(&nested).expect("nested");
    let output = lab::knives_command(
        &nested,
        home.path(),
        lab.temp_path(),
        &["--text", "register"],
    )
    .output()
    .expect("run knives");
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "already registered as demo"
    );
}
