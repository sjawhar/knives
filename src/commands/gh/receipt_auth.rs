//! Credential attribution uses the host gh acts on and the names of set variables.

use std::borrow::Cow;
use std::io::{BufRead as _, BufReader};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use super::{API_VALUE_FLAGS, DEFAULT_HOST, Named};

#[derive(Debug, Clone, Copy)]
pub(super) enum Auth {
    Environment(&'static str),
    Config {
        enterprise: bool,
    },
    /// An Authorization header or a URL user of the caller's, after which gh
    /// adds no token; `credentials` says whether it holds one.
    RequestHeader {
        credentials: bool,
    },
}

impl Auth {
    pub(super) fn for_args(args: &[String], cwd: Option<&Path>) -> Self {
        if let Some(endpoint) = super::api_endpoint(args) {
            let header = api_options(args).1.or_else(|| {
                // Go's client sends a URL's user as Basic credentials.
                url_authority(endpoint)
                    .and_then(|authority| authority.rsplit_once('@'))
                    .map(|(user, _)| user.chars().any(|c| c != ':'))
            });
            if let Some(credentials) = header {
                return Self::RequestHeader { credentials };
            }
        }
        Self::for_host(&host(args, cwd))
    }

    pub(super) fn for_host(host: &str) -> Self {
        let enterprise = enterprise(host);
        let variables = if enterprise {
            ["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"]
        } else {
            ["GH_TOKEN", "GITHUB_TOKEN"]
        };
        variables
            .into_iter()
            .find(|name| env(name).is_some())
            .map_or(Self::Config { enterprise }, Self::Environment)
    }

    /// Whether gh reads `GH_TOKEN` for the call: it sends no header of the
    /// caller's, and its host is outside the enterprise family.
    pub(super) fn reads_gh_token(self) -> bool {
        matches!(
            self,
            Self::Environment("GH_TOKEN" | "GITHUB_TOKEN") | Self::Config { enterprise: false }
        )
    }

    /// Whether the call carries a token of the caller's: a variable gh reads
    /// for its host that holds more than whitespace, or an `Authorization`
    /// header or URL user of its own that holds a credential, not a scheme
    /// alone or an empty user. gh reads the first non-empty variable, so a
    /// blank `GH_TOKEN` hides `GITHUB_TOKEN` and sends a blank token.
    pub(super) fn carries_caller_token(self) -> bool {
        match self {
            Self::Environment(name) => {
                env(name).is_some_and(|value| !value.to_string_lossy().trim().is_empty())
            }
            Self::Config { .. } => false,
            Self::RequestHeader { credentials } => credentials,
        }
    }

    /// Whether the call carries a token of the caller's that gh 2.98 or gh
    /// 2.106 sends ([`Self::carries_caller_token`]). They differ on a host
    /// with a port (a full URL endpoint's, `--hostname`'s or `GH_HOST`'s):
    /// gh 2.98 picks the token by the host as written (`api/http_client.go`
    /// `getHost`), which knives reads as another host ([`is_hostname`]), and
    /// gh 2.106 by the host with its port dropped (`getHostname`, Go's
    /// `URL.Hostname`), so `https://api.github.com:443/…` gets the caller's
    /// `GH_TOKEN` from gh 2.106 and `GH_ENTERPRISE_TOKEN` from gh 2.98.
    /// knives mints no token for such a host either way
    /// ([`Self::reads_gh_token`]).
    pub(super) fn caller_token_carried(args: &[String], cwd: Option<&Path>) -> bool {
        let auth = Self::for_args(args, cwd);
        auth.carries_caller_token()
            || (!matches!(auth, Self::RequestHeader { .. })
                && without_port(&host(args, cwd))
                    .is_some_and(|host| Self::for_host(host).carries_caller_token()))
    }

    pub(super) const fn source(self) -> &'static str {
        match self {
            Self::Environment(name) => name,
            Self::Config { .. } => "gh_config",
            Self::RequestHeader { .. } => "authorization_header",
        }
    }
}

/// The host gh 2.98 acts on for this call: a full URL endpoint's host as
/// written, `--hostname`, a search's `GH_HOST` or default host (a `-R`
/// filter only narrows the search), a fork's source repository's host, a
/// selector URL's or repository's host, `GH_HOST`, then the checkout's or
/// gh's configured host.
fn host(args: &[String], cwd: Option<&Path>) -> String {
    if let Some(endpoint) = super::api_endpoint(args) {
        return url_host(endpoint)
            .or_else(|| api_options(args).0)
            .map_or_else(default_host, str::to_owned);
    }
    if args.first().map(String::as_str) == Some("search") {
        return default_host();
    }
    if let Some(source) = super::fork_source(args) {
        return repository_host(source).unwrap_or_else(default_host);
    }
    if let Some((selector, kinds)) = super::selector_url(args)
        && let Some((host, _, _)) = super::selector_repository(selector, kinds)
    {
        return host;
    }
    if let Some(Named::Target(spec)) = super::named_repository(args) {
        return repository_host(&spec).unwrap_or_else(default_host);
    }
    if let Some(host) = env("GH_HOST") {
        return host.to_string_lossy().into_owned();
    }
    let known = configured_hosts();
    if known.iter().any(|host| enterprise(host))
        && let Some(host) = checkout_host(&known, cwd)
    {
        return host;
    }
    sole_host(&known).to_owned()
}

/// Whether gh sends this call to `github.com` as it normalizes a host
/// (`internal/ghinstance/host.go`): `github.com` or a subdomain of it, in
/// any case, written as a hostname ([`is_hostname`]). That is the one host
/// an App token of knives' is for.
pub(super) fn on_github(args: &[String], cwd: Option<&Path>) -> bool {
    let host = host(args, cwd).to_ascii_lowercase();
    is_hostname(&host)
        && (host == DEFAULT_HOST
            || host
                .strip_suffix(DEFAULT_HOST)
                .is_some_and(|label| label.ends_with('.')))
}

/// Whether knives reads `host` as a host name: letters, digits, `.` and `-`
/// alone, with no port. Only such a host counts as `github.com` or as one
/// gh sends `GH_TOKEN` to. gh takes any text as `--hostname` or `GH_HOST`
/// and forms a URL of it whose host can end before a `?`, `/`, `#` or `@`
/// in that text: `--hostname 'acme.ghe.com?x=.github.com'` sends the
/// request, and `GH_TOKEN`, to api.acme.ghe.com. A full URL endpoint's host
/// with a port counts as another host too (see
/// [`Auth::caller_token_carried`] for the token gh 2.106 sends there).
fn is_hostname(host: &str) -> bool {
    !host.is_empty()
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
}

/// `host` with its port dropped, as Go's `URL.Hostname` drops it (a last
/// `:` followed by digits alone, or by nothing), when it has one.
fn without_port(host: &str) -> Option<&str> {
    let (name, port) = host.rsplit_once(':')?;
    port.bytes().all(|byte| byte.is_ascii_digit()).then_some(name)
}

/// Whether gh 2.98 sends this call over plain http: it reaches
/// `github.localhost`'s API at `http://api.github.localhost/`
/// (`internal/ghinstance/host.go`), and normalizes a subdomain of it to it,
/// and no full URL endpoint names the scheme instead.
pub(super) fn plain_http(args: &[String], cwd: Option<&Path>) -> bool {
    !super::api_endpoint(args).is_some_and(|endpoint| endpoint.contains("://"))
        && super::text_names_github_localhost(&host(args, cwd))
}

/// Whether gh's hosts.yml or a git remote of the checkout `cwd` is in names
/// a host of the `github.localhost` family, anywhere in its text, which
/// gh may pick for a call ([`checkout_host`], `gh auth status` for every
/// configured host) and reach over plain http.
pub(super) fn config_names_github_localhost(cwd: Option<&Path>) -> bool {
    let mut text = String::new();
    if let Some(file) = hosts_file() {
        let _ = std::io::Read::read_to_string(
            &mut std::io::Read::take(file, HOSTS_FILE_MAX),
            &mut text,
        );
    }
    if super::text_names_github_localhost(&text) {
        return true;
    }
    let cwd = match cwd {
        Some(cwd) => Cow::Borrowed(cwd),
        None => match std::env::current_dir() {
            Ok(cwd) => Cow::Owned(cwd),
            Err(_) => return false,
        },
    };
    crate::bind::checkout_root(&cwd)
        .and_then(|root| crate::bind::remotes(&root).ok())
        .is_some_and(|remotes| {
            remotes
                .values()
                .any(|url| super::text_names_github_localhost(url))
        })
}

/// The most of gh's hosts.yml knives reads.
const HOSTS_FILE_MAX: u64 = 1 << 20;

/// gh normalizes the API subdomains before choosing the environment family.
/// A host outside it (`github.com`, `*.github.com`, `github.localhost`,
/// `*.github.localhost`, `*.ghe.com`) gets `GH_TOKEN`. knives counts a host
/// there only when it is a host name ([`is_hostname`]): any other text, a
/// port included, is read as an enterprise host, which gets no `GH_TOKEN`
/// and no App token.
fn enterprise(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    if !is_hostname(&host) {
        return true;
    }
    !matches!(host.as_str(), DEFAULT_HOST | "github.localhost")
        && !host.ends_with(".github.com")
        && !host.ends_with(".github.localhost")
        && !host.ends_with(".ghe.com")
}

fn env(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).filter(|value| !value.is_empty())
}

fn default_host() -> String {
    env("GH_HOST").map_or_else(
        || sole_host(&configured_hosts()).to_owned(),
        |host| host.to_string_lossy().into_owned(),
    )
}

fn sole_host(hosts: &[String]) -> &str {
    match hosts {
        [host] => host,
        _ => DEFAULT_HOST,
    }
}

/// Read top-level host keys from the hosts.yml gh writes on Unix. Its values
/// belong to gh and are never needed for selecting the default host.
fn configured_hosts() -> Vec<String> {
    let Some(file) = hosts_file() else {
        return Vec::new();
    };
    BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter(|line| !line.starts_with(char::is_whitespace))
        .filter_map(|line| {
            let (key, _) = line.split_once(':')?;
            let host = key.trim().trim_matches(['\'', '"']);
            (!host.is_empty()
                && host
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-')))
            .then(|| host.to_owned())
        })
        .collect()
}

/// gh's hosts.yml, under `GH_CONFIG_DIR`, else `$XDG_CONFIG_HOME/gh`, else
/// `~/.config/gh`, when it is a regular file knives can open.
fn hosts_file() -> Option<std::fs::File> {
    let dir = env("GH_CONFIG_DIR").map(PathBuf::from).or_else(|| {
        env("XDG_CONFIG_HOME").map_or_else(
            || env("HOME").map(|home| PathBuf::from(home).join(".config/gh")),
            |dir| Some(PathBuf::from(dir).join("gh")),
        )
    })?;
    regular_file(&dir.join("hosts.yml"))
}

/// `path` opened for reading when it is a regular file. It is opened
/// without blocking, so a FIFO or device there holds no reader up and
/// loses no bytes another reader is owed.
pub(super) fn regular_file(path: &Path) -> Option<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits().cast_signed())
        .open(path)
        .ok()?;
    file.metadata()
        .is_ok_and(|metadata| metadata.is_file())
        .then_some(file)
}

fn checkout_host(known: &[String], cwd: Option<&Path>) -> Option<String> {
    let cwd = match cwd {
        Some(cwd) => Cow::Borrowed(cwd),
        None => Cow::Owned(std::env::current_dir().ok()?),
    };
    let root = crate::bind::checkout_root(&cwd)?;
    let remotes = crate::bind::remotes(&root).ok()?;
    let mut candidates: Vec<_> = remotes
        .iter()
        .filter_map(|(name, url)| {
            let url = super::normalize_url(url)?;
            let host = url_host(&url)?;
            (host == DEFAULT_HOST || known.iter().any(|known| known.eq_ignore_ascii_case(host)))
                .then(|| (name.as_str(), host.to_owned()))
        })
        .collect();
    if let [default] = known
        && candidates
            .iter()
            .any(|(_, host)| host.eq_ignore_ascii_case(default))
    {
        candidates.retain(|(_, host)| host.eq_ignore_ascii_case(default));
    }
    let preferred = ["upstream", "github", "origin"];
    candidates.sort_by_key(|(name, _)| {
        preferred
            .iter()
            .position(|preferred| name.eq_ignore_ascii_case(preferred))
            .unwrap_or(preferred.len())
    });
    let markers = super::gh_resolved_remotes(&root);
    if let Some((host, marker)) = candidates.iter().find_map(|(name, host)| {
        let marker = markers
            .iter()
            .find(|marker| marker.name == *name && !marker.value.is_empty())?;
        Some((host, marker))
    }) {
        if marker.value == "base" {
            return Some(host.clone());
        }
        if let Some(host) = repository_host(&marker.value) {
            return Some(host);
        }
    }
    candidates.into_iter().next().map(|(_, host)| host)
}

fn repository_host(spec: &str) -> Option<String> {
    if spec.matches('/').count() < 2 && !spec.contains(':') {
        return None;
    }
    super::url_from_spec(spec).and_then(|url| {
        // ghrepo uses the URL hostname without the port for repository specs.
        url_host(&url).map(|host| host.split(':').next().unwrap_or(host).to_owned())
    })
}

pub(super) fn url_host(url: &str) -> Option<&str> {
    let authority = url_authority(url)?;
    let host = authority.rsplit('@').next()?;
    (!host.is_empty()).then_some(host)
}

fn url_authority(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    rest.split(['/', '?', '#']).next()
}

/// A `gh api` call's `--hostname`, and its first Authorization header, if
/// any: whether it holds a credential, a scheme and a value (gh sends no
/// token after it), or None when there is none or it is empty (gh then adds
/// the token). A flag's value is never read as a flag, `--` included
/// (`gh api -p -- --hostname=forge.example user` goes to forge.example).
fn api_options(args: &[String]) -> (Option<&str>, Option<bool>) {
    let mut args = args.iter().skip(1);
    let mut hostname = None;
    let mut auth = None;
    while let Some(argument) = args.next() {
        if argument == "--" {
            break;
        }
        let value = super::leaves_value_to_next(API_VALUE_FLAGS, argument)
            .then(|| args.next().map(String::as_str))
            .flatten();
        if argument == "--hostname" {
            hostname = value;
        } else if let Some(host) = argument.strip_prefix("--hostname=") {
            hostname = Some(host);
        }
        let header = argument.strip_prefix("--header=").or_else(|| {
            if argument == "--header" {
                value
            } else {
                let short = argument
                    .strip_prefix('-')
                    .filter(|word| !word.starts_with('-'))?;
                let (at, flag) = short
                    .char_indices()
                    .find(|&(_, flag)| "FfHXqtp".contains(flag))?;
                if flag != 'H' {
                    return None;
                }
                short
                    .get(at + 1..)
                    .map(|header| header.strip_prefix('=').unwrap_or(header))
                    .filter(|header| !header.is_empty())
                    .or(value)
            }
        });
        // gh adds repeated headers in order and Go's Header.Get reads the first.
        if auth.is_none()
            && let Some((name, value)) = header.and_then(|header| header.split_once(':'))
            && name.eq_ignore_ascii_case("authorization")
        {
            auth = Some((!value.trim().is_empty()).then(|| holds_credential(value)));
        }
    }
    (hostname, auth.flatten())
}

/// Whether an Authorization header's value holds a credential: a scheme
/// and a value after it, which is not Basic's encoding of `:`, an empty
/// user and password (`Og==`, or `Og` or `Og=` with less padding).
fn holds_credential(value: &str) -> bool {
    let mut words = value.split_whitespace();
    let scheme = words.next().unwrap_or_default();
    let credential: Vec<&str> = words.collect();
    match credential.as_slice() {
        [] => false,
        [encoded] if scheme.eq_ignore_ascii_case("basic") => {
            !matches!(*encoded, "Og" | "Og=" | "Og==")
        }
        _ => true,
    }
}
