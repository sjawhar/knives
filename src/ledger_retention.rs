//! Git reachability roots for commits recorded by release cuts and adopts.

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

/// The retention namespace and recorded commit, including older text-only events.
fn release_anchor(entry: &Entry) -> Option<(&'static str, &str)> {
    if entry.kind != Kind::Event {
        return None;
    }
    let subject = entry.subject.as_deref()?;
    let namespace = if entry
        .text
        .strip_prefix("cut ")
        .and_then(|text| text.strip_prefix(subject))
        .is_some_and(|text| text.starts_with(" as "))
    {
        "cuts"
    } else {
        let delta = entry
            .text
            .strip_prefix("edited ")?
            .strip_prefix(subject)?
            .strip_prefix(" as ")?
            .split_once(" parent(s): ")?
            .1;
        if !delta.starts_with("adopted:") {
            return None;
        }
        "adopts"
    };
    let anchor = entry
        .evidence
        .first()
        .map(String::as_str)
        .or(entry.anchor.as_deref())?;
    Some((namespace, anchor))
}

/// Retain before appending the event: a failed ref write must not leave a durable
/// record claiming that its commit was recorded successfully.
pub(crate) fn before_record(checkout: &Path, entry: &Entry) -> Result<(), String> {
    if let Some((namespace, anchor)) = release_anchor(entry)
        && !retain(checkout, namespace, anchor)?
    {
        return Err(format!(
            "cannot retain release anchor {anchor}: its commit is absent"
        ));
    }
    Ok(())
}

/// Backfill every distinct cut and adopt anchor, without changing entries,
/// release refs, Jujutsu visibility, or the cut's preservation decisions.
pub fn backfill(checkout: &Path, ledger: &Ledger) -> Result<Report, crate::ledger::LedgerError> {
    let read = ledger.read()?;
    let mut report = Report {
        retained: 0,
        absent: Vec::new(),
        problems: read.problems.iter().map(ToString::to_string).collect(),
    };
    let anchors: BTreeSet<(&str, &str)> = read.entries.iter().filter_map(release_anchor).collect();
    for (namespace, anchor) in anchors {
        match retain(checkout, namespace, anchor) {
            Ok(true) => report.retained += 1,
            Ok(false) => report.absent.push(anchor.to_owned()),
            Err(cause) => report.problems.push(cause),
        }
    }
    Ok(report)
}

/// Create only: another value in this namespace is an error, never overwritten.
/// Concurrent creators of the same root are harmless; no GC setting is changed.
fn retain(checkout: &Path, namespace: &str, anchor: &str) -> Result<bool, String> {
    if !matches!(anchor.len(), 40 | 64) || !anchor.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!(
            "cannot retain release anchor: {anchor:?} is not a full commit id"
        ));
    }
    let mut reader = bind::git(checkout)
        .arg("cat-file")
        .arg("--batch-check=%(objecttype)")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot read release anchor {anchor}: {error}"))?;
    let written = reader
        .stdin
        .take()
        .ok_or_else(|| "missing Git input pipe".to_owned())
        .and_then(|mut input| {
            input
                .write_all(anchor.as_bytes())
                .and_then(|()| input.write_all(b"\n"))
                .map_err(|error| format!("cannot read release anchor {anchor}: {error}"))
        });
    let object = reader
        .wait_with_output()
        .map_err(|error| format!("cannot read release anchor {anchor}: {error}"))?;
    written?;
    if !object.status.success() {
        return Err(format!(
            "cannot read release anchor {anchor}: {}",
            String::from_utf8_lossy(&object.stderr).trim()
        ));
    }
    if object.stdout.strip_suffix(b" missing\n") == Some(anchor.as_bytes()) {
        return Ok(false);
    }
    if object.stdout != b"commit\n" {
        return Err(format!(
            "cannot retain release anchor {anchor}: object is not a commit"
        ));
    }
    let reference = format!("refs/knives/{namespace}/{anchor}");
    // Git's must-not-exist old value follows a dangling symref, even with
    // --no-deref. Reject that existing ref before attempting create-only CAS.
    let symbolic = bind::git(checkout)
        .args(["symbolic-ref", "--quiet", &reference])
        .output()
        .map_err(|error| format!("cannot read {reference}: {error}"))?;
    if symbolic.status.code() != Some(1) {
        return Err(format!(
            "cannot retain release anchor {anchor}: {reference} is symbolic or unreadable"
        ));
    }
    let created = bind::git(checkout)
        .args(["update-ref", "--no-deref", &reference, anchor, ""])
        .output()
        .map_err(|error| format!("cannot retain release anchor {anchor}: {error}"))?;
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
        "cannot retain release anchor {anchor}: {}",
        String::from_utf8_lossy(&created.stderr).trim()
    ))
}
