//! Two fixtures that put a test in the window between a check of `finish`
//! and the step it guards, where another process could act.
//!
//! [`RACE`] is a library that, loaded into knives (`LD_PRELOAD`), acts once
//! at one call naming a path: it moves, writes or mounts what the test says,
//! and says so on stderr. Only calls through the C library are seen (std's
//! `open`, `statx`, `rename`, `rmdir` and `unlink`), not rustix's system
//! calls. [`NO_MOUNT_ID`] runs a program where the kernel refuses the
//! `statx` query for a mount ID, as a kernel before Linux 5.8 does.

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

use std::path::{Path, PathBuf};
use std::process::Command;

/// The C source of the race library. It acts once, in the program
/// `KNIVES_RACE_EXE` names (any, where unset), at the call
/// `KNIVES_RACE_AT` names on the path `KNIVES_RACE_CHECKED`:
///
/// - `open`: right before an open of it that follows no symbolic link at
///   its end, a removal's open;
/// - `remove`: right before an `rmdir`, `unlink` or `rename` of it, a
///   removal's last step by name;
/// - `stat:N`: right after the `N`th `statx` of it returns; with
///   `KNIVES_RACE_TRACE` set, each `statx` it counts is named on stderr.
///
/// It then does, in this order, each step whose variables are set: rename
/// `KNIVES_RACE_MOVE_FROM` to `KNIVES_RACE_MOVE_TO`; rename
/// `KNIVES_RACE_SUBSTITUTE` to `KNIVES_RACE_PUT_AT`; write a regular file at
/// `KNIVES_RACE_WRITE_AT`; mount `KNIVES_RACE_BIND_SOURCE` at
/// `KNIVES_RACE_BIND_AT`; mount `KNIVES_RACE_COVER_PROC` over `/proc`. A
/// step that fails ends the process with 78.
pub const RACE: &str = r#"
#undef _FORTIFY_SOURCE
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <limits.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

typedef int (*open_fn)(const char *, int, ...);
typedef int (*openat_fn)(int, const char *, int, ...);
typedef int (*path_fn)(const char *);
typedef int (*rename_fn)(const char *, const char *);
typedef int (*renameat_fn)(int, const char *, int, const char *);
typedef int (*renameat2_fn)(int, const char *, int, const char *, unsigned int);
typedef int (*statx_fn)(int, const char *, int, unsigned int, struct statx *);

static int fired;
static int seen;
static int target = -1;

static const char *setting(const char *name)
{
    const char *value = getenv(name);
    return (value != NULL && *value != '\0') ? value : NULL;
}

/* Whether this process runs the program the fixture acts in. */
static int is_target(void)
{
    if (target < 0) {
        const char *exe = setting("KNIVES_RACE_EXE");
        char self[PATH_MAX];
        ssize_t length = readlink("/proc/self/exe", self, sizeof self - 1);
        if (length >= 0) {
            self[length] = '\0';
        }
        target = exe == NULL || (length >= 0 && strcmp(self, exe) == 0);
    }
    return target;
}

/* Whether `path`, relative to `fd`, names the checked path. */
static int names_checked(int fd, const char *path)
{
    const char *checked = setting("KNIVES_RACE_CHECKED");
    if (checked == NULL || path == NULL) {
        return 0;
    }
    if (strcmp(path, checked) == 0) {
        return 1;
    }
    const char *slash = strrchr(checked, '/');
    if (slash == NULL || fd == AT_FDCWD || strcmp(path, slash + 1) != 0) {
        return 0;
    }
    char link[64];
    char parent[PATH_MAX];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t length = readlink(link, parent, sizeof parent);
    return length == slash - checked && memcmp(parent, checked, (size_t)length) == 0;
}

static void fail(const char *step)
{
    perror(step);
    _exit(78);
}

static int real_rename(const char *from, const char *to)
{
    return ((rename_fn)dlsym(RTLD_NEXT, "rename"))(from, to);
}

static void act(const char *at)
{
    fired = 1;
    const char *from = setting("KNIVES_RACE_MOVE_FROM");
    const char *to = setting("KNIVES_RACE_MOVE_TO");
    if (from != NULL && to != NULL && real_rename(from, to) != 0) {
        fail("race fixture: move");
    }
    const char *substitute = setting("KNIVES_RACE_SUBSTITUTE");
    const char *put_at = setting("KNIVES_RACE_PUT_AT");
    if (substitute != NULL && put_at != NULL && real_rename(substitute, put_at) != 0) {
        fail("race fixture: substitute");
    }
    const char *file = setting("KNIVES_RACE_WRITE_AT");
    if (file != NULL) {
        int fd = ((open_fn)dlsym(RTLD_NEXT, "open"))(file, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0644);
        if (fd < 0 || write(fd, "theirs\n", 7) != 7 || close(fd) != 0) {
            fail("race fixture: write");
        }
    }
    const char *source = setting("KNIVES_RACE_BIND_SOURCE");
    const char *bind_at = setting("KNIVES_RACE_BIND_AT");
    if (source != NULL && bind_at != NULL && mount(source, bind_at, NULL, MS_BIND, NULL) != 0) {
        fail("race fixture: bind");
    }
    const char *cover = setting("KNIVES_RACE_COVER_PROC");
    if (cover != NULL && mount(cover, "/proc", NULL, MS_BIND, NULL) != 0) {
        fail("race fixture: cover /proc");
    }
    fprintf(stderr, "race fixture: acted at the %s of %s\n", at, setting("KNIVES_RACE_CHECKED"));
}

/* Whether the fixture is to act at `at` on `path`, relative to `fd`. */
static int due(const char *at, int fd, const char *path)
{
    const char *when = setting("KNIVES_RACE_AT");
    return !fired && when != NULL && strcmp(when, at) == 0 && names_checked(fd, path) &&
           is_target();
}

static mode_t mode_of(int flags, va_list args)
{
    return ((flags & O_CREAT) != 0 || (flags & O_TMPFILE) == O_TMPFILE) ? va_arg(args, mode_t) : 0;
}

#define OPEN_AT(name)                                                                    \
    int name(int fd, const char *path, int flags, ...)                                   \
    {                                                                                    \
        va_list args;                                                                    \
        va_start(args, flags);                                                           \
        mode_t mode = mode_of(flags, args);                                              \
        va_end(args);                                                                    \
        if ((flags & O_NOFOLLOW) != 0 && due("open", fd, path)) {                        \
            act("open");                                                                 \
        }                                                                                \
        return ((openat_fn)dlsym(RTLD_NEXT, #name))(fd, path, flags, mode);              \
    }

#define OPEN(name)                                                                       \
    int name(const char *path, int flags, ...)                                           \
    {                                                                                    \
        va_list args;                                                                    \
        va_start(args, flags);                                                           \
        mode_t mode = mode_of(flags, args);                                              \
        va_end(args);                                                                    \
        if ((flags & O_NOFOLLOW) != 0 && due("open", AT_FDCWD, path)) {                  \
            act("open");                                                                 \
        }                                                                                \
        return ((open_fn)dlsym(RTLD_NEXT, #name))(path, flags, mode);                    \
    }

OPEN_AT(openat)
OPEN_AT(openat64)
OPEN(open)
OPEN(open64)

#define REMOVE(name)                                                                     \
    int name(const char *path)                                                           \
    {                                                                                    \
        if (due("remove", AT_FDCWD, path)) {                                             \
            act("removal");                                                              \
        }                                                                                \
        return ((path_fn)dlsym(RTLD_NEXT, #name))(path);                                 \
    }

REMOVE(rmdir)
REMOVE(unlink)

int rename(const char *from, const char *to)
{
    if (due("remove", AT_FDCWD, from)) {
        act("removal");
    }
    return real_rename(from, to);
}

int renameat(int from_fd, const char *from, int to_fd, const char *to)
{
    if (due("remove", from_fd, from)) {
        act("removal");
    }
    return ((renameat_fn)dlsym(RTLD_NEXT, "renameat"))(from_fd, from, to_fd, to);
}

int renameat2(int from_fd, const char *from, int to_fd, const char *to, unsigned int flags)
{
    if (due("remove", from_fd, from)) {
        act("removal");
    }
    return ((renameat2_fn)dlsym(RTLD_NEXT, "renameat2"))(from_fd, from, to_fd, to, flags);
}

int statx(int fd, const char *path, int flags, unsigned int mask, struct statx *found)
{
    int result = ((statx_fn)dlsym(RTLD_NEXT, "statx"))(fd, path, flags, mask, found);
    const char *when = setting("KNIVES_RACE_AT");
    if (!fired && when != NULL && strncmp(when, "stat:", 5) == 0 && names_checked(fd, path) &&
        is_target()) {
        seen += 1;
        if (setting("KNIVES_RACE_TRACE") != NULL) {
            fprintf(stderr, "race fixture: statx %d of %s\n", seen, path);
        }
        if (seen == atoi(when + 5)) {
            act("stat");
        }
    }
    return result;
}
"#;

/// The C source of a launcher that runs its arguments as a program where
/// the kernel answers every `statx` that asks for a mount ID
/// (`STATX_MNT_ID`) with `ENOSYS`, and every other `statx` as before. It
/// checks both before it runs the program, says so on stderr, and exits 125
/// where the filter does not hold.
pub const NO_MOUNT_ID: &str = r#"
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/audit.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <stddef.h>
#include <stdio.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#if defined(__x86_64__)
#define ARCH AUDIT_ARCH_X86_64
#elif defined(__aarch64__)
#define ARCH AUDIT_ARCH_AARCH64
#else
#error "no seccomp architecture for this machine"
#endif

#define MOUNT_ID 0x00001000U

int main(int argc, char **argv)
{
    if (argc < 2) {
        fputs("usage: no_mount_id PROGRAM [ARGUMENT...]\n", stderr);
        return 125;
    }
    struct sock_filter filter[] = {
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, arch)),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, ARCH, 1, 0),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_statx, 0, 3),
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, args[3])),
        BPF_JUMP(BPF_JMP | BPF_JSET | BPF_K, MOUNT_ID, 0, 1),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | ENOSYS),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
    };
    struct sock_fprog program = {
        .len = (unsigned short)(sizeof filter / sizeof filter[0]),
        .filter = filter,
    };
    if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 ||
        prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &program) != 0) {
        perror("no_mount_id: seccomp");
        return 125;
    }
    struct statx found;
    errno = 0;
    if (syscall(__NR_statx, AT_FDCWD, "/", 0, MOUNT_ID, &found) != -1 || errno != ENOSYS) {
        fputs("no_mount_id: the mount ID query was not refused\n", stderr);
        return 125;
    }
    if (syscall(__NR_statx, AT_FDCWD, "/", 0, 0x7ffU, &found) != 0) {
        perror("no_mount_id: a plain statx was refused");
        return 125;
    }
    fputs("no_mount_id: statx refuses the mount ID query\n", stderr);
    execvp(argv[1], argv + 1);
    perror("no_mount_id: exec");
    return 127;
}
"#;

/// `source`, compiled by `cc` with `flags` into `output`.
fn compile(source: &str, file: &Path, output: &Path, flags: &[&str]) {
    std::fs::write(file, source).expect("write the fixture's source");
    let built = Command::new("cc")
        .args(["-Wall", "-Wextra", "-Werror", "-O2"])
        .args(flags)
        .arg("-o")
        .arg(output)
        .arg(file)
        .args(if flags.contains(&"-shared") {
            &["-ldl"][..]
        } else {
            &[][..]
        })
        .output()
        .expect("run cc");
    assert!(
        built.status.success(),
        "fixture: cc failed: {}",
        String::from_utf8_lossy(&built.stderr)
    );
}

/// [`RACE`], built in `scratch`.
pub fn race_fixture(scratch: &Path) -> PathBuf {
    let library = scratch.join("race.so");
    compile(
        RACE,
        &scratch.join("race.c"),
        &library,
        &["-shared", "-fPIC"],
    );
    library
}

/// [`NO_MOUNT_ID`], built in `scratch`.
pub fn no_mount_id_launcher(scratch: &Path) -> PathBuf {
    let launcher = scratch.join("no_mount_id");
    compile(NO_MOUNT_ID, &scratch.join("no_mount_id.c"), &launcher, &[]);
    launcher
}

/// Where the race fixture acts, and what it does there: each pair is a
/// variable of [`RACE`] without its `KNIVES_RACE_` prefix, and its value.
pub fn with_race(command: &mut Command, library: &Path, settings: &[(&str, &Path)]) {
    command.env("LD_PRELOAD", library);
    for (name, value) in settings {
        command.env(format!("KNIVES_RACE_{name}"), value);
    }
}
