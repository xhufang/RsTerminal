use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, LazyLock};

use alacritty_terminal::term::TermMode;
use regex_automata::meta::Regex;

use super::{Rows, ScreenRow, SelectionPoint, Terminal, highlight};
use crate::files;

/// One-based line and character column as printed by the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SourceLocation {
    pub line: usize,
    pub column: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LinkTarget {
    Web {
        url: String,
        original: String,
    },
    #[cfg(windows)]
    Local(std::path::PathBuf),
    Remote {
        path: Vec<u8>,
        resolution: files::LinkResolution,
        location: Option<SourceLocation>,
        directory_hint: bool,
    },
    MissingDirectory,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TerminalLink {
    pub start: SelectionPoint,
    pub last: SelectionPoint,
    pub target: LinkTarget,
}

impl Terminal {
    pub fn link_at(
        &self,
        screen_rows: &Arc<[ScreenRow]>,
        point: SelectionPoint,
    ) -> Option<TerminalLink> {
        let (mapped, local, directory, in_prompt, listing) = {
            let terminal = self.emulator.lock();
            let (_, screen) = terminal.cached_screen.as_ref()?;
            if !Arc::ptr_eq(&screen.rows, screen_rows) {
                return None;
            }
            let alternate = terminal.grid.mode().contains(TermMode::ALT_SCREEN);
            let history = (!alternate).then_some(&terminal.history);
            let rows = Rows::new(terminal.grid.grid(), history);
            let directory = if alternate {
                terminal
                    .directory
                    .as_ref()
                    .map(|directory| directory.path.clone())
            } else {
                terminal.history.directory_at(point.line)
            };
            (
                rows.link_text(point)?,
                terminal.history.is_local(),
                directory,
                history
                    .and_then(|history| history.prompt_end(point.line))
                    .is_some_and(|end| point.column < end),
                history.and_then(|history| history.listing_at(point.line)),
            )
        };
        // Parsing and path construction never hold the emulator lock or access the filesystem.
        if let Some(listing) = listing {
            let (range, target) = listing.entry(&mapped.text, mapped.clicked)?;
            let (start, last) = mapped.span(range);
            return Some(TerminalLink {
                start,
                last,
                target,
            });
        }
        let prompt_path = directory
            .as_deref()
            .filter(|_| in_prompt)
            .and_then(|path| std::str::from_utf8(path).ok())
            .and_then(|path| {
                mapped
                    .text
                    .match_indices(path)
                    .find(|(start, path)| (*start..*start + path.len()).contains(&mapped.clicked))
            });
        let (start, value) =
            prompt_path.or_else(|| token_at(&mapped.text, mapped.clicked, local))?;
        let (start, last) = mapped.span(start..start + value.len());
        let target = target(value, local, directory.as_deref())?;
        Some(TerminalLink {
            start,
            last,
            target,
        })
    }
}

fn token_at(text: &str, clicked: usize, local: bool) -> Option<(usize, &str)> {
    fn tokens(escape: &str) -> Regex {
        let quoted = r#"(?:"[^"]+"|'[^']+'|`[^`]+`)(?::[0-9]+){0,2}"#;
        let plain = r#"[^\s"'`<>，。；：！？【】“”‘’]"#;
        Regex::new(&format!("{quoted}|(?:{escape}{plain})+")).expect("valid terminal token pattern")
    }
    // In a Windows path a final backslash before whitespace is a directory separator.
    static WINDOWS: LazyLock<Regex> = LazyLock::new(|| tokens(""));
    static SHELL: LazyLock<Regex> = LazyLock::new(|| tokens(r"\\ |"));
    let pattern = if local { &WINDOWS } else { &SHELL };
    let found = pattern
        .find_iter(text)
        .find(|item| item.range().contains(&clicked))?;
    let raw = &text[found.range()];
    // A dotted logger name can look like a relative filename, regardless of its suffix.
    if raw.contains('.') && highlight::is_logger_at(text, clicked) {
        return None;
    }
    let mut start = found.start();
    let mut value = if raw.starts_with(['"', '\'', '`']) {
        if !raw.ends_with(['"', '\'', '`']) {
            // Keep the outside :line[:column] in both the clickable span and the target.
            return Some((start, raw));
        }
        start += 1;
        &raw[1..raw.len() - 1]
    } else {
        let mut token = raw.trim_start_matches(['(', '（', '{']);
        // Brackets are part of an IPv6 URL, unlike surrounding log punctuation.
        if bracketed_ipv6(token).is_none() {
            token = token.trim_start_matches('[');
        }
        start += raw.len() - token.len();
        // Keep balanced parentheses in URLs, but discard surrounding log punctuation.
        token = token.trim_end_matches([',', ';', ':', '!', '}']);
        if !token.ends_with("/.") && !token.ends_with("/..") {
            token = token.trim_end_matches('.');
        }
        for (left, right) in [('(', ')'), ('（', '）'), ('[', ']')] {
            let excess = token
                .matches(right)
                .count()
                .saturating_sub(token.matches(left).count());
            for _ in 0..excess {
                if let Some(inner) = token.strip_suffix(right) {
                    token = inner;
                }
            }
        }
        token
    };
    // A request line in an access log is not a path on the server.
    if value.starts_with('/') && text[found.end()..].trim_start().starts_with("HTTP/")
        || value.split_once(' ').is_some_and(|(method, rest)| {
            matches!(
                method,
                "GET"
                    | "POST"
                    | "HEAD"
                    | "PUT"
                    | "DELETE"
                    | "PATCH"
                    | "OPTIONS"
                    | "CONNECT"
                    | "TRACE"
            ) && (rest.starts_with('/') || rest.contains(" HTTP/"))
        })
    {
        return None;
    }
    // Strip field labels (url=..., path:/..., user@host:~/...) without splitting query strings.
    if let Some((label, rest)) = value.split_once(['=', ':'])
        && !label.contains(['/', '\\', '?', '#'])
        && !drive_path(value)
        && !rest.starts_with("//")
        && web_prefix(value).is_none()
        && (rest.starts_with(['/', '~', '.'])
            || drive_path(rest)
            || value.as_bytes()[label.len()] == b'='
            || web_prefix(rest).is_some())
    {
        start += label.len() + 1;
        value = rest;
    }
    // Stack traces often place a source location immediately after a method name.
    if let Some((prefix, location)) = value
        .strip_suffix(')')
        .and_then(|value| value.rsplit_once('('))
        && split_location(location).1.is_some()
        && web_prefix(value).is_none()
    {
        start += prefix.len() + 1;
        value = location;
    }
    (start..start + value.len())
        .contains(&clicked)
        .then_some((start, value))
}

fn drive_path(value: &str) -> bool {
    matches!(value.as_bytes(), [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic())
}

fn bracketed_ipv6(value: &str) -> Option<&str> {
    let (address, rest) = value.strip_prefix('[')?.split_once(']')?;
    address.parse::<Ipv6Addr>().ok()?;
    Some(rest)
}

fn valid_host(host: &str) -> bool {
    host.len() <= 253
        && host.chars().any(char::is_alphabetic)
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|ch| ch.is_alphanumeric() || ch == '-')
        })
}

fn web_domain(host: &str) -> bool {
    // A dotted filename is ambiguous. Only infer a scheme for familiar domain suffixes.
    const SUFFIXES: &[&str] = &[
        "com", "net", "org", "edu", "gov", "mil", "int", "info", "biz", "io", "dev", "app", "ai",
        "co", "me", "tech", "cloud", "online", "site", "xyz", "top", "vip", "cc", "tv", "cn", "hk",
        "tw", "sg", "jp", "kr", "in", "us", "uk", "de", "fr", "au", "ca", "eu", "ru", "local",
        "lan", "internal",
    ];
    let Some((_, suffix)) = host.rsplit_once('.') else {
        return false;
    };
    host.get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("www."))
        || SUFFIXES.iter().any(|tld| suffix.eq_ignore_ascii_case(tld))
}

fn web_prefix(value: &str) -> Option<&'static str> {
    let explicit = value.split_once("://").filter(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")
    });
    let address = explicit.map_or(value, |(_, rest)| rest);
    let authority = address.split(['/', '?', '#']).next()?;
    let (default, rest) = if let Some(rest) = bracketed_ipv6(authority) {
        ("http://", rest)
    } else {
        let (host, rest) = authority.split_at(authority.find(':').unwrap_or(authority.len()));
        if host.eq_ignore_ascii_case("localhost") || host.parse::<Ipv4Addr>().is_ok() {
            ("http://", rest)
        } else if !valid_host(host) {
            return None;
        } else if explicit.is_some() || web_domain(host) {
            ("https://", rest)
        } else if !host.contains('.')
            && !rest.is_empty()
            && (host.contains('-') || address.len() > authority.len())
        {
            // An intranet host needs a port and evidence beyond a plain field like count:123.
            ("http://", rest)
        } else {
            return None;
        }
    };
    let port = if rest.is_empty() {
        None
    } else {
        let port = rest.strip_prefix(':')?;
        if !port.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(port.parse::<u16>().ok()?)
    };
    match port {
        Some(0) => None,
        _ if explicit.is_some() => Some(""),
        Some(443) => Some("https://"),
        Some(80) => Some("http://"),
        _ => Some(default),
    }
}

fn config_name(value: &str) -> bool {
    value.split_once('.').is_some_and(|(stem, suffix)| {
        ["application", "config", "settings"]
            .iter()
            .any(|name| stem.eq_ignore_ascii_case(name))
            && ["dev", "local"]
                .iter()
                .any(|ext| suffix.eq_ignore_ascii_case(ext))
    })
}

fn filename(value: &str) -> bool {
    if matches!(
        value,
        "Dockerfile"
            | "Makefile"
            | "Jenkinsfile"
            | "Vagrantfile"
            | "Gemfile"
            | "Procfile"
            | "README"
            | "LICENSE"
    ) {
        return true;
    }
    let Some((stem, ext)) = value.rsplit_once('.') else {
        return false;
    };
    if ext.len() > 16
        || !ext.chars().any(char::is_alphabetic)
        || !ext.chars().all(|ch| ch.is_alphanumeric() || ch == '-')
    {
        return false;
    }
    // Outside structured headers, prefer a qualified Java name over a guessed extension.
    if let Some((root, _)) = stem.split_once('.')
        && value.split('.').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '$'))
        })
        && (matches!(
            root,
            "com" | "org" | "net" | "io" | "cn" | "java" | "javax" | "jdk" | "sun"
        ) || (ext.starts_with(char::is_uppercase) && ext.chars().any(char::is_lowercase)))
    {
        return [
            "java",
            "kt",
            "class",
            "xml",
            "json",
            "log",
            "properties",
            "yaml",
            "yml",
            "txt",
            "jar",
            "gz",
            "zip",
        ]
        .iter()
        .any(|suffix| ext.eq_ignore_ascii_case(suffix));
    }
    true
}

fn target(value: &str, local: bool, directory: Option<&[u8]>) -> Option<LinkTarget> {
    if value.chars().any(char::is_control) {
        return None;
    }
    // Recognize host:port before treating :number as a source line.
    if !config_name(value)
        && let Some(prefix) = web_prefix(value)
    {
        if value.contains(['\\', '"']) || value.contains(char::is_whitespace) {
            return None;
        }
        return Some(LinkTarget::Web {
            url: format!("{prefix}{value}"),
            original: value.to_owned(),
        });
    }
    let (path, location) = split_location(value);
    let path = if location.is_some() && path.starts_with(['"', '\'', '`']) {
        path[1..].strip_suffix(&path[..1])?
    } else {
        path
    };
    if path.contains("://")
        || path.starts_with("//")
        || path.starts_with("\\\\")
        || path.starts_with("HTTP/")
        || (location.is_some() && web_domain(path) && valid_host(path) && !config_name(path))
    {
        return None;
    }
    let unescaped;
    let path = if !local && path.contains("\\ ") {
        unescaped = path.replace("\\ ", " ");
        &unescaped[..]
    } else {
        path
    };
    let drive = drive_path(path);
    if !path.contains(['/', '\\']) && !filename(path) && path != "~" {
        return None;
    }
    if local {
        #[cfg(windows)]
        {
            use std::path::PathBuf;
            if path[if drive { 2 } else { 0 }..].contains([':', '*', '?', '|', '"']) {
                return None;
            }
            let path = if drive {
                PathBuf::from(path)
            } else if path == "~" || path.starts_with("~/") || path.starts_with("~\\") {
                PathBuf::from(std::env::var_os("USERPROFILE")?).join(path.get(2..).unwrap_or(""))
            } else {
                let Some(base) = directory
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .filter(|base| drive_path(base))
                else {
                    return Some(LinkTarget::MissingDirectory);
                };
                PathBuf::from(base).join(path)
            };
            return Some(LinkTarget::Local(path));
        }
        #[cfg(not(windows))]
        return None;
    }
    if drive || path.contains('\\') || path.contains(':') {
        return None;
    }
    let directory_hint =
        path == "~" || path.ends_with('/') || path.ends_with("/.") || path.ends_with("/..");
    let path = if path.starts_with('/') || path == "~" || path.starts_with("~/") {
        path.as_bytes().to_vec()
    } else if let Some(base) = directory {
        files::join(base, path.as_bytes())
    } else {
        return Some(LinkTarget::MissingDirectory);
    };
    Some(LinkTarget::Remote {
        path,
        resolution: files::LinkResolution::Exact,
        location,
        directory_hint,
    })
}

fn split_location(value: &str) -> (&str, Option<SourceLocation>) {
    fn number(value: &str) -> Option<(&str, usize)> {
        let (path, suffix) = value.rsplit_once(':')?;
        if !suffix.bytes().all(|ch| ch.is_ascii_digit()) {
            return None;
        }
        let number = suffix.parse::<usize>().ok()?;
        Some((path, number))
    }
    let Some((path, last)) = number(value) else {
        return (value, None);
    };
    let (path, line, column) = match number(path) {
        Some((path, line)) => (path, line, last),
        None => (path, last, 1),
    };
    if line == 0 || column == 0 {
        return (value, None);
    }
    (path, Some(SourceLocation { line, column }))
}
