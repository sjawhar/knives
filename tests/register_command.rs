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
/// the render depends on and wrote, then one `source` line for each path given.
fn render_record(sources: &[&str]) -> String {
    sources.iter().fold(
        "sha256 0000\nworkspaces /w\nrender 1111\ncopy 2222\n".to_owned(),
        |record, source| format!("{record}source {source}\n"),
    )
}

fn register_hint(home: &tempfile::TempDir, record: Option<&[u8]>) -> String {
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

/// A source file that exists, under HOME, as a render's source does.
fn existing_source(home: &tempfile::TempDir, name: &str) -> std::path::PathBuf {
    let source = home.path().join(name).join("knives/repos.toml");
    std::fs::create_dir_all(source.parent().expect("parent")).expect("source dir");
    std::fs::write(&source, "").expect("source");
    source
}

/// The hint says to paste into the registry itself, as before this change.
fn assert_names_the_registry(home: &tempfile::TempDir, stderr: &str) {
    let registry = home.path().join("repos.toml");
    assert!(
        stderr.contains(&format!(
            "paste this into {} to register; hooks reload",
            registry.display()
        )),
        "{stderr}"
    );
}

/// The hint says the registry is rendered but names no file to paste into.
fn assert_names_no_source(home: &tempfile::TempDir, stderr: &str) {
    let registry = home.path().join("repos.toml");
    let record = home.path().join("repos.toml.source-sha256");
    assert!(
        stderr.contains(&format!(
            "paste this into the file {} is rendered from, not into it: {} is a render's record",
            registry.display(),
            record.display()
        )),
        "{stderr}"
    );
    assert!(
        !stderr.contains(&format!(
            "paste this into {} to register",
            registry.display()
        )),
        "{stderr}"
    );
}

#[test]
fn register_names_the_registry_when_nothing_renders_it() {
    // Control: with no record beside it, the registry is the file a person edits.
    let home = tempfile::tempdir().expect("config home");
    let stderr = register_hint(&home, None);
    assert_names_the_registry(&home, &stderr);
}

#[test]
fn register_names_the_source_a_rendered_registry_is_made_from() {
    // A paste into a rendered copy does not survive its render: a render deleted an entry
    // pasted where this line used to say to paste it.
    let home = tempfile::tempdir().expect("config home");
    let registry = home.path().join("repos.toml");
    let source = existing_source(&home, "dotfiles");
    let record = render_record(&[&source.display().to_string()]);
    let stderr = register_hint(&home, Some(record.as_bytes()));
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
fn a_record_with_no_usable_source_still_warns_off_the_rendered_registry() {
    // A record without one existing absolute source: the copy is still rendered (an older
    // render's record, or a render that refused to replace a hand edit and so never wrote
    // the newer record), so the registry is not the place to paste either.
    let home = tempfile::tempdir().expect("config home");
    let one = existing_source(&home, "one").display().to_string();
    let two = existing_source(&home, "two").display().to_string();
    let missing = home
        .path()
        .join("gone/knives/repos.toml")
        .display()
        .to_string();
    let cases: [(&str, Vec<u8>); 6] = [
        ("no source line", render_record(&[]).into_bytes()),
        (
            "a relative source",
            render_record(&["knives/repos.toml"]).into_bytes(),
        ),
        (
            "a source that does not exist",
            render_record(&[&missing]).into_bytes(),
        ),
        (
            "a relative line, then an absolute one",
            render_record(&["knives/repos.toml", &one]).into_bytes(),
        ),
        (
            "two absolute sources",
            render_record(&[&one, &two]).into_bytes(),
        ),
        (
            "a record that is not text",
            b"sha256 \xff\xfe\nsource /x\n".to_vec(),
        ),
    ];
    for (case, record) in cases {
        let stderr = register_hint(&home, Some(&record));
        assert_names_no_source(&home, &stderr);
        assert!(!stderr.contains("to register:"), "{case}: {stderr}");
    }
}

#[cfg(unix)]
#[test]
fn a_record_that_cannot_be_read_still_warns_off_the_rendered_registry() {
    // Only a missing record means nothing renders the registry: one that is there but
    // cannot be read still marks a rendered copy.
    use std::os::unix::fs::PermissionsExt as _;
    let home = tempfile::tempdir().expect("config home");
    let source = existing_source(&home, "dotfiles");
    let record = home.path().join("repos.toml.source-sha256");
    std::fs::write(&record, render_record(&[&source.display().to_string()])).expect("record");
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    if std::fs::read(&record).is_ok() {
        // Root reads a mode-000 file; this case cannot be made here.
        return;
    }
    let lab = lab::Lab::new();
    std::fs::write(home.path().join("repos.toml"), "").expect("empty registry");
    let output = knives(&lab, &home, &["--text", "register"]);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{stderr}");
    assert_names_no_source(&home, &stderr);
}

#[test]
fn the_source_path_from_the_record_is_escaped_before_it_is_printed() {
    // The record is a file, not knives' own words: a terminal control sequence in the
    // source's name must not reach the terminal.
    let home = tempfile::tempdir().expect("config home");
    let source = existing_source(&home, "x\u{1b}]0;t\u{7}");
    let record = render_record(&[&source.display().to_string()]);
    let stderr = register_hint(&home, Some(record.as_bytes()));
    assert!(
        stderr.contains("to register:"),
        "the source was named: {stderr}"
    );
    assert!(!stderr.contains('\u{1b}'), "{stderr:?}");
    assert!(!stderr.contains('\u{7}'), "{stderr:?}");
    assert!(stderr.contains('\u{FFFD}'), "{stderr:?}");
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
