//! `knives register` through the real binary: a checkout the registry does not
//! list gets its entry, without `path`, written at the end of the registry's
//! file and printed; one it does list is named, from any directory inside it.
//! The file is the registry, or, where a render made the registry from another
//! file and its record beside the registry says which, that file.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use std::path::{Path, PathBuf};

use lab::knives;

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).expect("read the file")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn register_writes_and_prints_the_entry_for_an_unregistered_checkout() {
    let lab = lab::Lab::new();
    let home = tempfile::tempdir().expect("config home");
    let registry = home.path().join("repos.toml");
    std::fs::write(&registry, "").expect("empty registry");
    let output = knives(&lab, &home, &["--text", "register"]);
    let stdout = text(&output.stdout);
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("[repos.work]"), "{stdout}");
    assert!(
        stdout.contains(&format!("upstream = \"{}\"", lab.upstream.display())),
        "{stdout}"
    );
    // Under identity binding an entry is never replaced by a same-named one.
    assert!(!stdout.contains("replace"), "{stdout}");
    assert!(!stderr.contains("replace"), "{stderr}");
    // What it printed is what it wrote, and nothing tells anyone to paste it.
    assert_eq!(read(&registry), stdout);
    assert!(!stderr.contains("paste"), "{stderr}");
    // The next run finds the entry it wrote, and writes nothing.
    let again = knives(&lab, &home, &["--text", "register"]);
    assert!(again.status.success(), "{}", text(&again.stderr));
    assert_eq!(text(&again.stdout).trim(), "already registered as work");
    assert_eq!(read(&registry), stdout);
}

/// The record a render keeps beside the registry it wrote: four lines of what
/// the render depends on and wrote, then one `source` line for each path given.
fn render_record(sources: &[&str]) -> String {
    sources.iter().fold(
        "sha256 0000\nworkspaces /w\nrender 1111\ncopy 2222\n".to_owned(),
        |record, source| format!("{record}source {source}\n"),
    )
}

/// `knives register` in a fresh lab's checkout, with an empty registry and,
/// where given, a render's record beside it.
fn register(home: &tempfile::TempDir, record: Option<&[u8]>) -> std::process::Output {
    let lab = lab::Lab::new();
    std::fs::write(home.path().join("repos.toml"), "").expect("empty registry");
    if let Some(record) = record {
        std::fs::write(home.path().join("repos.toml.source-sha256"), record).expect("record");
    }
    knives(&lab, home, &["--text", "register"])
}

/// A source file that exists, under HOME, as a render's source does.
fn existing_source(home: &tempfile::TempDir, name: &str) -> PathBuf {
    let source = home.path().join(name).join("knives/repos.toml");
    std::fs::create_dir_all(source.parent().expect("parent")).expect("source dir");
    std::fs::write(&source, "").expect("source");
    source
}

/// The registry is rendered, its record names no file to write, and so
/// nothing was written: the entry is printed, and the exit is 3.
fn assert_wrote_nothing_for_no_source(home: &tempfile::TempDir, output: &std::process::Output) {
    let registry = home.path().join("repos.toml");
    let record = home.path().join("repos.toml.source-sha256");
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stderr}");
    assert!(text(&output.stdout).contains("[repos.work]"), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "wrote nothing: {} is rendered from another file, and knives could not read one \
             existing source file from {}",
            registry.display(),
            record.display()
        )),
        "{stderr}"
    );
    assert_eq!(read(&registry), "");
}

#[test]
fn register_writes_the_registry_and_keeps_its_text_when_nothing_renders_it() {
    // Control: with no record beside it, the registry is the file the entry goes into. Its
    // own text stays as it was, comment and layout included, and the entry follows it.
    let lab = lab::Lab::new();
    let home = tempfile::tempdir().expect("config home");
    let registry = home.path().join("repos.toml");
    let before = "# the operator's note\n[repos.other]\nupstream = \"https://forge.invalid/maintainer/other\"\norigin = \"https://forge.invalid/ours/other\"";
    std::fs::write(&registry, before).expect("registry");
    let output = knives(&lab, &home, &["--text", "register"]);
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(
        read(&registry),
        format!("{before}\n\n{}", text(&output.stdout))
    );
    assert!(
        stderr.contains(&format!(
            "wrote [repos.work] into {}; hooks reload",
            registry.display()
        )),
        "{stderr}"
    );
}

#[test]
fn register_writes_the_source_a_rendered_registry_is_made_from() {
    // An entry in a rendered copy does not survive its render: a render deleted an entry
    // pasted where `register` used to say to paste it.
    let home = tempfile::tempdir().expect("config home");
    let registry = home.path().join("repos.toml");
    let source = existing_source(&home, "dotfiles");
    let record = render_record(&[&source.display().to_string()]);
    let output = register(&home, Some(record.as_bytes()));
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(read(&source), text(&output.stdout));
    assert!(read(&source).contains("[repos.work]"), "{stderr}");
    assert_eq!(
        read(&registry),
        "",
        "the rendered copy is left to the render"
    );
    // It says why, and what the source needs: a commit where it lives.
    assert!(
        stderr.contains(&format!(
            "wrote [repos.work] into {}: {} is rendered from it",
            source.display(),
            registry.display()
        )),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("commit {} where it lives", source.display())),
        "{stderr}"
    );
}

#[test]
fn an_entry_the_source_holds_before_its_render_is_named_not_written_again() {
    let lab = lab::Lab::new();
    let home = tempfile::tempdir().expect("config home");
    let registry = home.path().join("repos.toml");
    std::fs::write(&registry, "").expect("empty registry");
    let source = existing_source(&home, "dotfiles");
    std::fs::write(
        home.path().join("repos.toml.source-sha256"),
        render_record(&[&source.display().to_string()]),
    )
    .expect("record");
    let first = knives(&lab, &home, &["--text", "register"]);
    assert!(first.status.success(), "{}", text(&first.stderr));
    let written = read(&source);
    let again = knives(&lab, &home, &["--text", "register"]);
    let stderr = text(&again.stderr);
    assert!(again.status.success(), "{stderr}");
    assert_eq!(text(&again.stdout).trim(), "already registered as work");
    assert!(
        stderr.contains(&format!(
            "{} has it, and {} is rendered from that file",
            source.display(),
            registry.display()
        )),
        "{stderr}"
    );
    assert_eq!(read(&source), written);
}

#[test]
fn a_record_with_no_usable_source_writes_nothing() {
    // A record without one existing absolute source: the copy is still rendered (an older
    // render's record, or a render that refused to replace a hand edit and so never wrote
    // the newer record), so the registry is not the place to write either.
    let home = tempfile::tempdir().expect("config home");
    let one = existing_source(&home, "one");
    let two = existing_source(&home, "two");
    let missing = home
        .path()
        .join("gone/knives/repos.toml")
        .display()
        .to_string();
    let (shown_one, shown_two) = (one.display().to_string(), two.display().to_string());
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
            render_record(&["knives/repos.toml", &shown_one]).into_bytes(),
        ),
        (
            "two absolute sources",
            render_record(&[&shown_one, &shown_two]).into_bytes(),
        ),
        (
            "a record that is not text",
            b"sha256 \xff\xfe\nsource /x\n".to_vec(),
        ),
    ];
    for (case, record) in cases {
        let output = register(&home, Some(&record));
        assert_wrote_nothing_for_no_source(&home, &output);
        assert_eq!(read(&one), "", "{case}");
        assert_eq!(read(&two), "", "{case}");
    }
}

#[test]
fn a_record_that_cannot_be_read_writes_nothing() {
    // Only a missing record means nothing renders the registry: one that is there but
    // cannot be read still marks a rendered copy. A directory at its path cannot be read
    // as a file by anyone, root included.
    let home = tempfile::tempdir().expect("config home");
    let source = existing_source(&home, "dotfiles");
    std::fs::create_dir(home.path().join("repos.toml.source-sha256")).expect("record");
    let lab = lab::Lab::new();
    std::fs::write(home.path().join("repos.toml"), "").expect("empty registry");
    let output = knives(&lab, &home, &["--text", "register"]);
    assert_wrote_nothing_for_no_source(&home, &output);
    assert_eq!(read(&source), "");
}

#[test]
fn the_source_path_from_the_record_is_escaped_before_it_is_printed() {
    // The record is a file, not knives' own words: a terminal control sequence in the
    // source's name must not reach the terminal.
    let home = tempfile::tempdir().expect("config home");
    let source = existing_source(&home, "x\u{1b}]0;t\u{7}");
    let record = render_record(&[&source.display().to_string()]);
    let output = register(&home, Some(record.as_bytes()));
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(read(&source).contains("[repos.work]"), "{stderr}");
    assert!(stderr.contains("is rendered from it"), "{stderr}");
    assert!(!stderr.contains('\u{1b}'), "{stderr:?}");
    assert!(!stderr.contains('\u{7}'), "{stderr:?}");
    assert!(stderr.contains('\u{FFFD}'), "{stderr:?}");
}

#[test]
fn a_name_another_entry_has_is_refused_and_name_gives_another() {
    let lab = lab::Lab::new();
    let home = tempfile::tempdir().expect("config home");
    let registry = home.path().join("repos.toml");
    let before = "[repos.work]\nupstream = \"https://forge.invalid/maintainer/work\"\norigin = \"https://forge.invalid/ours/elsewhere\"\n";
    std::fs::write(&registry, before).expect("registry");
    let taken = knives(&lab, &home, &["--text", "register"]);
    let stderr = text(&taken.stderr);
    assert_eq!(taken.status.code(), Some(2), "{stderr}");
    for part in [
        format!(
            "wrote nothing: {} already has [repos.work]",
            registry.display()
        ),
        "for upstream https://forge.invalid/maintainer/work".to_owned(),
        "--name".to_owned(),
    ] {
        assert!(stderr.contains(&part), "{part}: {stderr}");
    }
    assert_eq!(read(&registry), before);

    let named = knives(&lab, &home, &["--text", "register", "--name", "lab-work"]);
    assert!(named.status.success(), "{}", text(&named.stderr));
    assert!(text(&named.stdout).starts_with("[repos.lab-work]"));
    assert_eq!(
        read(&registry),
        format!("{before}\n{}", text(&named.stdout))
    );
}

#[test]
fn an_entry_the_registry_would_not_load_with_is_refused_and_not_written() {
    // The file is written only once it loads as the registry with the entry: a key that
    // cannot be a ledger directory is one the registry refuses.
    let lab = lab::Lab::new();
    let home = tempfile::tempdir().expect("config home");
    let registry = home.path().join("repos.toml");
    std::fs::write(&registry, "").expect("empty registry");
    let output = knives(&lab, &home, &["--text", "register", "--name", ".."]);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "wrote nothing: {} would not load as a registry with [repos.\"..\"] added",
            registry.display()
        )),
        "{stderr}"
    );
    assert_eq!(read(&registry), "");
}

#[cfg(unix)]
#[test]
fn a_linked_registry_is_written_where_the_link_points_with_its_permissions() {
    use std::os::unix::fs::PermissionsExt as _;
    let lab = lab::Lab::new();
    let home = tempfile::tempdir().expect("config home");
    let target = home.path().join("elsewhere/repos.toml");
    std::fs::create_dir_all(target.parent().expect("parent")).expect("directory");
    std::fs::write(&target, "").expect("registry");
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).expect("chmod");
    let registry = home.path().join("repos.toml");
    std::os::unix::fs::symlink(&target, &registry).expect("link");
    let output = knives(&lab, &home, &["--text", "register"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(
        std::fs::symlink_metadata(&registry)
            .expect("link")
            .file_type()
            .is_symlink(),
        "the link stays a link"
    );
    assert!(read(&target).contains("[repos.work]"));
    let mode = std::fs::metadata(&target)
        .expect("target")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o640);
}

#[test]
fn a_dangling_render_record_does_not_make_the_registry_writable() {
    let lab = lab::Lab::new();
    let home = tempfile::tempdir().expect("config home");
    let registry = home.path().join("repos.toml");
    let before = "# keep the rendered copy\n";
    std::fs::write(&registry, before).expect("registry");
    let record = home.path().join("repos.toml.source-sha256");
    std::os::unix::fs::symlink("missing-record", &record).expect("link");

    let output = knives(&lab, &home, &["--text", "register"]);

    assert_eq!(output.status.code(), Some(3), "{}", text(&output.stderr));
    assert_eq!(read(&registry), before);
    assert!(
        std::fs::symlink_metadata(&record)
            .expect("link")
            .file_type()
            .is_symlink()
    );
}

#[test]
fn a_rendered_source_is_checked_with_the_runtime_registrys_overlay() {
    let lab = lab::Lab::new();
    let home = tempfile::tempdir().expect("config home");
    let registry = home.path().join("repos.toml");
    std::fs::write(&registry, "").expect("registry");
    let source = existing_source(&home, "dotfiles");
    let unrelated_overlay = source.with_file_name("repos.local.toml");
    std::fs::write(&unrelated_overlay, "this is not the runtime overlay").expect("source overlay");
    std::fs::write(
        home.path().join("repos.toml.source-sha256"),
        render_record(&[&source.display().to_string()]),
    )
    .expect("record");

    let output = knives(&lab, &home, &["--text", "register"]);

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(read(&source).contains("[repos.work]"));
    assert_eq!(read(&registry), "");
    assert_eq!(read(&unrelated_overlay), "this is not the runtime overlay");
}

#[test]
fn toml_special_characters_in_a_safe_name_are_quoted_in_the_report() {
    let lab = lab::Lab::new();
    let home = tempfile::tempdir().expect("config home");

    let output = knives(&lab, &home, &["--text", "register", "--name", "a.b"]);

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(
        text(&output.stderr).contains("wrote [repos.\"a.b\"] into"),
        "{}",
        text(&output.stderr)
    );
    let registry = knives::config::load(&home.path().join("repos.toml")).expect("registry loads");
    assert!(registry.repos.contains_key("a.b"));
}

#[test]
fn an_unloadable_source_is_not_truncated_on_refusal() {
    let lab = lab::Lab::new();
    let home = tempfile::tempdir().expect("config home");
    let registry = home.path().join("repos.toml");
    std::fs::write(&registry, "").expect("registry");
    let source = existing_source(&home, "dotfiles");
    let before = "# keep this broken source\n[repos.";
    std::fs::write(&source, before).expect("source");
    std::fs::write(
        home.path().join("repos.toml.source-sha256"),
        render_record(&[&source.display().to_string()]),
    )
    .expect("record");

    let output = knives(&lab, &home, &["--text", "register"]);

    assert_eq!(output.status.code(), Some(3), "{}", text(&output.stderr));
    assert_eq!(read(&source), before);
    assert_eq!(read(&registry), "");
}

#[test]
fn crlf_text_without_a_final_newline_is_kept_when_an_entry_is_added() {
    let lab = lab::Lab::new();
    let home = tempfile::tempdir().expect("config home");
    let registry = home.path().join("repos.toml");
    let before = "# keep CRLF text\r\n[repos.other]\r\nupstream = \"u\"\r\norigin = \"o\"";
    std::fs::write(&registry, before).expect("registry");

    let output = knives(&lab, &home, &["--text", "register"]);

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(
        read(&registry),
        format!("{before}\n\n{}", text(&output.stdout))
    );
    assert!(
        knives::config::load(&registry)
            .expect("registry loads")
            .repos
            .contains_key("work")
    );
}

/// The `origin` remote of the lab's checkout, as git reads it.
fn origin_of(lab: &lab::Lab) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(&lab.work)
        .args(["remote", "get-url", "origin"])
        .output()
        .expect("run git");
    assert!(output.status.success(), "{}", text(&output.stderr));
    text(&output.stdout).trim().to_owned()
}

#[test]
fn an_entry_with_the_checkouts_origin_in_the_source_is_refused_with_both_fixes() {
    // The source holds the fork under another upstream spelling, and the rendered copy does
    // not have it yet: a second entry would make one fork two.
    let lab = lab::Lab::new();
    let home = tempfile::tempdir().expect("config home");
    let registry = home.path().join("repos.toml");
    std::fs::write(&registry, "").expect("registry");
    let source = existing_source(&home, "dotfiles");
    let before = format!(
        "[repos.fork]\nupstream = \"https://forge.invalid/maintainer/renamed\"\norigin = \"{}\"\n",
        origin_of(&lab)
    );
    std::fs::write(&source, &before).expect("source");
    std::fs::write(
        home.path().join("repos.toml.source-sha256"),
        render_record(&[&source.display().to_string()]),
    )
    .expect("record");

    let output = knives(&lab, &home, &["--text", "register"]);

    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    for part in [
        "has fork's origin".to_owned(),
        "remote set-url upstream 'https://forge.invalid/maintainer/renamed'".to_owned(),
        format!("under [repos.fork] in {}", source.display()),
    ] {
        assert!(stderr.contains(&part), "{part}: {stderr}");
    }
    assert_eq!(read(&source), before);
    assert_eq!(read(&registry), "");
}

/// Wait until `child` has `directory` open, which knives does only to lock it,
/// so the child has reached the lock. A child that exits first, or never opens
/// it, fails the test: without the lock, it would read the file at once.
///
/// Until it runs knives, a forked child holds a copy of every file this test
/// has open, the held directory among them, so only a child whose executable
/// is already knives counts.
fn wait_until_it_holds_open(child: &mut std::process::Child, directory: &Path) {
    let wanted = directory.canonicalize().expect("canonical directory");
    let binary = lab::knives_binary()
        .canonicalize()
        .expect("canonical knives");
    let process = PathBuf::from(format!("/proc/{}", child.id()));
    let started = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("poll knives") {
            panic!("knives exited ({status}) before it reached the lock");
        }
        let running = std::fs::read_link(process.join("exe")).is_ok_and(|exe| exe == binary);
        let open = running
            && std::fs::read_dir(process.join("fd")).is_ok_and(|entries| {
                entries.flatten().any(|entry| {
                    std::fs::read_link(entry.path()).is_ok_and(|target| target == wanted)
                })
            });
        if open {
            return;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(120),
            "knives never opened {}",
            wanted.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn a_register_reads_the_source_only_while_it_holds_the_lock_on_the_sources_directory() {
    // The lock is on the directory of the file written, the rendered source here, not on the
    // config home: another holder of it adds an entry with this checkout's origin while this
    // register waits, and this register, reading only after the holder lets go, refuses it.
    let lab = lab::Lab::new();
    let home = tempfile::tempdir().expect("config home");
    let registry = home.path().join("repos.toml");
    std::fs::write(&registry, "").expect("registry");
    let source = existing_source(&home, "dotfiles");
    std::fs::write(
        home.path().join("repos.toml.source-sha256"),
        render_record(&[&source.display().to_string()]),
    )
    .expect("record");
    let held = std::fs::File::open(source.parent().expect("parent")).expect("open the directory");
    held.lock().expect("hold the lock");
    let mut child = lab::knives_command(
        &lab.work,
        home.path(),
        lab.temp_path(),
        &["--text", "register"],
    )
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped())
    .spawn()
    .expect("start knives");
    wait_until_it_holds_open(&mut child, source.parent().expect("parent"));
    // A register that does not wait reads, writes and exits within milliseconds of
    // opening the directory; this one is still waiting for the holder.
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(
        child.try_wait().expect("poll knives").is_none(),
        "knives finished while another held the lock on the source's directory"
    );
    let holders = format!(
        "[repos.fork]\nupstream = \"https://forge.invalid/maintainer/renamed\"\norigin = \"{}\"\n",
        origin_of(&lab)
    );
    std::fs::write(&source, &holders).expect("holder's write");
    held.unlock().expect("let go of the lock");
    let output = child.wait_with_output().expect("wait for knives");
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("has fork's origin"), "{stderr}");
    assert_eq!(read(&source), holders);
    assert_eq!(read(&registry), "");
}

#[test]
fn a_registry_link_whose_file_is_gone_is_refused_and_kept() {
    // Writing at the link's path would put a file in its place and cut what it joins.
    let lab = lab::Lab::new();
    let home = tempfile::tempdir().expect("config home");
    let registry = home.path().join("repos.toml");
    std::os::unix::fs::symlink("gone.toml", &registry).expect("link");

    let output = knives(&lab, &home, &["--text", "register"]);

    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stderr}");
    assert!(stderr.contains("resolving"), "{stderr}");
    assert!(
        std::fs::symlink_metadata(&registry)
            .expect("link")
            .file_type()
            .is_symlink()
    );
    assert!(!home.path().join("gone.toml").exists());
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
