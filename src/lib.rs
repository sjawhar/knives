//! `knives`: multi-fork, multi-agent maintenance.
//!
//! Make the state of a fork cheap enough to query that no agent has a reason to
//! guess, and make collisions between agents visible before they cost work.
//!
//! The crate is split so the rules can be tested without a repository:
//!
//! - [`detect`] is pure. Functions from parsed values to findings, no I/O.
//! - [`own_lines`] is pure too. It reads which of a member's own lines a
//!   release holds, from the bytes that [`jj`] read.
//! - [`ids`] gives every identifier its own type, because mixing a change id
//!   with a commit id, or a local bookmark with its remote counterpart, are the
//!   two mistakes this domain actually invites.
//! - [`jj`] is the only module that opens a repository.
//! - [`ledger`] is the only module that knows what a notch is: an append-only
//!   record per repository of what happened and what was decided, which is the
//!   half of state that [`store`] deletes when intent changes; [`ledger_git`]
//!   and [`ledger_sweep`] carry it between machines.
//! - [`forge`] is the only module that talks to a hosting service.
//! - [`config`] and [`store`] own the two things that cannot be recomputed:
//!   which repos are managed, and who is working on what and why; [`lock`] is
//!   the advisory file lock every writer of such a file holds.
//! - [`hook`] owns harness-facing session state and behavior.
//! - [`bind`] decides which registry entry a directory is, from its remotes.
//! - [`liveness`] says whether a process on this machine still works in a
//!   directory, and which machine and PID namespace a claim was taken in.

pub mod bind;
pub mod carriage;
pub mod changelog_union;
pub mod cli;
pub mod commands;
pub mod config;
pub mod consumer_pins;
pub mod detect;
pub mod forbidden;
pub mod forge;
pub mod forge_cache;
pub mod hook;
pub mod ids;
pub mod jj;
pub mod ledger;
pub mod ledger_git;
pub mod ledger_retention;
pub mod ledger_sweep;
pub mod liveness;
pub mod lock;
pub mod output;
pub mod own_lines;
pub mod pins;
#[allow(
    clippy::redundant_pub_crate,
    reason = "private ref diagnostics are shared by sibling modules, not exported"
)]
mod ref_lock;
pub mod release_model;
pub mod release_pins;
pub mod remote_url;
pub mod removal;
pub mod seen;
pub mod snapshot;
pub mod spelling;
pub mod statement;
pub mod store;
pub mod timing;

/// The unit tests' environment: the one every integration test runs git, jj
/// and knives in, set once for the process before `main`.
#[cfg(test)]
#[path = "../tests/common/isolation.rs"]
mod test_isolation;
