use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Source {
    Prompt,
    Title,
    Osc7,
}

pub(super) struct Directory {
    pub path: Arc<[u8]>,
    source: Source,
}

const RESTORE_ABSOLUTE: &str = "cd '/";
const RESTORE_HOME: &str = r#"cd "$HOME"'/"#;
const RESTORE_END: &str = "' 2>/dev/null || cd";
const QUOTED_APOSTROPHE: &str = r"'\''";
const QUOTED_BACKSLASH: &str = r"'\\'";

impl Directory {
    pub fn restore_command(path: &str) -> Option<String> {
        // The path may originate in remote OSC output. Expand only our own
        // HOME prefix and keep all path characters literal, including quotes.
        if path.chars().any(char::is_control) {
            return None;
        }
        // A leading space also opts out of shell history when the remote
        // shell honors ignorespace. Never change its history settings.
        if path == "~" {
            return Some(" cd".into());
        }
        let (prefix, suffix) = if let Some(rest) = path.strip_prefix("~/") {
            (RESTORE_HOME, rest)
        } else if let Some(rest) = path.strip_prefix('/') {
            (RESTORE_ABSOLUTE, rest)
        } else {
            return None;
        };
        let mut command = format!(" {prefix}");
        for ch in suffix.chars() {
            match ch {
                '\'' => command.push_str(QUOTED_APOSTROPHE),
                '\\' => command.push_str(QUOTED_BACKSLASH),
                _ => command.push(ch),
            }
        }
        // cd itself is the existence/access check, in the same login shell.
        command.push_str(RESTORE_END);
        Some(command)
    }

    // Older records and commands recalled from the shell have no input origin.
    // Match only the generated form, never a plain cd or a compound command.
    pub fn is_restore_command(command: &str) -> bool {
        let Some(mut path) = command.strip_suffix(RESTORE_END).and_then(|body| {
            body.strip_prefix(RESTORE_ABSOLUTE)
                .or_else(|| body.strip_prefix(RESTORE_HOME))
        }) else {
            return false;
        };
        while let Some(index) = path.find(['\'', '\\']) {
            let escaped = &path[index..];
            let Some(rest) = escaped
                .strip_prefix(QUOTED_APOSTROPHE)
                .or_else(|| escaped.strip_prefix(QUOTED_BACKSLASH))
            else {
                return false;
            };
            path = rest;
        }
        true
    }

    pub fn record(self, current: &mut Option<Self>) {
        if current.as_ref().is_none_or(|old| self.source >= old.source) {
            *current = Some(self);
        }
    }

    pub fn prompt(path: &str) -> Option<Self> {
        Self::from_path(Source::Prompt, path.trim_start().as_bytes())
    }

    pub fn osc(params: &[&[u8]]) -> Option<Self> {
        let (kind, parts) = params.split_first()?;
        match *kind {
            b"7" => {
                let value = parts.join(&b';');
                let authority_and_path = value.strip_prefix(b"file://")?;
                let slash = authority_and_path.iter().position(|&byte| byte == b'/')?;
                let path = decode_uri_path(&authority_and_path[slash..])?;
                Self::from_path(Source::Osc7, &path)
            }
            b"0" | b"2" => {
                let value = parts.join(&b';');
                let (host, path) = std::str::from_utf8(&value).ok()?.split_once(':')?;
                let (user, host) = host.split_once('@')?;
                if user.is_empty() || host.is_empty() || host.contains(char::is_whitespace) {
                    return None;
                }
                Self::from_path(Source::Title, path.trim_start().as_bytes())
            }
            _ => None,
        }
    }

    fn from_path(source: Source, path: &[u8]) -> Option<Self> {
        let rooted = path.starts_with(b"/") || path == b"~" || path.starts_with(b"~/");
        (rooted && !path.contains(&0)).then(|| Self {
            path: Arc::from(path),
            source,
        })
    }
}

fn decode_uri_path(path: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = path.iter().copied();
    let mut decoded = Vec::with_capacity(path.len());
    while let Some(byte) = bytes.next() {
        let byte = if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)? as u8;
            let low = char::from(bytes.next()?).to_digit(16)? as u8;
            (high << 4) | low
        } else {
            byte
        };
        decoded.push(byte);
    }
    Some(decoded)
}
