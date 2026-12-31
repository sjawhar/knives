//! The approved packet that `knives release cut --expect FILE` reads, and its
//! comparison with what a recording cut found ([`ApprovedPacket::difference`]).
//!
//! A cut that loses lines goes ahead only where `--allow-loss` gives a
//! reason, and that reason is one text for the whole run. The packet is the
//! approving review's own record of the losses it waived and of the
//! composition it waived them for. With it the cut refuses unless what it
//! found is exactly that, compared inside the command: the first pass
//! compares before it makes the write's root ref, the second again before it
//! lands the write ([`super::release_recording::record_in_two_passes`]).
//!
//! Each loss record holds the values knives itself holds for the finding:
//! [`Lost`](knives::own_lines::Lost)'s path, kind, line and text, with the
//! release that lost the line and the fix by hand it belongs to
//! ([`LostLine`]) and the member charged with its listing write
//! ([`LostMember`]). So the comparison is equality of those values, and the
//! packet sets no byte rule of its own: a line's text is knives' own, its
//! tabs included, never the U+FFFD that knives prints for one, and an added
//! file that the release changed holds knives' digest of that file's
//! non-blank lines, never a hash of its bytes.
//!
//! The packet comes from the review, never from the run it checks. A
//! first-pass refusal over lost lines with the global `--json` prints what
//! the cut found in the packet's form, with `approved_by` null
//! ([`findings_report`]): that report is no packet until the reviewer who
//! approves its losses fills in `approved_by`, and nothing here fills it in
//! or writes a packet file.

use std::path::Path;

use knives::commands::release::{ListingReference, LostFix, LostLine, LostMember};
use knives::ids::CommitId;
use knives::ledger::{inline_human_text, problem_human_text};
use knives::own_lines::LostKind;
use knives::release_model::{RecordedWrite, RecordedWriteKind};
use serde::{Deserialize, Serialize};

/// The packet as its JSON gives it. Each object refuses a field it does
/// not name, and a field given twice, at every depth; each field is
/// required, a nullable one too ([`nullable`]). `approved_by` is null in
/// a findings report ([`findings_report`]), which no cut reads as a packet
/// ([`ApprovedPacket::checked`]).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PacketForm {
    release: ReleaseForm,
    composition: CompositionForm,
    losses: Vec<LossForm>,
    #[serde(deserialize_with = "nullable")]
    approved_by: Option<ApprovalForm>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseForm {
    name: String,
    #[serde(deserialize_with = "nullable")]
    commit: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompositionForm {
    members: Vec<MemberForm>,
    carriers: Vec<CarrierForm>,
    #[serde(deserialize_with = "nullable")]
    read_against: Option<WriteForm>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemberForm {
    name: String,
    commit: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CarrierForm {
    commit: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteForm {
    release: String,
    kind: String,
    commit: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LossForm {
    member: MemberForm,
    #[serde(deserialize_with = "nullable")]
    listing_write: Option<WriteForm>,
    path: String,
    kind: String,
    #[serde(deserialize_with = "nullable")]
    line: Option<u32>,
    #[serde(deserialize_with = "nullable")]
    text: Option<String>,
    #[serde(deserialize_with = "nullable")]
    lost_in: Option<String>,
    #[serde(deserialize_with = "nullable")]
    fix: Option<FixForm>,
    multiplicity: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixForm {
    name: String,
    commit: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalForm {
    approver: String,
    approval: String,
}

/// A field that may be null but must be there: through `deserialize_with`,
/// a missing field is an error, where a plain `Option` would read it as
/// null.
fn nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

/// One finding of a cut, or one record of a packet, by every value that
/// identifies it: the member charged, by its recorded name and commit; the
/// write that lists it ([`LostMember::reference`]); the path, kind, line and
/// text of the lost entry; the release that lost it ([`LostLine::release`]);
/// and the fix by hand it belongs to ([`LostLine::fix`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Loss {
    member: (String, CommitId),
    listing_write: Option<ListingReference>,
    path: String,
    kind: LostKind,
    line: Option<u32>,
    text: Option<String>,
    lost_in: Option<CommitId>,
    fix: Option<LostFix>,
}

impl Loss {
    /// The finding `line` of `member`, as knives holds it, the member being
    /// `(name, commit)`: its recorded name, the name the cut's composition
    /// gives that commit ([`Found::members`]), never the label a refusal
    /// prints it with (`name@short id`), and its full id, where a record
    /// may hold it by a short one.
    pub(crate) fn found(
        member: &LostMember,
        (name, commit): (String, CommitId),
        line: &LostLine,
    ) -> Self {
        Self {
            member: (name, commit),
            listing_write: member.reference.clone(),
            path: line.lost.path.clone(),
            kind: line.lost.kind,
            line: line.lost.line,
            text: line.lost.text.clone(),
            lost_in: line.release.clone(),
            fix: line.fix.clone(),
        }
    }

    /// The same finding with each commit a ledger event gives, its listing
    /// write's, the release's that lost it and its fix's, as `full` reads
    /// it: an event may hold a commit by a short id, which no packet can
    /// state.
    pub(crate) fn with_full_ids(mut self, full: impl Fn(&CommitId) -> CommitId) -> Self {
        if let Some(listing) = &mut self.listing_write {
            listing.write.commit = full(&listing.write.commit);
        }
        if let Some(lost_in) = &mut self.lost_in {
            *lost_in = full(lost_in);
        }
        if let Some(fix) = &mut self.fix {
            fix.commit = full(&fix.commit);
        }
        self
    }

    /// Every value of the finding, for a person: `PATH:LINE KIND ‹TEXT› of
    /// MEMBER COMMIT, listed by WRITE, lost in COMMIT, of FIX`. Each text
    /// that a packet or a repository gives is escaped.
    fn shown(&self) -> String {
        let at = self.line.map_or_else(
            || inline_human_text(&self.path),
            |line| format!("{}:{line}", inline_human_text(&self.path)),
        );
        let text = self.text.as_deref().map_or_else(
            || "with no text".to_owned(),
            |text| format!("‹{}›", inline_human_text(text)),
        );
        let fix = self.fix.as_ref().map_or_else(
            || "of no fix by hand".to_owned(),
            |fix| {
                format!(
                    "of the fix by hand {} {}",
                    inline_human_text(&fix.name),
                    fix.commit.as_str()
                )
            },
        );
        format!(
            "{at} {} {text} of {} {}, listed by {}, lost in {}, {fix}",
            kind_name(self.kind),
            inline_human_text(&self.member.0),
            self.member.1.as_str(),
            write_shown(self.listing_write.as_ref()),
            self.lost_in.as_ref().map_or("no release", CommitId::as_str),
        )
    }
}

/// `kind` as the packet and knives' JSON name it.
const fn kind_name(kind: LostKind) -> &'static str {
    match kind {
        LostKind::Added => "added",
        LostKind::Removed => "removed",
        LostKind::File => "file",
        LostKind::Mode => "mode",
        LostKind::WordLimit => "word-limit",
        LostKind::Conflict => "conflict",
        LostKind::AddedFileChanged => "added-file-changed",
    }
}

/// A write's `kind` as the packet names it.
const fn write_kind(kind: RecordedWriteKind) -> &'static str {
    match kind {
        RecordedWriteKind::Cut => "cut",
        RecordedWriteKind::Edit => "edit",
    }
}

/// A write for a person: `RELEASE's cut COMMIT`, or `no write`.
fn write_shown(write: Option<&ListingReference>) -> String {
    write.map_or_else(
        || "no write".to_owned(),
        |write| {
            format!(
                "{}'s {} {}",
                inline_human_text(&write.release),
                write_kind(write.write.kind),
                write.write.commit.as_str()
            )
        },
    )
}

/// What a refused cut found, in the packet's form ([`PacketForm`]), with
/// `approved_by` null: the findings report ([`findings_report`]). Each
/// struct here gives its fields in the packet's order.
#[derive(Serialize)]
struct ReportForm<'a> {
    release: ReleaseReport<'a>,
    composition: CompositionReport<'a>,
    losses: Vec<LossReport<'a>>,
    /// Always null: a reviewer fills it in, never knives.
    approved_by: (),
}

#[derive(Serialize)]
struct ReleaseReport<'a> {
    name: &'a str,
    commit: Option<&'a str>,
}

#[derive(Serialize)]
struct CompositionReport<'a> {
    members: Vec<MemberReport<'a>>,
    carriers: Vec<CarrierReport<'a>>,
    read_against: Option<WriteReport<'a>>,
}

#[derive(Serialize)]
struct MemberReport<'a> {
    name: &'a str,
    commit: &'a str,
}

#[derive(Serialize)]
struct CarrierReport<'a> {
    commit: &'a str,
}

#[derive(Serialize)]
struct WriteReport<'a> {
    release: &'a str,
    kind: &'static str,
    commit: &'a str,
}

impl<'a> WriteReport<'a> {
    fn of(write: &'a ListingReference) -> Self {
        Self {
            release: &write.release,
            kind: write_kind(write.write.kind),
            commit: write.write.commit.as_str(),
        }
    }
}

#[derive(Serialize)]
struct LossReport<'a> {
    member: MemberReport<'a>,
    listing_write: Option<WriteReport<'a>>,
    path: &'a str,
    kind: &'static str,
    line: Option<u32>,
    text: Option<&'a str>,
    lost_in: Option<&'a str>,
    fix: Option<FixReport<'a>>,
    multiplicity: u32,
}

#[derive(Serialize)]
struct FixReport<'a> {
    name: &'a str,
    commit: &'a str,
}

/// What `found` holds, as one JSON object in the packet's form: the
/// release, its commit null where the cut builds it; every member the
/// event records and each carrier, in its order; the write the release is
/// read against; each loss once, in the order it was first found, with
/// the number of findings of it as its multiplicity; and `approved_by`
/// null. With `approved_by` filled in, and nothing else changed, it is the
/// packet that approves exactly `found` ([`ApprovedPacket::difference`]).
pub(crate) fn findings_report(found: &Found<'_>) -> serde_json::Result<String> {
    let mut grouped: Vec<(&Loss, u32)> = Vec::new();
    for loss in &found.losses {
        if let Some((_, count)) = grouped.iter_mut().find(|(known, _)| *known == loss) {
            *count = count.saturating_add(1);
        } else {
            grouped.push((loss, 1));
        }
    }
    let report = ReportForm {
        release: ReleaseReport {
            name: found.release,
            commit: (!found.builds).then(|| found.commit.as_str()),
        },
        composition: CompositionReport {
            members: found
                .members
                .iter()
                .map(|(name, commit)| MemberReport {
                    name,
                    commit: commit.as_str(),
                })
                .collect(),
            carriers: found
                .carriers
                .iter()
                .map(|commit| CarrierReport {
                    commit: commit.as_str(),
                })
                .collect(),
            read_against: found.read_against.as_ref().map(WriteReport::of),
        },
        losses: grouped
            .into_iter()
            .map(|(loss, multiplicity)| LossReport {
                member: MemberReport {
                    name: &loss.member.0,
                    commit: loss.member.1.as_str(),
                },
                listing_write: loss.listing_write.as_ref().map(WriteReport::of),
                path: &loss.path,
                kind: kind_name(loss.kind),
                line: loss.line,
                text: loss.text.as_deref(),
                lost_in: loss.lost_in.as_ref().map(CommitId::as_str),
                fix: loss.fix.as_ref().map(|fix| FixReport {
                    name: &fix.name,
                    commit: fix.commit.as_str(),
                }),
                multiplicity,
            })
            .collect(),
        approved_by: (),
    };
    serde_json::to_string_pretty(&report)
}

/// One loss record of a packet: a loss, and how many findings of it the
/// review approved.
#[derive(Debug)]
struct Record {
    loss: Loss,
    multiplicity: u32,
}

/// What a recording cut found, as its event would record it, for the
/// comparison with an approved packet ([`ApprovedPacket::difference`]).
#[derive(Debug)]
pub(crate) struct Found<'a> {
    /// The release the cut records.
    pub(crate) release: &'a str,
    /// The commit the cut records: an existing one, or the one it builds.
    pub(crate) commit: &'a CommitId,
    /// Whether the cut builds `commit`, whose id no review can know.
    pub(crate) builds: bool,
    /// Every member the event records, each by its name and commit.
    pub(crate) members: Vec<(String, CommitId)>,
    /// Each carrier the event records.
    pub(crate) carriers: &'a [CommitId],
    /// The write the event names as what the release is read against.
    pub(crate) read_against: Option<ListingReference>,
    /// Each finding the event records as lost, from every check that found
    /// it, in the event's order.
    pub(crate) losses: Vec<Loss>,
}

/// The approved packet `--expect` names, read once and checked whole
/// ([`Self::read`]).
#[derive(Debug)]
pub(crate) struct ApprovedPacket {
    /// The file it was read from, as a message shows it.
    shown: String,
    release: String,
    commit: Option<CommitId>,
    members: Vec<(String, CommitId)>,
    carriers: Vec<CommitId>,
    read_against: Option<ListingReference>,
    losses: Vec<Record>,
    approver: String,
    approval: String,
}

impl ApprovedPacket {
    /// Read the packet at `path` once, as a whole: one JSON object, UTF-8.
    /// `Err` says why it is unreadable: it cannot be read, is not UTF-8 or
    /// not one JSON object; it gives a field twice at any depth, a field
    /// the form does not name, or a value of the wrong type; it lacks a
    /// field; a commit is not a full id; an integer is outside 1 to
    /// 4294967295; two members or two carriers have one commit; two loss
    /// records have one identity; or it holds no loss.
    pub(crate) fn read(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|error| problem_human_text(&error.to_string()))?;
        let text =
            std::str::from_utf8(&bytes).map_err(|error| format!("it is not UTF-8: {error}"))?;
        let value: serde_json::Value =
            serde_json::from_str(text).map_err(|error| problem_human_text(&error.to_string()))?;
        objects_where_the_form_has_objects(&value, "", false)?;
        let form: PacketForm =
            serde_json::from_str(text).map_err(|error| problem_human_text(&error.to_string()))?;
        Self::checked(form, inline_human_text(&path.display().to_string()))
    }

    /// The file it was read from, as a message shows it.
    pub(crate) fn shown(&self) -> &str {
        &self.shown
    }

    /// Who approved the losses, and where that approval is recorded, as a
    /// message shows them.
    pub(crate) fn approved_by(&self) -> String {
        format!(
            "{} ({})",
            inline_human_text(&self.approver),
            inline_human_text(&self.approval)
        )
    }

    /// The packet `form` holds, each value checked and in knives' own types.
    /// A form whose `approved_by` is null is a findings report
    /// ([`findings_report`]), which no review has approved: no packet.
    fn checked(form: PacketForm, shown: String) -> Result<Self, String> {
        let Some(approved_by) = form.approved_by else {
            return Err(
                "its approved_by is null: a findings report is no packet until the \
                        reviewer who approves its losses fills in approved_by"
                    .to_owned(),
            );
        };
        if approved_by.approver.trim().is_empty() || approved_by.approval.trim().is_empty() {
            return Err(
                "its approved_by names no approver or no approval: each must hold more \
                 than whitespace"
                    .to_owned(),
            );
        }
        let commit = form
            .release
            .commit
            .as_deref()
            .map(|commit| full_commit("release.commit", commit))
            .transpose()?;
        let mut members = Vec::with_capacity(form.composition.members.len());
        for (index, member) in form.composition.members.into_iter().enumerate() {
            let field = format!("composition.members[{index}].commit");
            let commit = full_commit(&field, &member.commit)?;
            if members.iter().any(|(_, known)| *known == commit) {
                return Err(format!(
                    "{field}: the commit {} is a member twice",
                    commit.as_str()
                ));
            }
            members.push((member.name, commit));
        }
        let mut carriers = Vec::with_capacity(form.composition.carriers.len());
        for (index, carrier) in form.composition.carriers.into_iter().enumerate() {
            let field = format!("composition.carriers[{index}].commit");
            let commit = full_commit(&field, &carrier.commit)?;
            if carriers.contains(&commit) {
                return Err(format!(
                    "{field}: the commit {} is a carrier twice",
                    commit.as_str()
                ));
            }
            carriers.push(commit);
        }
        let read_against = form
            .composition
            .read_against
            .map(|write| listing_write("composition.read_against", write))
            .transpose()?;
        let losses = checked_losses(form.losses)?;
        Ok(Self {
            shown,
            release: form.release.name,
            commit,
            members,
            carriers,
            read_against,
            losses,
            approver: approved_by.approver,
            approval: approved_by.approval,
        })
    }

    /// The first difference between `found` and this packet, for a person,
    /// or `None` where `found` is exactly this packet. In this order: the
    /// release's name; its commit, where the packet gives one, and where
    /// the cut records an existing commit, which the packet must give; the
    /// members and the carriers, each as a set; the write the release is
    /// read against; then the losses, each finding against the record of
    /// its identity, whose multiplicity must be the number of findings of
    /// it, and each record against the findings. A cut that finds no loss
    /// matches no packet, as a packet holds at least one record.
    pub(crate) fn difference(&self, found: &Found<'_>) -> Option<String> {
        self.release_difference(found)
            .or_else(|| {
                set_difference("member", &self.members, &found.members, |(name, commit)| {
                    format!("{} {}", inline_human_text(name), commit.as_str())
                })
            })
            .or_else(|| {
                set_difference("carrier", &self.carriers, found.carriers, |commit| {
                    commit.as_str().to_owned()
                })
            })
            .or_else(|| {
                (self.read_against != found.read_against).then(|| {
                    format!(
                        "the packet reads the release against {}, and it reads it against {}",
                        write_shown(self.read_against.as_ref()),
                        write_shown(found.read_against.as_ref())
                    )
                })
            })
            .or_else(|| self.loss_difference(&found.losses))
    }

    fn release_difference(&self, found: &Found<'_>) -> Option<String> {
        if self.release != found.release {
            return Some(format!(
                "the packet's release is {}, and it cuts {}",
                inline_human_text(&self.release),
                inline_human_text(found.release)
            ));
        }
        let verb = if found.builds { "builds" } else { "records" };
        match &self.commit {
            None if found.builds => None,
            None => Some(format!(
                "the packet's release commit is null, and it records the existing commit {}",
                found.commit.as_str()
            )),
            Some(commit) if commit == found.commit => None,
            Some(commit) => Some(format!(
                "the packet's release commit is {}, and it {verb} {}",
                commit.as_str(),
                found.commit.as_str()
            )),
        }
    }

    fn loss_difference(&self, found: &[Loss]) -> Option<String> {
        if found.is_empty() {
            return Some(format!(
                "it finds no loss at all, and the packet holds {} loss record(s)",
                self.losses.len()
            ));
        }
        for (index, loss) in found.iter().enumerate() {
            if found.iter().take(index).any(|earlier| earlier == loss) {
                continue;
            }
            let count = found.iter().filter(|other| *other == loss).count();
            let Some(record) = self.losses.iter().find(|record| record.loss == *loss) else {
                return Some(format!(
                    "it finds a loss the packet does not hold: {}",
                    loss.shown()
                ));
            };
            if usize::try_from(record.multiplicity).ok() != Some(count) {
                return Some(format!(
                    "it finds {count} of a loss whose multiplicity in the packet is {}: {}",
                    record.multiplicity,
                    loss.shown()
                ));
            }
        }
        self.losses
            .iter()
            .find(|record| !found.contains(&record.loss))
            .map(|record| {
                format!(
                    "the packet holds a loss it does not find: {}",
                    record.loss.shown()
                )
            })
    }
}

/// The first difference between `approved`, a packet's set, and `found`,
/// a cut's, each item of which is a `what` that `shown` names: one the cut
/// records that the packet does not hold, else one the packet holds that
/// the cut does not record.
fn set_difference<T: PartialEq>(
    what: &str,
    approved: &[T],
    found: &[T],
    shown: impl Fn(&T) -> String,
) -> Option<String> {
    if let Some(extra) = found.iter().find(|item| !approved.contains(item)) {
        return Some(format!(
            "it records the {what} {}, which the packet's composition does not hold",
            shown(extra)
        ));
    }
    approved
        .iter()
        .find(|item| !found.contains(item))
        .map(|missing| {
            format!(
                "the packet's composition holds the {what} {}, which it does not record",
                shown(missing)
            )
        })
}

/// The loss records of a packet, each checked, none of them two of one
/// identity, and at least one.
fn checked_losses(forms: Vec<LossForm>) -> Result<Vec<Record>, String> {
    if forms.is_empty() {
        return Err("its losses array is empty: a packet approves at least one loss".to_owned());
    }
    let mut records: Vec<Record> = Vec::with_capacity(forms.len());
    for (index, form) in forms.into_iter().enumerate() {
        let record = checked_loss(&format!("losses[{index}]"), form)?;
        if records.iter().any(|known| known.loss == record.loss) {
            return Err(format!(
                "losses[{index}]: two records have one identity, every field but multiplicity: {}",
                record.loss.shown()
            ));
        }
        records.push(record);
    }
    Ok(records)
}

fn checked_loss(field: &str, form: LossForm) -> Result<Record, String> {
    let member = full_commit(&format!("{field}.member.commit"), &form.member.commit)?;
    let listing_write = form
        .listing_write
        .map(|write| listing_write(&format!("{field}.listing_write"), write))
        .transpose()?;
    let kind = serde_json::from_value::<LostKind>(serde_json::Value::String(form.kind.clone()))
        .map_err(|_| {
            format!(
                "{field}.kind: {} is none of added, removed, file, mode, word-limit, conflict, \
                 added-file-changed",
                inline_human_text(&form.kind)
            )
        })?;
    let line = form
        .line
        .map(|line| at_least_one(&format!("{field}.line"), line))
        .transpose()?;
    let lost_in = form
        .lost_in
        .as_deref()
        .map(|commit| full_commit(&format!("{field}.lost_in"), commit))
        .transpose()?;
    let fix = form
        .fix
        .map(|fix| {
            full_commit(&format!("{field}.fix.commit"), &fix.commit).map(|commit| LostFix {
                name: fix.name,
                commit,
            })
        })
        .transpose()?;
    let multiplicity = at_least_one(&format!("{field}.multiplicity"), form.multiplicity)?;
    Ok(Record {
        loss: Loss {
            member: (form.member.name, member),
            listing_write,
            path: form.path,
            kind,
            line,
            text: form.text,
            lost_in,
            fix,
        },
        multiplicity,
    })
}

/// The write `form` names, as knives holds a member's listing write.
fn listing_write(field: &str, form: WriteForm) -> Result<ListingReference, String> {
    let kind = match form.kind.as_str() {
        "cut" => RecordedWriteKind::Cut,
        "edit" => RecordedWriteKind::Edit,
        other => {
            return Err(format!(
                "{field}.kind: {} is neither cut nor edit",
                inline_human_text(other)
            ));
        }
    };
    Ok(ListingReference {
        release: form.release,
        write: RecordedWrite {
            kind,
            commit: full_commit(&format!("{field}.commit"), &form.commit)?,
        },
    })
}

/// `value`, a full commit id: 40 lowercase hexadecimal characters.
fn full_commit(field: &str, value: &str) -> Result<CommitId, String> {
    if value.len() == 40
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        Ok(CommitId::new(value))
    } else {
        Err(format!(
            "{field}: {} is no full commit id, 40 lowercase hexadecimal characters",
            inline_human_text(value)
        ))
    }
}

/// `value`, an integer of the packet, which is 1 or more; JSON gave it
/// without a fraction or an exponent, and no more than 4294967295.
fn at_least_one(field: &str, value: u32) -> Result<u32, String> {
    if value == 0 {
        Err(format!("{field}: 0 is below 1"))
    } else {
        Ok(value)
    }
}

/// Refuse `value`, the packet's JSON at `at` (empty at the top), where an
/// array stands for an object: serde reads a struct from an array too, by
/// position, so a packet of arrays would pass as a packet of objects. The
/// top is an object; an array stands only where the form has a list
/// (`lists`): `losses`, `composition.members` and `composition.carriers`,
/// and each of their entries is an object. Any other value is left to the
/// form ([`PacketForm`]).
fn objects_where_the_form_has_objects(
    value: &serde_json::Value,
    at: &str,
    lists: bool,
) -> Result<(), String> {
    use serde_json::Value;
    match value {
        Value::Array(entries) if lists => {
            for (index, entry) in entries.iter().enumerate() {
                let place = format!("{at}[{index}]");
                if !entry.is_object() {
                    return Err(format!(
                        "a value of the wrong type: {place} is no JSON object"
                    ));
                }
                objects_where_the_form_has_objects(entry, &place, false)?;
            }
            Ok(())
        }
        Value::Array(_) => Err(if at.is_empty() {
            "it is not one JSON object: it is an array".to_owned()
        } else {
            format!("a value of the wrong type: {at} is a JSON array, where the form has an object")
        }),
        Value::Object(fields) => {
            for (key, field) in fields {
                let place = if at.is_empty() {
                    key.clone()
                } else {
                    format!("{at}.{key}")
                };
                let list = matches!(
                    place.as_str(),
                    "losses" | "composition.members" | "composition.carriers"
                );
                objects_where_the_form_has_objects(field, &place, list)?;
            }
            Ok(())
        }
        _ if at.is_empty() => Err("it is not one JSON object".to_owned()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::{ApprovedPacket, Found, Loss, findings_report};
    use knives::commands::release::{ListingReference, LostLine, LostMember, RecordedMember};
    use knives::ids::CommitId;
    use knives::own_lines::{Lost, LostKind};
    use knives::release_model::{RecordedWrite, RecordedWriteKind};

    const MEMBER: &str = "1111111111111111111111111111111111111111";
    const W0: &str = "2222222222222222222222222222222222222222";
    const P1: &str = "3333333333333333333333333333333333333333";
    const P2: &str = "4444444444444444444444444444444444444444";

    /// A packet of one record, `alpha.txt:2` lost in P1, of `multiplicity`.
    fn packet(multiplicity: &str) -> ApprovedPacket {
        let text = format!(
            r#"{{
              "release": {{ "name": "integration", "commit": "{P2}" }},
              "composition": {{ "members": [], "carriers": [], "read_against": null }},
              "losses": [{{
                "member": {{ "name": "feat/alpha", "commit": "{MEMBER}" }},
                "listing_write": {{ "release": "integration", "kind": "cut", "commit": "{W0}" }},
                "path": "alpha.txt", "kind": "added", "line": 2, "text": "alpha two",
                "lost_in": "{P1}", "fix": null, "multiplicity": {multiplicity}
              }}],
              "approved_by": {{ "approver": "the owner", "approval": "a link" }}
            }}"#
        );
        let dir = tempfile::tempdir().expect("a directory for the packet");
        let path = dir.path().join("packet.json");
        std::fs::write(&path, text).expect("write the packet");
        ApprovedPacket::read(&path).expect("a readable packet")
    }

    /// `alpha.txt:2` of `feat/alpha`, lost in each of `lost_in`.
    fn member(lost_in: &[&str]) -> LostMember {
        LostMember {
            member: RecordedMember {
                commit: CommitId::new(MEMBER),
                name: "feat/alpha".to_owned(),
            },
            reference: Some(ListingReference {
                release: "integration".to_owned(),
                write: RecordedWrite {
                    kind: RecordedWriteKind::Cut,
                    commit: CommitId::new(W0),
                },
            }),
            supersession: false,
            lines: lost_in
                .iter()
                .map(|release| LostLine {
                    lost: Lost {
                        path: "alpha.txt".to_owned(),
                        kind: LostKind::Added,
                        line: Some(2),
                        text: Some("alpha two".to_owned()),
                        carried_forward: false,
                        conflict: None,
                    },
                    release: Some(CommitId::new(*release)),
                    fix: None,
                })
                .collect(),
            word_step_skipped: Vec::new(),
        }
    }

    /// What a cut that records P2 and finds `member`'s lines found: no
    /// member, no carrier, read against nothing.
    fn found<'a>(commit: &'a CommitId, member: &LostMember) -> Found<'a> {
        Found {
            release: "integration",
            commit,
            builds: false,
            members: Vec::new(),
            carriers: &[],
            read_against: None,
            losses: member
                .lines
                .iter()
                .map(|line| {
                    let named = (member.member.name.clone(), member.member.commit.clone());
                    Loss::found(member, named, line)
                })
                .collect(),
        }
    }

    fn difference(packet: &ApprovedPacket, member: &LostMember) -> Option<String> {
        let commit = CommitId::new(P2);
        packet.difference(&found(&commit, member))
    }

    /// The findings report of `found`, parsed.
    fn report(found: &Found<'_>) -> serde_json::Value {
        let text = findings_report(found).expect("serialize the findings report");
        serde_json::from_str(&text).expect("the findings report is JSON")
    }

    #[test]
    fn a_findings_report_counts_identical_findings_in_one_record() {
        // Given: a cut that finds `alpha.txt:2` lost in P1 twice, then in P2:
        // two findings equal in every field, and one that differs in the
        // release that lost it.
        let commit = CommitId::new(P2);
        let member = member(&[P1, P1, P2]);

        // When: its findings report is built.
        let report = report(&found(&commit, &member));

        // Then: two records, in the order first found: P1's of multiplicity
        // 2, P2's of 1; the release commit is the one it records, and
        // `approved_by` is null.
        let at = |pointer: &str| report.pointer(pointer).cloned();
        let losses = report.get("losses").and_then(serde_json::Value::as_array);
        assert_eq!(losses.map(Vec::len), Some(2), "{report}");
        assert_eq!(at("/losses/0/lost_in"), Some(P1.into()), "{report}");
        assert_eq!(at("/losses/0/multiplicity"), Some(2.into()), "{report}");
        assert_eq!(at("/losses/1/lost_in"), Some(P2.into()), "{report}");
        assert_eq!(at("/losses/1/multiplicity"), Some(1.into()), "{report}");
        assert_eq!(at("/release/commit"), Some(P2.into()), "{report}");
        assert_eq!(
            at("/approved_by"),
            Some(serde_json::Value::Null),
            "{report}"
        );
    }

    #[test]
    fn a_findings_report_is_the_packet_of_its_findings_once_approved_by_is_filled_in() {
        // Given: the findings report of a cut that finds a loss twice and
        // another once.
        let commit = CommitId::new(P2);
        let member = member(&[P1, P1, P2]);
        let found = found(&commit, &member);
        let mut report = report(&found);
        let dir = tempfile::tempdir().expect("a directory for the report");
        let path = dir.path().join("report.json");

        // When: the raw report is read as a packet.
        std::fs::write(&path, report.to_string()).expect("write the report");
        let raw = ApprovedPacket::read(&path).expect_err("a raw report is no packet");

        // Then: it is unreadable, as its approved_by is null.
        assert!(raw.contains("approved_by is null"), "{raw}");

        // When: only its approved_by is filled in.
        report
            .as_object_mut()
            .expect("the report is an object")
            .insert(
                "approved_by".to_owned(),
                serde_json::json!({ "approver": "the owner", "approval": "a link" }),
            );
        std::fs::write(&path, report.to_string()).expect("write the approved report");
        let packet = ApprovedPacket::read(&path).expect("an approved report is a packet");

        // Then: it is exactly what the cut found.
        assert_eq!(packet.difference(&found), None);
    }

    #[test]
    fn a_record_of_multiplicity_two_matches_two_findings_of_its_identity() {
        // Given: a record of multiplicity 2, and a run that finds that loss
        // twice, each finding equal in every field.
        let packet = packet("2");

        // Then: it matches; one finding does not.
        assert_eq!(difference(&packet, &member(&[P1, P1])), None);
        let once = difference(&packet, &member(&[P1])).expect("one finding of two refuses");
        assert!(
            once.starts_with("it finds 1 of a loss whose multiplicity"),
            "{once}"
        );
    }

    #[test]
    fn findings_that_differ_only_in_the_release_that_lost_them_are_no_count() {
        // Given: a record of multiplicity 2, and a run that finds the loss
        // twice, the two findings different only in `lost_in`.
        let packet = packet("2");

        // When: the run is compared with it.
        let found = difference(&packet, &member(&[P1, P2]));

        // Then: it refuses: the second finding is another loss, which the
        // packet does not hold, and cannot be absorbed into the count.
        let refused = found.expect("provenance is no count");
        assert!(
            refused.starts_with("it finds 1 of a loss whose multiplicity"),
            "{refused}"
        );
        let first = difference(&packet, &member(&[P2, P1])).expect("either order refuses");
        assert!(
            first.starts_with("it finds a loss the packet does not hold"),
            "{first}"
        );
    }

    #[test]
    fn an_integer_with_a_fraction_or_an_exponent_is_unreadable() {
        for written in ["2.0", "2e0", "2E0", "-2", "0", "4294967296", "\"2\""] {
            let dir = tempfile::tempdir().expect("a directory for the packet");
            let path = dir.path().join("packet.json");
            let text = format!(
                r#"{{"release":{{"name":"r","commit":null}},
                "composition":{{"members":[],"carriers":[],"read_against":null}},
                "losses":[{{"member":{{"name":"m","commit":"{MEMBER}"}},"listing_write":null,
                "path":"p","kind":"file","line":null,"text":null,"lost_in":null,"fix":null,
                "multiplicity":{written}}}],
                "approved_by":{{"approver":"a","approval":"b"}}}}"#
            );
            std::fs::write(&path, text).expect("write the packet");
            assert!(ApprovedPacket::read(&path).is_err(), "{written} was read");
        }
    }

    /// A valid packet's text, `approved_by` being `approval`.
    fn packet_text(approval: &str) -> String {
        format!(
            r#"{{"release":{{"name":"r","commit":null}},
            "composition":{{"members":[{{"name":"m","commit":"{MEMBER}"}}],
            "carriers":[{{"commit":"{W0}"}}],"read_against":null}},
            "losses":[{{"member":{{"name":"m","commit":"{MEMBER}"}},"listing_write":null,
            "path":"p","kind":"file","line":null,"text":null,"lost_in":null,"fix":null,
            "multiplicity":1}}],
            "approved_by":{approval}}}"#
        )
    }

    /// `text` read as a packet from a file.
    fn read_text(text: &str) -> Result<ApprovedPacket, String> {
        let dir = tempfile::tempdir().expect("a directory for the packet");
        let path = dir.path().join("packet.json");
        std::fs::write(&path, text).expect("write the packet");
        ApprovedPacket::read(&path)
    }

    #[test]
    fn an_array_where_the_form_has_an_object_is_unreadable() {
        let valid = packet_text(r#"{"approver":"a","approval":"b"}"#);
        assert!(read_text(&valid).is_ok(), "the control packet is read");
        let arrays = [
            (
                "the top",
                r#"[{"name":"r","commit":null},{},[],null]"#.to_owned(),
            ),
            (
                "release",
                valid.replace(r#"{"name":"r","commit":null}"#, r#"["r",null]"#),
            ),
            (
                "approved_by",
                valid.replace(r#"{"approver":"a","approval":"b"}"#, r#"["a","b"]"#),
            ),
            (
                "a loss's member",
                valid.replace(
                    &format!(r#""member":{{"name":"m","commit":"{MEMBER}"}}"#),
                    &format!(r#""member":["m","{MEMBER}"]"#),
                ),
            ),
            (
                "a carrier",
                valid.replace(&format!(r#"{{"commit":"{W0}"}}"#), &format!(r#"["{W0}"]"#)),
            ),
        ];
        for (place, text) in arrays {
            assert_ne!(text, valid, "{place}: the array replaced an object");
            let read = read_text(&text);
            assert!(
                read.as_ref().is_err_and(|reason| reason.contains("JSON")),
                "{place}: an array for an object was read: {:?}",
                read.map(|_| ())
            );
        }
    }

    #[test]
    fn an_approval_with_no_approver_or_no_link_is_unreadable() {
        for approval in [
            r#"{"approver":"","approval":"b"}"#,
            r#"{"approver":"a","approval":""}"#,
            r#"{"approver":" ","approval":"\t"}"#,
        ] {
            let read = read_text(&packet_text(approval));
            assert!(
                read.as_ref()
                    .is_err_and(|reason| reason.contains("no approver or no approval")),
                "{approval} was read: {:?}",
                read.map(|_| ())
            );
        }
    }
}
