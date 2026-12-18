use std::net::{IpAddr, SocketAddr};
use std::ops::Range;
use std::sync::LazyLock;

use alacritty_terminal::vte::ansi::NamedColor;
use iced::Color;
use regex_automata::meta::Regex;

pub(super) struct Palette {
    host: Color,
    root: Color,
    path: Color,
    warning: Color,
    cyan: Color,
    magenta: Color,
    success: Color,
    error: Color,
    muted: Color,
}

impl Palette {
    pub fn new(ansi: &[Color; 16], log_ansi: &[Color; 16], muted: Color) -> Self {
        let log_color = |name: NamedColor| log_ansi[name as usize];
        Self {
            host: ansi[NamedColor::Blue as usize],
            root: ansi[NamedColor::Yellow as usize],
            path: ansi[NamedColor::Cyan as usize],
            warning: log_color(NamedColor::Yellow),
            cyan: log_color(NamedColor::Cyan),
            magenta: log_color(NamedColor::Magenta),
            success: log_color(NamedColor::Green),
            error: log_color(NamedColor::Red),
            muted,
        }
    }
}

static LOG_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        ^[\x20\t]*
        (?:
            \[?(?:
                (?:[0-9]{4}[-/][0-9]{2}[-/][0-9]{2}[\x20T])?
                [0-9]{2}:[0-9]{2}:[0-9]{2}
                (?:[.,][0-9]{1,9})?(?:Z|[+-][0-9]{2}:?[0-9]{2})?
            )(?:\][\x20\t]*|[\x20\t]+)
            (?:\[[^\]\r\n]{1,64}\][\x20\t]+)??
        )?
        (?:
            \[(?P<tag>TRACE|DEBUG|INFO|WARN|WARNING|ERROR|FATAL)\][\x20\t]*
            |
            (?P<level>TRACE|DEBUG|INFO|WARN|WARNING|ERROR|FATAL)(?:[\x20\t]+|:[\x20\t]*)
        )
        (?:
            (?P<pid>[0-9]+)[\x20\t]+---[\x20\t]+
            (?:
                (?:\[[^\]\r\n]*\][\x20\t]*){1,4}
                (?P<logger>[\w.$]+)[\x20\t]*:[\x20\t]*
            )?
            |
            (?:\[[^\]\r\n]*\][\x20\t]*){1,4}
            (?P<thread_logger>[A-Za-z_$][\w$]*(?:\.[A-Za-z_$][\w$]*){2,})
            (?:[\x20\t]*:[\x20\t]+|[\x20\t]+-[\x20\t]+)
        )?
    ",
    )
    .expect("valid log header pattern")
});

static LOG_FIELDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?x)
        (?:\b(?i:status(?:_code)?)[=:\x20\t]+|\bHTTP(?:/[0-9.]+)?["']?[\x20\t]+)
            (?P<status>[1-5][0-9]{2})\b
        |
        (?P<duration>\b[0-9]+(?:,[0-9]{3})*(?:\.[0-9]+)?[\x20\t]*(?:ns|us|µs|ms|s)\b)
        |
        (?P<address>
            \[[0-9A-Fa-f:.]+\](?::[0-9]{1,5})?
            | (?:[0-9]{1,3}\.){3}[0-9]{1,3}(?::[0-9]{1,5})?
            | (?:[0-9A-Fa-f]*:){2}[0-9A-Fa-f:.]*
        )
    "#,
    )
    .expect("valid log fields pattern")
});

pub(super) struct Mark {
    pub range: Range<usize>,
    pub color: Color,
    pub bold: bool,
}

fn mark(marks: &mut Vec<Mark>, range: Range<usize>, color: Color, bold: bool) {
    if !range.is_empty() {
        marks.push(Mark { range, color, bold });
    }
}

pub(super) fn prompt(text: &str, colors: &Palette, marks: &mut Vec<Mark>) {
    let prefix = text.trim_end();
    let Some((marker, symbol)) = prefix.char_indices().next_back() else {
        return;
    };
    if !matches!(symbol, '$' | '#' | '%' | '>' | '❯') {
        return;
    }
    let address = &prefix[..marker];
    if let Some(body) = address
        .strip_prefix('[')
        .and_then(|body| body.strip_suffix(']'))
    {
        mark(marks, 0..1, colors.muted, false);
        let identity = body
            .split_once(char::is_whitespace)
            .map_or(body, |(identity, _)| identity);
        identity_marks(identity, 1, colors, marks);
        let directory = body[identity.len()..].trim_start();
        let directory_end = 1 + body.len();
        mark(
            marks,
            directory_end - directory.len()..directory_end,
            colors.path,
            false,
        );
        mark(marks, marker - 1..marker, colors.muted, false);
    } else if let Some((identity, directory)) = address.split_once(':')
        && identity.contains('@')
    {
        identity_marks(identity, 0, colors, marks);
        mark(
            marks,
            identity.len()..identity.len() + 1,
            colors.muted,
            false,
        );
        mark(marks, marker - directory.len()..marker, colors.path, false);
    }
    mark(
        marks,
        marker..prefix.len(),
        if symbol == '#' {
            colors.root
        } else {
            colors.muted
        },
        false,
    );
}

fn identity_marks(identity: &str, start: usize, colors: &Palette, marks: &mut Vec<Mark>) {
    let Some((user, host)) = identity.split_once('@') else {
        return;
    };
    let separator = start + user.len();
    if user == "root" {
        mark(marks, start..separator, colors.root, false);
    }
    mark(marks, separator..separator + 1, colors.muted, false);
    mark(
        marks,
        separator + 1..separator + 1 + host.len(),
        colors.host,
        false,
    );
}

#[derive(Default)]
pub(super) enum Top {
    #[default]
    Inactive,
    Summary,
    Tasks {
        state: Option<usize>,
        cpu: Option<usize>,
        memory: Option<usize>,
    },
}

static TOP_SUMMARY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)\b(?P<value>[0-9]+(?:[.,][0-9]+)?\+?)[\x20\t]*
        (?P<field>us|sy|wa|running|zombie|used|avail[\x20\t]+Mem)\b",
    )
    .expect("valid top summary pattern")
});

impl Top {
    pub fn row(
        &mut self,
        text: &str,
        offsets: &[usize],
        ansi: &[Color; 16],
        marks: &mut Vec<Mark>,
    ) -> bool {
        let color = |name: NamedColor| ansi[name as usize];
        if text.starts_with("top - ")
            && let Some((_, average)) = text.split_once("load average:")
        {
            *self = Self::Summary;
            let start = text.len() - average.trim_ascii_start().len();
            mark(
                marks,
                start..text.trim_ascii_end().len(),
                color(NamedColor::BrightCyan),
                false,
            );
            return true;
        }

        match *self {
            Self::Inactive => return false,
            Self::Summary => {
                let content = text.trim_ascii_start();
                if content.is_empty() {
                    return true;
                }
                if content.starts_with("PID ") {
                    let column = |byte| offsets.partition_point(|&offset| offset <= byte) - 1;
                    *self = Self::Tasks {
                        state: text.find(" S ").map(|byte| column(byte + 1)),
                        cpu: text.find("%CPU").map(|byte| column(byte + 3)),
                        memory: text.find("%MEM").map(|byte| column(byte + 3)),
                    };
                    return true;
                }

                if let Some((label, values)) = content.split_once(':') {
                    let usage = match label.split_ascii_whitespace().last() {
                        Some("Tasks" | "Threads") => Some(NamedColor::BrightGreen),
                        Some("Mem") => Some(NamedColor::BrightBlue),
                        Some("Swap") => Some(NamedColor::BrightYellow),
                        Some(label) if label.trim_start_matches('%').starts_with("Cpu") => {
                            Some(NamedColor::BrightCyan)
                        }
                        _ => None,
                    };
                    if let Some(usage) = usage {
                        let start = text.len() - values.len();
                        for fields in TOP_SUMMARY.captures_iter(values) {
                            let value = fields.get_group_by_name("value").expect("top value");
                            if !values[value.range()]
                                .bytes()
                                .any(|byte| matches!(byte, b'1'..=b'9'))
                            {
                                continue;
                            }
                            let field = fields.get_group_by_name("field").expect("top field");
                            let accent = match &values[field.range()] {
                                "zombie" => NamedColor::BrightRed,
                                "wa" => NamedColor::BrightYellow,
                                field if field.starts_with("avail") => NamedColor::BrightBlue,
                                _ => usage,
                            };
                            mark(
                                marks,
                                start + value.start..start + value.end,
                                color(accent),
                                false,
                            );
                        }
                        return true;
                    }
                }
            }
            Self::Tasks { state, cpu, memory } => {
                let pid = text.split_ascii_whitespace().next();
                if pid.is_some_and(|pid| pid.bytes().all(|byte| byte.is_ascii_digit())) {
                    if let Some(column) = state
                        && let Some(&[start, end]) = offsets.get(column..=column + 1)
                    {
                        let accent = match text.get(start..end) {
                            Some("R") => Some(NamedColor::BrightGreen),
                            Some("D") => Some(NamedColor::BrightYellow),
                            Some("Z") => Some(NamedColor::BrightRed),
                            _ => None,
                        };
                        if let Some(accent) = accent {
                            mark(marks, start..end, color(accent), false);
                        }
                    }
                    for (column, accent) in [
                        (cpu, NamedColor::BrightCyan),
                        (memory, NamedColor::BrightBlue),
                    ] {
                        if let Some(column) = column
                            && let Some(range) = top_percentage(text, offsets, column)
                        {
                            mark(marks, range, color(accent), false);
                        }
                    }
                    marks.sort_unstable_by_key(|mark| mark.range.start);
                    return true;
                }
            }
        }

        *self = Self::Inactive;
        false
    }
}

fn top_percentage(text: &str, offsets: &[usize], column: usize) -> Option<Range<usize>> {
    let end = *offsets.get(column + 1)?;
    let prefix = text.get(..end)?;
    let value = prefix.split_ascii_whitespace().next_back()?;
    if prefix.ends_with(value)
        && text.as_bytes().get(end).is_none_or(u8::is_ascii_whitespace)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b','))
        && value.bytes().any(|byte| matches!(byte, b'1'..=b'9'))
    {
        Some(end - value.len()..end)
    } else {
        None
    }
}

fn log_header(text: &str) -> Option<regex_automata::util::captures::Captures> {
    let first = text.trim_start().as_bytes().first().copied();
    if !matches!(
        first,
        Some(b'0'..=b'9' | b'[' | b'T' | b'D' | b'I' | b'W' | b'E' | b'F')
    ) {
        return None;
    }
    let mut header = LOG_HEADER.create_captures();
    LOG_HEADER.captures(text, &mut header);
    header.is_match().then_some(header)
}

fn logger_range(header: &regex_automata::util::captures::Captures) -> Option<Range<usize>> {
    header
        .get_group_by_name("logger")
        .or_else(|| header.get_group_by_name("thread_logger"))
        .map(|logger| logger.range())
}

pub(super) fn is_logger_at(text: &str, byte: usize) -> bool {
    log_header(text)
        .as_ref()
        .and_then(logger_range)
        .is_some_and(|range| range.contains(&byte))
}

pub(super) fn log(text: &str, continuation: bool, colors: &Palette, marks: &mut Vec<Mark>) -> bool {
    let mut body = 0;
    if !continuation {
        let Some(header) = log_header(text) else {
            return false;
        };
        let Some(level) = header
            .get_group_by_name("level")
            .or_else(|| header.get_group_by_name("tag"))
        else {
            return false;
        };
        body = header.get_match().expect("captured log header").end();
        let pid = header.get_group_by_name("pid");
        let logger = logger_range(&header);
        if pid.is_none() && logger.is_none() && text[body..].trim().is_empty() {
            return false;
        }

        let (color, bold) = match &text[level.range()] {
            "ERROR" | "FATAL" => (colors.error, true),
            "WARN" | "WARNING" => (colors.warning, true),
            _ => (colors.success, false),
        };
        mark(marks, level.range(), color, bold && pid.is_none());
        if let Some(pid) = pid {
            mark(marks, pid.range(), colors.magenta, false);
        }
        if let Some(logger) = logger {
            mark(marks, logger, colors.cyan, false);
        }
    }

    for field in LOG_FIELDS.captures_iter(&text[body..]) {
        if let Some(status) = field.get_group_by_name("status") {
            let color = match text.as_bytes()[body + status.start] {
                b'2' => colors.success,
                b'4' => colors.warning,
                b'5' => colors.error,
                _ => continue,
            };
            mark(marks, body + status.start..body + status.end, color, false);
        } else if let Some(duration) = field.get_group_by_name("duration") {
            mark(
                marks,
                body + duration.start..body + duration.end,
                colors.magenta,
                false,
            );
        } else if let Some(address) = field.get_group_by_name("address")
            && let Some(range) = address_range(text, body + address.start, body + address.end)
        {
            mark(marks, range, colors.cyan, false);
        }
    }
    true
}

pub(super) fn address_at(text: &str, byte: usize) -> Option<Range<usize>> {
    LOG_FIELDS.captures_iter(text).find_map(|field| {
        let address = field.get_group_by_name("address")?;
        address_range(text, address.start, address.end).filter(|range| range.contains(&byte))
    })
}

fn address_range(text: &str, start: usize, end: usize) -> Option<Range<usize>> {
    let part_of_word = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'_';
    let bytes = text.as_bytes();
    let before = start.checked_sub(1).and_then(|index| bytes.get(index));
    let after = bytes.get(end);
    let previous_octet = before == Some(&b'.')
        && start
            .checked_sub(2)
            .and_then(|index| bytes.get(index))
            .is_some_and(u8::is_ascii_digit);
    let next_octet = after == Some(&b'.') && bytes.get(end + 1).is_some_and(u8::is_ascii_digit);
    if before.is_some_and(part_of_word)
        || after.is_some_and(part_of_word)
        || previous_octet
        || next_octet
    {
        return None;
    }
    let candidate = text[start..end].trim_end_matches('.');
    is_address(candidate).then_some(start..start + candidate.len())
}

fn is_address(address: &str) -> bool {
    address.parse::<IpAddr>().is_ok()
        || address.parse::<SocketAddr>().is_ok()
        || address
            .strip_prefix('[')
            .and_then(|address| address.strip_suffix(']'))
            .is_some_and(|address| address.parse::<IpAddr>().is_ok())
}
