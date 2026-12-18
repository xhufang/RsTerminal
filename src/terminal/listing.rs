use std::ops::Range;
use std::sync::{Arc, LazyLock};

use regex_automata::meta::Regex;

use super::LinkTarget;
use crate::files;

/// Recorded only for the output between a submitted ls command and the next prompt.
pub(super) struct Listing {
    directory: Option<Arc<[u8]>>,
    operand: Option<String>,
    long: bool,
    single: bool,
    classify: bool,
    dereference: bool,
}

impl Listing {
    pub fn parse(command: &str, directory: impl FnOnce() -> Option<Arc<[u8]>>) -> Option<Self> {
        fn word(input: &str) -> (&str, &str) {
            let (head, tail) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
            (head, tail.trim_start())
        }
        let (mut program, mut rest) = word(command);
        if matches!(program, "command" | "sudo") {
            (program, rest) = word(rest);
        }
        let mut long = match program {
            "ls" | "\\ls" | "/bin/ls" | "/usr/bin/ls" => false,
            "ll" => true,
            _ => return None,
        };
        let mut single = false;
        let mut classify = false;
        let mut dereference = false;
        while rest.starts_with('-') {
            let (flags, tail) = word(rest);
            rest = tail;
            match flags {
                "--" => break,
                "--color" | "--color=auto" | "--color=always" | "--color=never" | "--all"
                | "--almost-all" | "--human-readable" => {}
                "--classify" => classify = true,
                _ => {
                    for flag in flags[1..].chars() {
                        match flag {
                            'l' | 'n' => long = true,
                            '1' => single = true,
                            'F' => classify = true,
                            'H' | 'L' => dereference = true,
                            'a' | 'A' | 'h' | 'r' | 't' | 'S' | 'X' | 'v' | 'p' | 'Q' | 'U'
                            | 'B' => {}
                            _ => return None,
                        }
                    }
                }
            }
        }
        // Do not infer a base directory for pipelines, shell expansions or multiple operands.
        let operand = if rest.is_empty() || rest == "." {
            None
        } else if rest == "~" {
            // Only an unquoted tilde denotes the home directory.
            Some("~/".to_owned())
        } else {
            if rest.contains(['|', '&', ';', '<', '>', '$', '*', '?', '[', '{', '\u{60}']) {
                return None;
            }
            if rest.starts_with(['\'', '"']) {
                if rest[1..].find(&rest[..1])? + 2 != rest.len() {
                    return None;
                }
            } else if rest.replace("\\ ", "").contains(char::is_whitespace) {
                return None;
            }
            let path = unquote(rest)?;
            if path.is_empty() {
                return None;
            }
            // A trailing slash proves this is a directory even if a child has the same name.
            Some(path)
        };
        Some(Self {
            directory: directory(),
            operand,
            long,
            single,
            classify,
            dereference,
        })
    }

    pub fn entry(&self, text: &str, clicked: usize) -> Option<(Range<usize>, LinkTarget)> {
        let row = text.trim_end();
        if clicked >= row.len()
            || row.starts_with("ls:")
            || row.starts_with("ll:")
            || row.split_once(' ').is_some_and(|(label, count)| {
                matches!(label, "total" | "总计" | "合计") && count.trim().parse::<u64>().is_ok()
            })
        {
            return None;
        }
        let long_format = self.long
            || row
                .as_bytes()
                .get(1..10)
                .is_some_and(|bits| bits.iter().all(|b| b"rwxXsStT-".contains(b)));
        let range = if long_format {
            // Consume permissions, link count, owner, group, size and date, keeping
            // whitespace inside the final file name. Headers such as "total" fail here.
            static LONG: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(concat!(
                    r"^[bcdlps-][rwxXsStT-]{9}[.+@]?\s+\d+\s+\S+\s+\S+\s+(?:\d+,\s+)?\S+\s+",
                    r"(?:\d{4}-\d\d-\d\d\s+\d\d:\d\d|\S+\s+\S+\s+(?:\d{1,2}:\d{2}|\d{4}))\s+",
                ))
                .expect("valid ls long format")
            });
            let start = LONG.find(row)?.end();
            let end = if row.starts_with('l') {
                row[start..].find(" -> ").map_or(row.len(), |i| start + i)
            } else {
                row.len()
            };
            start..end
        } else if self.single {
            0..row.len()
        } else {
            static WORDS: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r#"(?:'[^']*'|"[^"]*"|\\.|[^\s'"\\])+"#).expect("valid ls columns")
            });
            WORDS
                .find_iter(row)
                .find(|word| word.range().contains(&clicked))?
                .range()
        };
        if !range.contains(&clicked) {
            return None;
        }
        let printed = &row[range.clone()];
        let raw = if self.classify {
            printed
                .strip_suffix(['*', '@', '|', '=', '>'])
                .unwrap_or(printed)
        } else {
            printed
        };
        let name = unquote(
            raw.strip_suffix('/')
                .filter(|s| !s.is_empty())
                .unwrap_or(raw),
        )?;
        if name.is_empty() || name.chars().any(char::is_control) {
            return None;
        }
        let directory_hint = (long_format && row.starts_with('d'))
            || raw.ends_with('/')
            || matches!(name.as_str(), "." | "..");
        let mut operand = self.operand.as_deref().filter(|p| *p != ".");
        let mut resolution = files::LinkResolution::Exact;
        // A directory entry or a row with several names must be directory contents.
        // A single "foo" from "ls foo" needs the operand type, checked only on use.
        if operand == Some(name.as_str())
            && !directory_hint
            && (long_format || row.trim_start() == printed)
        {
            operand = None;
            // A child name cannot contain a slash, e.g. "ls ./foo" printing "./foo".
            if !name.contains('/') {
                resolution = files::LinkResolution::LsOperand {
                    follow_link: self.dereference || !(long_format || self.classify),
                };
            }
        }
        let path = if name.starts_with('/') {
            name.into_bytes()
        } else if let Some(base) = operand.filter(|p| p.starts_with('/') || p.starts_with("~/")) {
            files::join(base.as_bytes(), name.as_bytes())
        } else if let Some(directory) = self.directory.as_deref() {
            let relative = if let Some(dir) = operand {
                files::join(dir.as_bytes(), name.as_bytes())
            } else {
                name.into_bytes()
            };
            files::join(directory, &relative)
        } else {
            return Some((range, LinkTarget::MissingDirectory));
        };
        Some((
            range,
            LinkTarget::Remote {
                path,
                resolution,
                location: None,
                directory_hint,
            },
        ))
    }
}

fn unquote(value: &str) -> Option<String> {
    if value.starts_with(['\'', '"']) {
        let inner = value[1..].strip_suffix(&value[..1])?;
        return Some(inner.replace("'\\''", "'"));
    }
    Some(value.replace("\\ ", " "))
}
