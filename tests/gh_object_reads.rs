#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

//! `gh api` reads of a Git object named by its full SHA, through `knives gh`.
//!
//! knives routes such a read by the path's owner alone: it asks the profile's
//! credential helper for a token for that owner and gets a password back
//! (`owner_from_api_args`, `resolve_from_inputs` and `mint_token` in
//! `src/commands/gh.rs`). Nothing it holds names the repository or says that
//! the token can still read it. An App installation can lose one private
//! repository of an owner while the same token and profile still read another,
//! and GitHub alone answers which. So each read here reaches GitHub with the
//! token routed for that call, and its caller gets GitHub's answer to that
//! request, as gh relays it.
//!
//! The fake gh is gh and GitHub together ([`FAKE_GH`]): it logs each request
//! and keeps each answer it printed, so a test compares what the caller got
//! with what GitHub said.

#[path = "common/isolation.rs"]
mod isolation;

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// gh and GitHub's REST API for `gh api` reads, in one script. The state is in
/// `$FAKE_GITHUB`: `grants/<token>` lists the repositories a token may read,
/// one `owner/name` a line, and `objects/<owner>/<name>/<path>` is an object's
/// JSON answer, with `.raw` beside it for the raw media type, `.jq` for what an
/// output filter prints and `.next` for a second page. `outage` makes the next
/// request fail with 502. Each run keeps what it printed in `answers/<run>/`:
/// the response `head`, the `rest` of its stdout, its `stderr` and its `exit`.
/// Each request is one line of `requests`: token, path, media type, status.
const FAKE_GH: &str = r#"#!/bin/sh
set -u
state=$FAKE_GITHUB
run=$(($(cat "$state/runs") + 1))
echo "$run" >"$state/runs"
answer=$state/answers/$run
mkdir -p "$answer"
: >"$answer/head"
: >"$answer/rest"
: >"$answer/stderr"
[ "${1-}" = api ] || { echo "fake gh: not a gh api call: $*" >&2; exit 64; }
shift
include='' accept='' jq='' paginate='' endpoint=''
while [ $# -gt 0 ]; do
    case $1 in
    -i | --include) include=1 ;;
    -H | --header)
        shift
        case $1 in [Aa]ccept:*) accept=${1#*:} ;; esac
        ;;
    -q | --jq)
        shift
        jq=$1
        ;;
    --paginate) paginate=1 ;;
    --silent) ;;
    -*) echo "fake gh: unknown flag $1" >&2; exit 64 ;;
    *) endpoint=$1 ;;
    esac
    shift
done
path=${endpoint#repos/}
owner=${path%%/*}
path=${path#*/}
repository=$owner/${path%%/*}
object=${path#*/}
case $accept in
*raw*) file=$state/objects/$repository/$object.raw type=application/vnd.github.raw ;;
*) file=$state/objects/$repository/$object type='application/json; charset=utf-8' ;;
esac
failed=''
respond() {
    number=$(($(wc -l <"$state/requests") + 1))
    token=${GH_TOKEN-}
    if [ -z "$token" ] || [ ! -f "$state/grants/$token" ]; then
        status=401 reason=Unauthorized message='Bad credentials'
    elif ! grep -qxF "$repository" "$state/grants/$token"; then
        status=404 reason='Not Found' message='Not Found'
    elif [ -f "$state/outage" ]; then
        rm "$state/outage"
        status=502 reason='Bad Gateway' message='Server Error'
    elif [ -f "$1" ]; then
        status=200 reason=OK message=''
    else
        status=404 reason='Not Found' message='Not Found'
    fi
    printf '%s\t%s\t%s\t%s\n' "$token" "$endpoint" "${accept:-json}" "$status" >>"$state/requests"
    if [ -n "$include" ]; then
        printf 'HTTP/2.0 %s %s\r\nContent-Type: %s\r\nX-Github-Request-Id: REQ-%s\r\nX-Ratelimit-Remaining: %s\r\nX-Ratelimit-Resource: core\r\n\r\n' \
            "$status" "$reason" "$type" "$number" $((5000 - number)) | tee -a "$answer/head"
    fi
    if [ -n "$message" ]; then
        printf '{"message":"%s","documentation_url":"https://docs.github.com/rest","status":"%s"}' \
            "$message" "$status" | tee -a "$answer/rest"
        printf 'gh: %s (HTTP %s)\n' "$message" "$status" | tee -a "$answer/stderr" >&2
        failed=1
    elif [ -n "$jq" ]; then
        tee -a "$answer/rest" <"$1.jq"
    else
        tee -a "$answer/rest" <"$1"
    fi
}
respond "$file"
if [ -n "$paginate" ] && [ -z "$failed" ] && [ -f "$file.next" ]; then
    respond "$file.next"
fi
code=0
[ -z "$failed" ] || code=1
echo "$code" >"$answer/exit"
exit "$code"
"#;

/// A credential helper that answers `gh-app-token <profile> get` with the
/// token `$FAKE_GITHUB/mint/<profile>` holds, and logs the profile and the
/// request's path, one line a call, in `$FAKE_GITHUB/mints`.
const FAKE_HELPER: &str = r#"#!/bin/sh
path=$(sed -n 's/^path=//p')
printf '%s\t%s\n' "$1" "$path" >>"$FAKE_GITHUB/mints"
printf 'username=x-access-token\npassword=%s\n' "$(cat "$FAKE_GITHUB/mint/$1")"
"#;

const PRIVATE: &str = "acme/private";
const SIBLING: &str = "acme/sibling";
const BLOB: &str = "3b18e512dba79e4c8300dd08aeb37f8e728b8dad";
const TREE: &str = "1fc2d5b0c8f6c08ce0bb67b2a0a2d1d26f0d9d79";
const COMMIT: &str = "9fceb02d0ae598e95dc970b74767f19372d61af8";
const AGENT_TOKEN: &str = "ghs_agent_installation_token";

fn blob(repository: &str) -> String {
    format!("repos/{repository}/git/blobs/{BLOB}")
}

fn blob_body(repository: &str) -> String {
    format!(
        r#"{{"sha":"{BLOB}","node_id":"B_kwDOAAAB","size":12,"url":"https://api.github.com/repos/{repository}/git/blobs/{BLOB}","content":"aGVsbG8gd29ybGQK\n","encoding":"base64"}}"#
    )
}

fn tree(repository: &str) -> String {
    format!("repos/{repository}/git/trees/{TREE}")
}

fn tree_body(repository: &str, path: &str) -> String {
    format!(
        r#"{{"sha":"{TREE}","url":"https://api.github.com/repos/{repository}/git/trees/{TREE}","tree":[{{"path":"{path}","mode":"100644","type":"blob","sha":"{BLOB}","size":12}}],"truncated":false}}"#
    )
}

fn commit_body(verified: bool, reason: &str) -> String {
    format!(
        r#"{{"sha":"{COMMIT}","message":"one change","tree":{{"sha":"{TREE}"}},"verification":{{"verified":{verified},"reason":"{reason}","signature":null,"payload":null}}}}"#
    )
}

/// Who makes a call.
#[derive(Debug, Clone, Copy)]
enum Caller<'a> {
    /// An agent session, whose token knives routes through the helper.
    Agent,
    /// An agent session with a token of its own in `GH_TOKEN`.
    AgentWithToken(&'a str),
    /// A person's shell: no agent marker, so no receipt.
    Person,
}

/// One request the fake GitHub answered.
#[derive(Debug, PartialEq, Eq)]
struct Request {
    token: String,
    path: String,
    media_type: String,
    status: u16,
}

fn request(token: &str, path: &str, status: u16) -> Request {
    Request {
        token: token.to_owned(),
        path: path.to_owned(),
        media_type: "json".to_owned(),
        status,
    }
}

/// What one `knives gh` call gave its caller, and the fake gh's runs during it.
#[derive(Debug)]
struct Read {
    output: Output,
    runs: Vec<usize>,
    /// The caller asked for the response head.
    include: bool,
}

/// The fake GitHub, the helper and a home for knives, in one scratch directory.
struct Github {
    dir: tempfile::TempDir,
}

impl Github {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("scratch");
        let root = dir.path();
        for sub in [
            "gh",
            "bin",
            "github/grants",
            "github/mint",
            "github/answers",
        ] {
            fs::create_dir_all(root.join(sub)).expect("make fake directory");
        }
        write_executable(&root.join("gh/gh"), FAKE_GH);
        write_executable(&root.join("bin/gh-app-token"), FAKE_HELPER);
        let github = Self { dir };
        for (file, text) in [("runs", "0\n"), ("requests", ""), ("mints", "")] {
            fs::write(github.state().join(file), text).expect("write fake state");
        }
        github.route_profile("agent");
        github
    }

    fn state(&self) -> PathBuf {
        self.dir.path().join("github")
    }

    /// git's credential helper for `github.com` becomes `gh-app-token <profile>`.
    fn route_profile(&self, profile: &str) {
        let host = concat!("github", ".com");
        fs::write(
            self.dir.path().join("gitconfig"),
            format!("[credential \"https://{host}/\"]\n\thelper = !gh-app-token {profile}\n"),
        )
        .expect("write gitconfig");
    }

    /// The helper answers `profile` with `token` from now on.
    fn mint(&self, profile: &str, token: &str) {
        fs::write(self.state().join("mint").join(profile), token).expect("write mint");
    }

    /// `token` reads exactly `repositories` from now on.
    fn grant(&self, token: &str, repositories: &[&str]) {
        let mut lines = repositories.join("\n");
        lines.push('\n');
        fs::write(self.state().join("grants").join(token), lines).expect("write grant");
    }

    fn object(&self, repository: &str, path: &str, body: &str) {
        let file = self.state().join("objects").join(repository).join(path);
        fs::create_dir_all(file.parent().expect("object directory")).expect("make object dir");
        fs::write(file, body).expect("write object");
    }

    /// GitHub answers the next request with 502.
    fn outage(&self) {
        fs::write(self.state().join("outage"), "").expect("write outage");
    }

    fn read(&self, caller: Caller<'_>, args: &[&str]) -> Read {
        let root = self.dir.path();
        let before = self.runs();
        let mut command = Command::new(env!("CARGO_BIN_EXE_knives"));
        command
            .args(["gh", "--"])
            .args(args)
            .current_dir(root)
            .env("HOME", root)
            .env("KNIVES_CONFIG_HOME", root)
            .env("XDG_CONFIG_HOME", root.join(".config"))
            .env("GIT_CONFIG_GLOBAL", root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("KNIVES_GH_SHIM_DEPTH", "1")
            .env("KNIVES_REAL_GH", root.join("gh/gh"))
            .env("KNIVES_GH_CALL_LOG_DIR", root.join("receipts"))
            .env("FAKE_GITHUB", self.state())
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    root.join("bin").display(),
                    std::env::var("PATH").expect("PATH")
                ),
            );
        match caller {
            Caller::Agent => {
                command.env("OMP_SESSION_ID", "01234567-89ab-cdef-0123-456789abcdef");
            }
            Caller::AgentWithToken(token) => {
                command
                    .env("OMP_SESSION_ID", "01234567-89ab-cdef-0123-456789abcdef")
                    .env("GH_TOKEN", token);
            }
            Caller::Person => {}
        }
        let output = command.output().expect("run knives gh");
        Read {
            output,
            runs: (before + 1..=self.runs()).collect(),
            include: args.iter().any(|arg| matches!(*arg, "-i" | "--include")),
        }
    }

    fn runs(&self) -> usize {
        fs::read_to_string(self.state().join("runs"))
            .expect("read runs")
            .trim()
            .parse()
            .expect("a run count")
    }

    fn requests(&self) -> Vec<Request> {
        fs::read_to_string(self.state().join("requests"))
            .expect("read requests")
            .lines()
            .map(|line| {
                let fields: Vec<&str> = line.split('\t').collect();
                assert_eq!(fields.len(), 4, "request line {line:?}");
                Request {
                    token: fields[0].to_owned(),
                    path: fields[1].to_owned(),
                    media_type: fields[2].trim().to_owned(),
                    status: fields[3].parse().expect("a status"),
                }
            })
            .collect()
    }

    /// Each helper call, as `<profile>\t<path of the request>`.
    fn mints(&self) -> Vec<String> {
        fs::read_to_string(self.state().join("mints"))
            .expect("read mints")
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Every receipt knives wrote, in the order it wrote them.
    fn receipts(&self) -> Vec<serde_json::Value> {
        let Ok(days) = fs::read_dir(self.dir.path().join("receipts")) else {
            return Vec::new();
        };
        let mut days: Vec<PathBuf> = days.map(|day| day.expect("day").path()).collect();
        days.sort();
        let mut receipts = Vec::new();
        for day in days {
            for file in fs::read_dir(&day).expect("read day") {
                let text = fs::read_to_string(file.expect("file").path()).expect("read receipts");
                receipts.extend(
                    text.lines()
                        .map(|line| serde_json::from_str(line).expect("a JSON line")),
                );
            }
        }
        receipts
    }

    /// Asserts that `read` ran gh once and that its caller got that run's
    /// answer as gh printed it: the exit code, stderr, and stdout, with the
    /// response head only when the caller asked for it.
    fn assert_live(&self, read: &Read) {
        assert_eq!(read.runs.len(), 1, "gh runs for one read: {read:?}");
        let answer = self.state().join("answers").join(read.runs[0].to_string());
        let part = |name: &str| fs::read(answer.join(name)).expect("read answer part");
        let mut stdout = if read.include {
            part("head")
        } else {
            Vec::new()
        };
        stdout.extend(part("rest"));
        let code: i32 = String::from_utf8(part("exit"))
            .expect("exit text")
            .trim()
            .parse()
            .expect("an exit code");
        assert_eq!(read.output.status.code(), Some(code), "{read:?}");
        assert!(
            read.output.stdout == stdout,
            "stdout {:?}, GitHub's answer {:?}",
            String::from_utf8_lossy(&read.output.stdout),
            String::from_utf8_lossy(&stdout)
        );
        assert!(
            read.output.stderr == part("stderr"),
            "stderr {:?}, gh's {:?}",
            String::from_utf8_lossy(&read.output.stderr),
            String::from_utf8_lossy(&part("stderr"))
        );
    }
}

fn write_executable(path: &Path, text: &str) {
    fs::write(path, text).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod script");
}

/// A fake GitHub where the agent profile's token reads both repositories,
/// each with the blob and the tree.
fn both_repositories() -> Github {
    let github = Github::new();
    github.mint("agent", AGENT_TOKEN);
    github.grant(AGENT_TOKEN, &[PRIVATE, SIBLING]);
    for repository in [PRIVATE, SIBLING] {
        github.object(
            repository,
            &format!("git/blobs/{BLOB}"),
            &blob_body(repository),
        );
        github.object(
            repository,
            &format!("git/trees/{TREE}"),
            &tree_body(repository, "README"),
        );
    }
    github
}

#[test]
fn a_repository_the_installation_loses_is_read_from_github_and_refused_while_its_sibling_reads() {
    // Given: an agent session whose one token and profile read two private
    // repositories of one owner, and which has read the same blob from each.
    let github = both_repositories();
    let first = github.read(Caller::Agent, &["api", &blob(PRIVATE)]);
    let sibling = github.read(Caller::Agent, &["api", &blob(SIBLING)]);

    // When: the installation loses the first repository, the token and the
    // profile unchanged, and the session reads the blob from both again.
    github.grant(AGENT_TOKEN, &[SIBLING]);
    let again = github.read(Caller::Agent, &["api", &blob(PRIVATE)]);
    let sibling_again = github.read(Caller::Agent, &["api", &blob(SIBLING)]);

    // Then: each read was a request of its own with that token, and the caller
    // got GitHub's answer to it: the refusal for the repository the token no
    // longer reads, the blob from the one it still reads.
    assert_eq!(
        github.requests(),
        vec![
            request(AGENT_TOKEN, &blob(PRIVATE), 200),
            request(AGENT_TOKEN, &blob(SIBLING), 200),
            request(AGENT_TOKEN, &blob(PRIVATE), 404),
            request(AGENT_TOKEN, &blob(SIBLING), 200),
        ]
    );
    for read in [&first, &sibling, &again, &sibling_again] {
        github.assert_live(read);
    }
    assert_eq!(first.output.stdout, blob_body(PRIVATE).as_bytes());
    assert_eq!(again.output.status.code(), Some(1));
    assert_eq!(again.output.stderr, b"gh: Not Found (HTTP 404)\n");
    assert_eq!(sibling_again.output.stdout, blob_body(SIBLING).as_bytes());

    // And: knives asked the helper the same thing for both repositories,
    // naming the owner alone, and recorded the same profile, owner and token
    // kind for the refused read as for the others.
    let mints = github.mints();
    assert_eq!(mints.len(), 4, "{mints:?}");
    assert!(mints.iter().all(|mint| mint == &mints[0]), "{mints:?}");
    assert!(
        mints[0].starts_with("agent\tacme/")
            && !mints[0].contains("private")
            && !mints[0].contains("sibling"),
        "{mints:?}"
    );
    let receipts = github.receipts();
    assert_eq!(receipts.len(), 4, "{receipts:?}");
    for receipt in &receipts {
        assert_eq!(receipt["profile"], "agent", "{receipt}");
        assert_eq!(receipt["owner"], "acme", "{receipt}");
        assert_eq!(receipt["token"], "installation", "{receipt}");
        assert_eq!(receipt["method"], "GET", "{receipt}");
    }
    assert_eq!(receipts[2]["path"], blob(PRIVATE));
    assert_eq!(receipts[2]["exit_code"], 1);
    assert_eq!(receipts[2]["http_status"], 404);
}

#[test]
fn a_read_after_the_routed_token_changes_goes_to_github_with_the_new_token() {
    // Given: an agent session that has read a blob with its profile's token.
    let github = both_repositories();
    let first = github.read(Caller::Agent, &["api", &blob(PRIVATE)]);

    // When: the helper answers the same profile with a token that reads only
    // the sibling, and then the owner routes to another profile, whose token
    // reads the repository; the session reads the same blob after each.
    github.mint("agent", "ghs_narrower_token");
    github.grant("ghs_narrower_token", &[SIBLING]);
    let narrowed = github.read(Caller::Agent, &["api", &blob(PRIVATE)]);
    github.route_profile("review");
    github.mint("review", "ghs_review_token");
    github.grant("ghs_review_token", &[PRIVATE]);
    let reviewed = github.read(Caller::Agent, &["api", &blob(PRIVATE)]);

    // Then: each read went to GitHub with the token routed for it, and got
    // GitHub's answer for that token.
    assert_eq!(
        github.requests(),
        vec![
            request(AGENT_TOKEN, &blob(PRIVATE), 200),
            request("ghs_narrower_token", &blob(PRIVATE), 404),
            request("ghs_review_token", &blob(PRIVATE), 200),
        ]
    );
    for read in [&first, &narrowed, &reviewed] {
        github.assert_live(read);
    }
    assert_eq!(narrowed.output.status.code(), Some(1));
    assert_eq!(reviewed.output.stdout, blob_body(PRIVATE).as_bytes());
    let profiles: Vec<_> = github
        .receipts()
        .iter()
        .map(|receipt| receipt["profile"].clone())
        .collect();
    assert_eq!(profiles, ["agent", "agent", "review"]);
}

#[test]
fn a_callers_own_token_carries_each_read_and_no_helper_is_asked() {
    // Given: two tokens of the caller's own, one that reads the repository
    // and one that reads only its sibling.
    let github = both_repositories();
    github.grant("caller_token_one", &[PRIVATE]);
    github.grant("caller_token_two", &[SIBLING]);

    // When: an agent session reads the same blob with each in turn.
    let first = github.read(
        Caller::AgentWithToken("caller_token_one"),
        &["api", &blob(PRIVATE)],
    );
    let second = github.read(
        Caller::AgentWithToken("caller_token_two"),
        &["api", &blob(PRIVATE)],
    );

    // Then: each read went to GitHub with the caller's token of the moment,
    // the helper was never asked, and each receipt names an inherited token.
    assert_eq!(
        github.requests(),
        vec![
            request("caller_token_one", &blob(PRIVATE), 200),
            request("caller_token_two", &blob(PRIVATE), 404),
        ]
    );
    github.assert_live(&first);
    github.assert_live(&second);
    assert_eq!(second.output.status.code(), Some(1));
    assert_eq!(github.mints(), Vec::<String>::new());
    let receipts = github.receipts();
    assert_eq!(receipts.len(), 2, "{receipts:?}");
    for receipt in &receipts {
        assert_eq!(receipt["token"], "inherited", "{receipt}");
    }
}

#[test]
fn a_repeated_object_read_gives_the_same_bytes_as_a_read_from_a_fresh_home() {
    for caller in [Caller::Agent, Caller::Person] {
        for (path, body) in [
            (blob(PRIVATE), blob_body(PRIVATE)),
            (tree(PRIVATE), tree_body(PRIVATE, "README")),
        ] {
            // Given: a caller that has read an object by its full SHA.
            let github = both_repositories();
            let first = github.read(caller, &["api", &path]);

            // When: it reads the object again, and a caller with a home of
            // its own reads it for the first time.
            let second = github.read(caller, &["api", &path]);
            let fresh = both_repositories().read(caller, &["api", &path]);

            // Then: the second read gave exactly what the fresh one gave:
            // GitHub's body, no response head, nothing on stderr, exit 0.
            github.assert_live(&first);
            for read in [&second, &fresh] {
                assert_eq!(read.output.status.code(), Some(0), "{caller:?} {read:?}");
                assert!(
                    read.output.stdout == body.as_bytes(),
                    "{caller:?} {path}: {:?}",
                    String::from_utf8_lossy(&read.output.stdout)
                );
                assert_eq!(read.output.stderr, b"", "{caller:?} {read:?}");
            }
            assert_eq!(second.output, fresh.output, "{caller:?} {path}");
        }
    }
}

#[test]
fn a_read_that_asks_for_the_response_head_gets_the_head_of_its_own_request() {
    for caller in [Caller::Agent, Caller::Person] {
        for include in ["-i", "--include"] {
            // Given: a caller that has read a blob with its response head.
            let github = both_repositories();
            let first = github.read(caller, &["api", include, &blob(PRIVATE)]);

            // When: it reads the blob with its head again.
            let second = github.read(caller, &["api", include, &blob(PRIVATE)]);

            // Then: each read shows the head GitHub sent with that read's answer.
            github.assert_live(&first);
            github.assert_live(&second);
            let text = |read: &Read| String::from_utf8_lossy(&read.output.stdout).into_owned();
            assert!(
                text(&first).contains("X-Github-Request-Id: REQ-1\r\n"),
                "{caller:?} {include}"
            );
            assert!(
                text(&second).contains("X-Github-Request-Id: REQ-2\r\n"),
                "{caller:?} {include}"
            );
        }
    }
}

#[test]
fn a_read_in_another_media_type_gets_that_representation_each_time() {
    let accept = "Accept: application/vnd.github.raw";
    for caller in [Caller::Agent, Caller::Person] {
        // Given: a caller that has read a blob as JSON.
        let github = both_repositories();
        github.object(PRIVATE, &format!("git/blobs/{BLOB}.raw"), "hello world\n");
        let json = github.read(caller, &["api", &blob(PRIVATE)]);

        // When: it reads the same blob in the raw media type, twice.
        let raw = github.read(caller, &["api", "-H", accept, &blob(PRIVATE)]);
        let raw_again = github.read(caller, &["api", "-H", accept, &blob(PRIVATE)]);

        // Then: each raw read asked GitHub for the raw type and got its bytes.
        for read in [&json, &raw, &raw_again] {
            github.assert_live(read);
        }
        assert_eq!(raw.output.stdout, b"hello world\n", "{caller:?}");
        assert_eq!(raw_again.output.stdout, b"hello world\n", "{caller:?}");
        let media_types: Vec<_> = github
            .requests()
            .into_iter()
            .map(|request| request.media_type)
            .collect();
        assert_eq!(
            media_types,
            [
                "json",
                "application/vnd.github.raw",
                "application/vnd.github.raw"
            ]
        );
    }
}

#[test]
fn a_commit_read_at_the_same_sha_shows_the_verification_github_gives_at_that_read() {
    for caller in [Caller::Agent, Caller::Person] {
        for object in [format!("git/commits/{COMMIT}"), format!("commits/{COMMIT}")] {
            // Given: a caller that has read a commit GitHub had not verified.
            let github = both_repositories();
            let path = format!("repos/{PRIVATE}/{object}");
            github.object(PRIVATE, &object, &commit_body(false, "unsigned"));
            let first = github.read(caller, &["api", &path]);

            // When: GitHub's verification of the same commit changes, and the
            // caller reads it again.
            github.object(PRIVATE, &object, &commit_body(true, "valid"));
            let second = github.read(caller, &["api", &path]);

            // Then: the second read shows the verification GitHub gave then.
            github.assert_live(&first);
            github.assert_live(&second);
            assert_eq!(
                first.output.stdout,
                commit_body(false, "unsigned").as_bytes(),
                "{caller:?} {object}"
            );
            assert_eq!(
                second.output.stdout,
                commit_body(true, "valid").as_bytes(),
                "{caller:?} {object}"
            );
        }
    }
}

#[test]
fn filtered_paginated_and_failed_reads_each_get_their_own_answer_from_github() {
    for caller in [Caller::Agent, Caller::Person] {
        // Given: a tree with an output filter's answer and a second page.
        let github = both_repositories();
        let tree_file = format!("git/trees/{TREE}");
        github.object(PRIVATE, &format!("{tree_file}.jq"), "README\n");
        github.object(
            PRIVATE,
            &format!("{tree_file}.next"),
            &tree_body(PRIVATE, "LICENSE"),
        );

        // When: the caller reads it through a filter, loses the repository and
        // reads it so again; reads both pages twice; and reads the blob once
        // while GitHub fails and once after.
        let filtered = github.read(caller, &["api", "--jq", ".tree[].path", &tree(PRIVATE)]);
        github.grant(AGENT_TOKEN, &[SIBLING]);
        let refused = github.read(caller, &["api", "--jq", ".tree[].path", &tree(PRIVATE)]);
        github.grant(AGENT_TOKEN, &[PRIVATE, SIBLING]);
        let pages = github.read(caller, &["api", "--paginate", &tree(PRIVATE)]);
        let pages_again = github.read(caller, &["api", "--paginate", &tree(PRIVATE)]);
        github.outage();
        let failed = github.read(caller, &["api", &blob(PRIVATE)]);
        let recovered = github.read(caller, &["api", &blob(PRIVATE)]);

        // Then: each read got GitHub's answer to its own requests.
        for read in [
            &filtered,
            &refused,
            &pages,
            &pages_again,
            &failed,
            &recovered,
        ] {
            github.assert_live(read);
        }
        assert_eq!(filtered.output.stdout, b"README\n", "{caller:?}");
        assert_eq!(refused.output.status.code(), Some(1), "{caller:?}");
        let both_pages = format!(
            "{}{}",
            tree_body(PRIVATE, "README"),
            tree_body(PRIVATE, "LICENSE")
        );
        assert_eq!(
            pages_again.output.stdout,
            both_pages.as_bytes(),
            "{caller:?}"
        );
        assert_eq!(failed.output.status.code(), Some(1), "{caller:?}");
        assert_eq!(
            recovered.output.stdout,
            blob_body(PRIVATE).as_bytes(),
            "{caller:?}"
        );
        let statuses: Vec<u16> = github
            .requests()
            .iter()
            .map(|request| request.status)
            .collect();
        assert_eq!(
            statuses,
            [200, 404, 200, 200, 200, 200, 502, 200],
            "{caller:?}"
        );
    }
}

#[test]
fn each_read_is_one_gh_run_and_one_request_and_an_agents_read_one_receipt() {
    for (caller, receipts) in [(Caller::Agent, 3), (Caller::Person, 0)] {
        // Given: a caller whose token reads the repository.
        let github = both_repositories();

        // When: it reads the same blob three times.
        let reads: Vec<Read> = (0..3)
            .map(|_| github.read(caller, &["api", &blob(PRIVATE)]))
            .collect();

        // Then: each read ran gh once, GitHub answered three requests, and an
        // agent session has a receipt for each.
        for read in &reads {
            github.assert_live(read);
        }
        assert_eq!(github.runs(), 3, "{caller:?}");
        assert_eq!(
            github.requests(),
            (0..3)
                .map(|_| request(AGENT_TOKEN, &blob(PRIVATE), 200))
                .collect::<Vec<_>>(),
            "{caller:?}"
        );
        assert_eq!(github.receipts().len(), receipts, "{caller:?}");
    }
}
