use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::{TermMode, cell::Flags};
use regex_automata::{
    meta::{BuildError, Regex},
    util::syntax,
};

use super::paint::{append_cell, content_end};
use super::{Emulator, SelectionPoint, Terminal};

pub(crate) fn literal_regex(query: &str, case_sensitive: bool) -> Result<Regex, BuildError> {
    let mut pattern = String::with_capacity(query.len());
    for ch in query.chars() {
        if r"\.^$|?*+()[]{}".contains(ch) {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    Regex::builder()
        .syntax(syntax::Config::new().case_insensitive(!case_sensitive))
        .build(&pattern)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SearchMatch {
    pub start: SelectionPoint,
    pub end: SelectionPoint,
}

#[derive(Clone, Debug)]
pub(crate) struct SearchResult {
    // Different queries can share both grid revisions. Identify the actual
    // match set without comparing or retaining its contents in the screen cache.
    pub(super) generation: u64,
    pub revision: u64,
    pub output_revision: u64,
    pub refresh_from: i64,
    matches: Vec<SearchMatch>,
    first: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct SearchUpdate {
    pub from: i64,
    pub result: SearchResult,
}

pub(crate) struct SearchBounds {
    pub revision: u64,
    pub output_revision: u64,
    pub lines: Range<i64>,
}

impl SearchResult {
    fn next_generation() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    pub fn matches(&self) -> &[SearchMatch] {
        &self.matches[self.first..]
    }

    pub fn prune_before(&mut self, line: i64) -> usize {
        let expired = self
            .matches()
            .partition_point(|item| item.start.line < line);
        if expired > 0 {
            self.generation = Self::next_generation();
        }
        self.first += expired;
        if self.first > 0 && self.first >= self.matches.len().div_ceil(2) {
            self.matches.drain(..self.first);
            self.first = 0;
        }
        expired
    }

    pub fn replace_tail(&mut self, update: SearchUpdate) {
        let keep = self
            .matches()
            .partition_point(|item| item.start.line < update.from);
        self.matches.truncate(self.first + keep);
        self.matches.extend(update.result.matches);
        self.generation = update.result.generation;
        self.output_revision = update.result.output_revision;
        self.refresh_from = update.result.refresh_from;
    }
}

pub(super) struct SearchHighlights<'a> {
    pub line: i64,
    pub matches: &'a [SearchMatch],
    pub active: Option<&'a SearchMatch>,
}

struct TextCell {
    byte_end: usize,
    point: SelectionPoint,
    width: usize,
}

#[derive(Default)]
struct SearchText {
    text: String,
    positions: Vec<TextCell>,
}

impl SearchText {
    fn read(&mut self, terminal: &Emulator, lines: Range<i64>) -> usize {
        let grid = terminal.grid.grid();
        let mut complete = 0;
        for line in lines {
            let cells = terminal.history.cells(grid, line);
            let wraps = cells
                .last()
                .is_some_and(|cell| cell.flags.contains(Flags::WRAPLINE));
            let end = if wraps {
                cells.len()
            } else {
                content_end(cells)
            };
            for (column, cell) in cells[..end].iter().enumerate() {
                if cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                    continue;
                }
                let before = self.text.len();
                append_cell(&mut self.text, cell);
                if self.text.len() > before {
                    self.positions.push(TextCell {
                        byte_end: self.text.len(),
                        point: SelectionPoint { line, column },
                        width: 1 + usize::from(cell.flags.contains(Flags::WIDE_CHAR)),
                    });
                }
            }
            if !wraps {
                self.text.push('\n');
                complete = self.text.len();
            }
        }
        complete
    }

    fn append(&mut self, mut tail: Self) {
        let offset = self.text.len();
        self.text.push_str(&tail.text);
        for cell in &mut tail.positions {
            cell.byte_end += offset;
        }
        self.positions.append(&mut tail.positions);
    }

    fn find_matches(&self, regex: &Regex, end: usize, matches: &mut Vec<SearchMatch>) {
        for found in regex.find_iter(&self.text[..end]) {
            let start = &self.positions[self
                .positions
                .partition_point(|cell| cell.byte_end <= found.start())];
            let last = &self.positions[self
                .positions
                .partition_point(|cell| cell.byte_end < found.end())];
            matches.push(SearchMatch {
                start: start.point,
                end: SelectionPoint {
                    line: last.point.line,
                    column: last.point.column + last.width,
                },
            });
        }
    }

    fn discard_before(&mut self, byte: usize) {
        self.text.drain(..byte);
        self.positions
            .drain(..self.positions.partition_point(|cell| cell.byte_end <= byte));
        for cell in &mut self.positions {
            cell.byte_end -= byte;
        }
    }
}

impl Terminal {
    pub fn search_bounds(&self) -> Option<SearchBounds> {
        self.emulator.lock().search_bounds()
    }

    pub fn reveal_search_match(&self, revision: u64, item: SearchMatch) -> bool {
        let mut terminal = self.mutate();
        let Some(bounds) = terminal.search_bounds() else {
            return false;
        };
        if revision != bounds.revision || !bounds.lines.contains(&item.start.line) {
            return false;
        }
        let Emulator { grid, history, .. } = &mut *terminal;
        history.reveal(grid.grid(), item.start.line);
        true
    }

    pub fn search_output(
        &self,
        query: &str,
        case_sensitive: bool,
        revision: u64,
        refresh_from: Option<i64>,
        canceled: &AtomicBool,
    ) -> Option<SearchUpdate> {
        const BATCH_ROWS: i64 = 128;

        let regex = if query.is_empty() || query.contains(['\r', '\n']) {
            None
        } else {
            Some(literal_regex(query, case_sensitive).ok()?)
        };

        let mut screen = SearchText::default();
        let (screen_start, mut update) = {
            let terminal = self.emulator.lock();
            let bounds = terminal.search_bounds()?;
            if revision != bounds.revision {
                return None;
            }
            let first = bounds.lines.start;
            let stable_end = terminal
                .history
                .completed_history_end(terminal.grid.grid())
                .max(first);
            let from = refresh_from.unwrap_or(first).clamp(first, stable_end);
            // Overwriting a wide character can also change the previous row's wrap spacer.
            let screen_start = (terminal.history.origin - 1).max(from);
            if regex.is_some() {
                screen.read(&terminal, screen_start..bounds.lines.end);
            }
            let update = SearchUpdate {
                from,
                result: SearchResult {
                    generation: SearchResult::next_generation(),
                    revision,
                    output_revision: bounds.output_revision,
                    refresh_from: stable_end,
                    matches: Vec::new(),
                    first: 0,
                },
            };
            (screen_start, update)
        };
        let Some(regex) = regex else {
            return Some(update);
        };

        let mut history = SearchText::default();
        let mut next = update.from;
        while next < screen_start {
            if canceled.load(Ordering::Relaxed) {
                return None;
            }
            let complete = {
                let terminal = self.emulator.lock();
                let bounds = terminal.search_bounds()?;
                if revision != bounds.revision {
                    return None;
                }
                if next < bounds.lines.start {
                    next = bounds.lines.start;
                    history = SearchText::default();
                }
                let end = (next + BATCH_ROWS).min(screen_start);
                let complete = history.read(&terminal, next..end);
                next = end;
                complete
            };
            if complete > 0 {
                history.find_matches(&regex, complete, &mut update.result.matches);
                history.discard_before(complete);
            }
        }
        if canceled.load(Ordering::Relaxed) {
            return None;
        }
        // A wrapped line can start in history and end on the live screen.
        if !history.text.is_empty() {
            history.append(screen);
            screen = history;
        }
        screen.find_matches(&regex, screen.text.len(), &mut update.result.matches);
        Some(update)
    }
}

impl Emulator {
    fn search_bounds(&self) -> Option<SearchBounds> {
        let grid = self.grid.grid();
        (!self.grid.mode().contains(TermMode::ALT_SCREEN)).then(|| SearchBounds {
            revision: self.search_revision,
            output_revision: self.output_revision,
            lines: self.history.first(grid)..self.history.origin + grid.screen_lines() as i64,
        })
    }
}
