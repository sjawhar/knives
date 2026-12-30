//! Credential attribution uses the host gh acts on and the names of set variables.

use std::borrow::Cow;
use std::io::{BufRead as _, BufReader};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use super::{API_VALUE_FLAGS, DEFAULT_HOST, Named};

#[derive(Debug, Clone, Copy)]
pub(super) enum Auth {
    Environment(&'static str),
    Config { enterprise: bool },
    RequestHeader,
}

impl Auth {
    pub(super) fn for_args(args: &[String], cwd: Option<&Path>) -> Self {
        if let Some(endpoint) = super::api_endpoint(args) {
            let (hostname, authorization_header) = api_options(args);
            if authorization_header
                || url_authority(endpoint).is_some_and(|authority| authority.contains('@'))
            {
                return Self::RequestHeader;
            }
            if let Some(host) = url_host(endpoint).or(hostname) {
                return Self::for_host(host);
            }
            return Self::for_host(&default_host());
        }
        if let Some((selector, kinds)) = super::selector_url(args)
            && let Some((host, _, _)) = super::selector_repository(selector, kinds)
        {
            return Self::for_host(&host);
        }
        if let Some(Named::Target(spec)) = super::named_repository(args) {
            return repository_host(&spec).map_or_else(
                || Self::for_host(&default_host()),
                |host| Self::for_host(&host),
            );
        }
        if let Some(host) = env("GH_HOST") {
            return Self::for_host(&host.to_string_lossy());
        }
        let known = configured_hosts();
        if known.iter().any(|host| enterprise(host))
            && let Some(host) = checkout_host(&known, cwd)
        {
            return Self::for_host(&host);
        }
        Self::for_host(sole_host(&known))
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

    pub(super) const fn source(self) -> &'static str {
        match self {
            Self::Environment(name) => name,
            Self::Config { .. } => "gh_config",
            Self::RequestHeader => "authorization_header",
        }
    }
}

/// gh normalizes the API subdomains before choosing the environment family.
fn enterprise(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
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
    let Some(dir) = env("GH_CONFIG_DIR").map(PathBuf::from).or_else(|| {
        env("XDG_CONFIG_HOME").map_or_else(
            || env("HOME").map(|home| PathBuf::from(home).join(".config/gh")),
            |dir| Some(PathBuf::from(dir).join("gh")),
        )
    }) else {
        return Vec::new();
    };
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits().cast_signed())
        .open(dir.join("hosts.yml"))
    else {
        return Vec::new();
    };
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return Vec::new();
    }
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

fn api_options(args: &[String]) -> (Option<&str>, bool) {
    let mut args = super::before_terminator(args).iter().skip(1);
    let mut hostname = None;
    let mut auth = None;
    while let Some(argument) = args.next() {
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
            auth = Some(!value.trim().is_empty());
        }
    }
    (hostname, auth.unwrap_or(false))
}
