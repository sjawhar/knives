//! A command run where a directory is mounted a second time, the way a
//! container's `~/src` is a bind mount of `/data/src`: a path reached through
//! the mount is the same directory, but `..` above the mount point is the
//! mount point's parent, not the source's. A symbolic link cannot stand in for
//! the mount: knives resolves every path through links, and a link's `..` is
//! the physical parent, so both spellings already agree.
//!
//! The mount is made in a user and mount namespace of the command's own
//! (`unshare --user --map-root-user --mount`), so no test needs privilege and
//! no mount outlives its command.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]
#![allow(
    unreachable_pub,
    dead_code,
    reason = "a test fixture included by path: not every test target uses every helper"
)]

use std::path::Path;
use std::process::{Command, Output};

/// Where a directory is mounted again: `source` shown at `mount_point`.
#[derive(Clone, Copy)]
pub struct Mount<'a> {
    pub source: &'a Path,
    pub mount_point: &'a Path,
}

/// How a command runs through the mount: as whom, where, and beside what.
#[derive(Clone, Copy)]
pub struct Through<'a> {
    /// `KNIVES_OWNER`, where the command is knives.
    pub owner: Option<&'a str>,
    /// The working directory, as the mount spells it.
    pub directory: &'a Path,
    /// Where a `sleep` works for as long as the command runs, as the mount
    /// spells it. The `sleep` is no process of knives or its session: it does
    /// not carry `KNIVES_OWNER`.
    pub sleeper: Option<&'a Path>,
}

impl Mount<'_> {
    /// `path`, inside [`Self::source`], as the mount spells it.
    pub fn spell(&self, path: &Path) -> std::path::PathBuf {
        self.mount_point.join(
            path.strip_prefix(self.source)
                .expect("a path inside the mounted directory"),
        )
    }

    /// `command`'s program, arguments and environment, run as `through` says
    /// in a user and mount namespace of its own where [`Self::source`] is
    /// mounted at [`Self::mount_point`].
    pub fn run(&self, command: &Command, through: Through<'_>) -> Output {
        run_mounted(&[*self], command, through)
    }
}

/// `command`'s program, arguments and environment, run as `through` says in
/// a user and mount namespace of its own where each of `mounts` is made, in
/// order: a later mount at or above an earlier one's point covers it, as a
/// container's mounts stack.
pub fn run_mounted(mounts: &[Mount<'_>], command: &Command, through: Through<'_>) -> Output {
    const SCRIPT: &str = r#"
while [ "$1" != -- ]; do
    mount --bind "$1" "$2" || exit 125
    shift 2
done
shift
sleeper=
if [ -n "$KNIVES_TEST_SLEEP_IN" ]; then
    (cd "$KNIVES_TEST_SLEEP_IN" && exec sleep 120) &
    sleeper=$!
    until [ "$(cat "/proc/$sleeper/comm" 2>/dev/null)" = sleep ]; do
        case "$(cut -d' ' -f3 "/proc/$sleeper/stat" 2>/dev/null)" in
            Z | '') exit 125 ;;
        esac
    done
fi
cd "$KNIVES_TEST_RUN_IN" || exit 125
if [ -n "$KNIVES_TEST_OWNER" ]; then
    KNIVES_OWNER="$KNIVES_TEST_OWNER" "$@"
else
    "$@"
fi
status=$?
[ -z "$sleeper" ] || kill "$sleeper"
exit "$status"
"#;
    let mut outer = Command::new("unshare");
    outer
        .args([
            "--user",
            "--map-root-user",
            "--mount",
            "--",
            "sh",
            "-c",
            SCRIPT,
        ])
        .arg("sh");
    for mount in mounts {
        outer.arg(mount.source).arg(mount.mount_point);
    }
    outer
        .arg("--")
        .arg(command.get_program())
        .args(command.get_args())
        .env("KNIVES_TEST_RUN_IN", through.directory)
        .env(
            "KNIVES_TEST_SLEEP_IN",
            through.sleeper.unwrap_or_else(|| Path::new("")),
        )
        .env("KNIVES_TEST_OWNER", through.owner.unwrap_or_default());
    if let Some(directory) = command.get_current_dir() {
        outer.current_dir(directory);
    }
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => outer.env(name, value),
            None => outer.env_remove(name),
        };
    }
    outer.output().expect("run through the mounts")
}

/// Refuses to run a bind-mount test where this machine cannot make the mount,
/// rather than passing without having looked.
pub fn assert_available() {
    let scratch = tempfile::tempdir().expect("create probe directory");
    let (source, target) = (scratch.path().join("a"), scratch.path().join("b"));
    std::fs::create_dir(&source).expect("create probe source");
    std::fs::create_dir(&target).expect("create probe target");
    let probe = Command::new("unshare")
        .args([
            "--user",
            "--map-root-user",
            "--mount",
            "--",
            "mount",
            "--bind",
        ])
        .arg(&source)
        .arg(&target)
        .output()
        .expect("run unshare");
    assert!(
        probe.status.success(),
        "this test needs unprivileged user and mount namespaces \
         (`unshare --user --map-root-user --mount`), which this machine refused; on \
         Ubuntu 24.04 run `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0`: {}",
        String::from_utf8_lossy(&probe.stderr)
    );
}
