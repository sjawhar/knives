//! Git reachability roots for the commits recorded by release adopts.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::Path;
use std::process::Stdio;

use serde::Serialize;

use crate::bind;
use crate::ledger::{Entry, Kind, Ledger};

/// One fork's local backfill. An absent object is reported, not reconstructed.
#[derive(Debug, Serialize)]
pub struct Report {
    pub retained: usize,
    pub absent: Vec<String>,
    pub problems: Vec<String>,
}

/// An adopt's recorded commit, including older events without structured files.
fn adopt_anchor(entry: &Entry) -> Option<&str> {
    if entry.kind != Kind::Event {
        return None;
    }
    let delta = entry
        .text
        .strip_prefix("edited ")?
        .strip_prefix(entry.subject.as_deref()?)?
        .strip_prefix(" as ")?
        .split_once(" parent(s): ")?
        .1;
    if !delta.starts_with("adopted:") {
        return None;
    }
    entry
        .evidence
        .first()
        .map(String::as_str)
        .or(entry.anchor.as_deref())
}

/// Retain before appending the event: a failed ref write must not leave a durable
/// record claiming that its commit was recorded successfully.
pub(crate) fn before_record(checkout: &Path, entry: &Entry) -> Result<(), String> {
    if let Some(anchor) = adopt_anchor(entry)
        && !retain(checkout, anchor)?
    {
        return Err(format!(
            "cannot retain adopt {anchor}: its commit is absent"
        ));
    }
    Ok(())
}

/// Backfill every distinct adopt this ledger records, without changing entries,
/// release refs, Jujutsu visibility, or the cut's preservation decisions.
pub fn backfill(checkout: &Path, ledger: &Ledger) -> Result<Report, crate::ledger::LedgerError> {
    let read = ledger.read()?;
    let mut report = Report {
        retained: 0,
        absent: Vec::new(),
        problems: read.problems.iter().map(ToString::to_string).collect(),
    };
    let anchors: BTreeSet<&str> = read.entries.iter().filter_map(adopt_anchor).collect();
    for anchor in anchors {
        match retain(checkout, anchor) {
            Ok(true) => report.retained += 1,
            Ok(false) => report.absent.push(anchor.to_owned()),
            Err(cause) => report.problems.push(cause),
        }
    }
    Ok(report)
}

/// Create only: another value in this namespace is an error, never overwritten.
/// Concurrent creators of the same root are harmless; no GC setting is changed.
fn retain(checkout: &Path, anchor: &str) -> Result<bool, String> {
    if !matches!(anchor.len(), 40 | 64) || !anchor.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!(
            "cannot retain adopt: {anchor:?} is not a full commit id"
        ));
    }
    let mut reader = bind::git(checkout)
        .arg("cat-file")
        .arg("--batch-check=%(objecttype)")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot read adopt {anchor}: {error}"))?;
    let written = reader
        .stdin
        .take()
        .ok_or_else(|| "missing Git input pipe".to_owned())
        .and_then(|mut input| {
            input
                .write_all(anchor.as_bytes())
                .and_then(|()| input.write_all(b"\n"))
                .map_err(|error| format!("cannot read adopt {anchor}: {error}"))
        });
    let object = reader
        .wait_with_output()
        .map_err(|error| format!("cannot read adopt {anchor}: {error}"))?;
    written?;
    if !object.status.success() {
        return Err(format!(
            "cannot read adopt {anchor}: {}",
            String::from_utf8_lossy(&object.stderr).trim()
        ));
    }
    if object.stdout.strip_suffix(b" missing\n") == Some(anchor.as_bytes()) {
        return Ok(false);
    }
    if object.stdout != b"commit\n" {
        return Err(format!(
            "cannot retain adopt {anchor}: object is not a commit"
        ));
    }
    let reference = format!("refs/knives/adopts/{anchor}");
    let created = bind::git(checkout)
        .args(["update-ref", "--no-deref", &reference, anchor, ""])
        .output()
        .map_err(|error| format!("cannot retain adopt {anchor}: {error}"))?;
    if created.status.success() {
        return Ok(true);
    }
    let existing = bind::git(checkout)
        .args([
            "for-each-ref",
            "--format=%(objectname)%09%(symref)%09%(refname)",
            &reference,
        ])
        .output()
        .map_err(|error| format!("cannot read {reference}: {error}"))?;
    let existing_text = String::from_utf8_lossy(&existing.stdout);
    let mut fields = existing_text.trim_end_matches('\n').split('\t');
    if existing.status.success()
        && fields.next() == Some(anchor)
        && fields.next() == Some("")
        && fields.next() == Some(reference.as_str())
        && fields.next().is_none()
    {
        return Ok(true);
    }
    Err(format!(
        "cannot retain adopt {anchor}: {}",
        String::from_utf8_lossy(&created.stderr).trim()
    ))
}
