use std::ops::Range;
use std::sync::LazyLock;

use alacritty_terminal::grid::{Dimensions, Grid};
use alacritty_terminal::index::Line;
use alacritty_terminal::term::cell::{Cell, Flags};
use regex_automata::meta::Regex;

use super::highlight;
use super::history::History;
use super::paint::{append_cell, content_end};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SelectionPoint {
    pub line: i64,
    pub column: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum MouseSelection {
    Word(SelectionPoint),
    Line(i64),
}

#[derive(Default)]
pub(super) struct Selection {
    pub revision: u64,
    pub command_input_end: Option<SelectionPoint>,
    pub command_caret: Option<SelectionPoint>,
    endpoints: Option<(SelectionPoint, SelectionPoint)>,
}

impl Selection {
    pub fn reset(&mut self) {
        self.endpoints = None;
        self.command_input_end = None;
        self.command_caret = None;
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn endpoints(&self) -> Option<(SelectionPoint, SelectionPoint)> {
        self.endpoints
    }

    pub fn select_command(
        &mut self,
        anchor: SelectionPoint,
        end: SelectionPoint,
        input_end: SelectionPoint,
    ) {
        self.reset();
        self.command_input_end = Some(input_end);
        self.command_caret = Some(anchor.max(end));
        self.endpoints = Some((anchor, end));
    }

    pub fn select_mouse(&mut self, selection: MouseSelection, rows: Rows<'_>) {
        self.command_caret = None;
        self.endpoints = match selection {
            MouseSelection::Word(point) => rows.word(point),
            MouseSelection::Line(line) => rows.logical_line(line),
        };
    }

    pub fn update(&mut self, mut point: SelectionPoint, rows: Rows<'_>, extend: bool) {
        if !rows.lines.contains(&point.line) {
            return;
        }
        let cells = rows.cells(point.line);
        point.column = point.column.min(rows.grid.columns());
        if cells
            .get(point.column)
            .is_some_and(|cell| cell.flags.contains(Flags::WIDE_CHAR_SPACER))
        {
            point.column += 1;
        }
        if extend {
            if let Some((_, end)) = &mut self.endpoints {
                *end = point;
            }
        } else {
            self.command_input_end = None;
            self.command_caret = None;
            self.endpoints = Some((point, point));
        }
    }

    pub fn cells(&self, rows: &Rows<'_>) -> Option<SelectedCells> {
        let (anchor, end) = self.endpoints?;
        let start = anchor.min(end);
        let end = anchor.max(end);
        (start != end && rows.lines.contains(&start.line) && rows.lines.contains(&end.line))
            .then_some(SelectedCells { start, end })
    }

    pub fn text(&self, rows: Rows<'_>) -> Option<String> {
        let selected = self.cells(&rows)?;
        let mut text = String::new();
        let mut last_content_end = 0;
        let mut line = selected.start.line;
        while line <= selected.end.line {
            let cells = rows.cells(line);
            if let Some(range) = selected.columns(line, content_end(cells)) {
                let before = text.len();
                for cell in &cells[range] {
                    if !cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                        append_cell(&mut text, cell);
                    }
                }
                if text.len() > before {
                    last_content_end = text.len();
                }
            }
            let next = rows
                .history
                .map_or(line + 1, |history| history.next_visible(line + 1));
            if !text.is_empty()
                && next <= selected.end.line
                && (next != line + 1
                    || !cells
                        .last()
                        .is_some_and(|cell| cell.flags.contains(Flags::WRAPLINE)))
            {
                text.push('\n');
            }
            line = next;
        }
        // Preserve line breaks between copied cells, and discard trailing grid rows.
        text.truncate(last_content_end);
        (!text.is_empty()).then_some(text)
    }
}

pub(super) struct SelectedCells {
    pub start: SelectionPoint,
    pub end: SelectionPoint,
}

impl SelectedCells {
    pub fn columns(&self, line: i64, columns: usize) -> Option<Range<usize>> {
        if !(self.start.line..=self.end.line).contains(&line) {
            return None;
        }
        let start = if line == self.start.line {
            self.start.column
        } else {
            0
        };
        let end = if line == self.end.line {
            self.end.column.min(columns)
        } else {
            columns
        };
        (start < end).then_some(start..end)
    }
}

pub(super) struct Rows<'a> {
    grid: &'a Grid<Cell>,
    history: Option<&'a History>,
    origin: i64,
    lines: Range<i64>,
}

pub(super) struct MappedText {
    pub text: String,
    pub clicked: usize,
    positions: Vec<(usize, SelectionPoint)>,
}

impl MappedText {
    pub fn span(&self, range: Range<usize>) -> (SelectionPoint, SelectionPoint) {
        let start = self
            .positions
            .partition_point(|&(end, _)| end <= range.start);
        let last = self.positions.partition_point(|&(end, _)| end < range.end);
        (self.positions[start].1, self.positions[last].1)
    }
}

impl<'a> Rows<'a> {
    pub fn new(grid: &'a Grid<Cell>, history: Option<&'a History>) -> Self {
        let origin = history.map_or(1, |history| history.origin);
        let first = history.map_or(origin, |history| history.first(grid));
        Self {
            grid,
            history,
            origin,
            lines: first..origin + grid.screen_lines() as i64,
        }
    }

    pub fn cells(&self, line: i64) -> &[Cell] {
        if let Some(history) = self.history {
            history.cells(self.grid, line)
        } else {
            &self.grid[Line((line - self.origin) as i32)][..]
        }
    }

    fn word(&self, mut point: SelectionPoint) -> Option<(SelectionPoint, SelectionPoint)> {
        if !self.lines.contains(&point.line) {
            return None;
        }
        let cells = self.cells(point.line);
        if point.column >= content_end(cells) {
            return None;
        }
        if cells[point.column].flags.contains(Flags::WIDE_CHAR_SPACER) {
            point.column = point.column.checked_sub(1)?;
        }
        let cell = &cells[point.column];
        if cell.c.is_whitespace()
            || cell
                .flags
                .intersects(Flags::HIDDEN | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            return None;
        }
        let (start, last) = self
            .structured_word(point)
            .unwrap_or_else(|| self.word_span(point, word_cell));
        let mut end = last.column + 1;
        if self
            .cells(last.line)
            .get(end)
            .is_some_and(|next| next.flags.contains(Flags::WIDE_CHAR_SPACER))
        {
            end += 1;
        }
        Some((
            start,
            SelectionPoint {
                line: last.line,
                column: end,
            },
        ))
    }

    fn word_span(
        &self,
        point: SelectionPoint,
        mut include: impl FnMut(&Cell) -> bool,
    ) -> (SelectionPoint, SelectionPoint) {
        let mut start = point;
        let mut last = point;
        if include(&self.cells(point.line)[point.column]) {
            while let Some(previous) = self.adjacent_character(start, Self::previous_cell)
                && include(&self.cells(previous.line)[previous.column])
            {
                start = previous;
            }
            while let Some(next) = self.adjacent_character(last, Self::next_cell)
                && include(&self.cells(next.line)[next.column])
            {
                last = next;
            }
        }
        (start, last)
    }

    fn structured_word(&self, point: SelectionPoint) -> Option<(SelectionPoint, SelectionPoint)> {
        // Bound the temporary map even for a single, very long wrapped log record.
        const MAX_CELLS: usize = 4096;
        let mut count = 0;
        let mut separator = false;
        let (current, last) = self.word_span(point, |cell| {
            if !word_cell(cell) {
                if cell.flags.contains(Flags::HIDDEN)
                    || !matches!(cell.c, '.' | ':' | '/' | '\\' | '[' | ']')
                {
                    return false;
                }
                separator = true;
            }
            count += 1;
            count <= MAX_CELLS
        });
        if count > MAX_CELLS {
            return None;
        }
        if !separator || current == last {
            return Some((current, last));
        }

        let mapped = self.mapped_text(point, current, last, count)?;
        Some(mapped.span(structured_range(&mapped.text, mapped.clicked)?))
    }

    pub fn link_text(&self, mut point: SelectionPoint) -> Option<MappedText> {
        if !self.lines.contains(&point.line) {
            return None;
        }
        let cells = self.cells(point.line);
        if cells
            .get(point.column)?
            .flags
            .contains(Flags::WIDE_CHAR_SPACER)
        {
            point.column = point.column.checked_sub(1)?;
        }
        if cells[point.column]
            .flags
            .intersects(Flags::HIDDEN | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            return None;
        }
        let (first, before) = self.link_edge(point, Self::previous_cell)?;
        let (last, after) = self.link_edge(point, Self::next_cell)?;
        self.mapped_text(point, first, last, before + 1 + after)
    }

    fn link_edge(
        &self,
        mut point: SelectionPoint,
        step: fn(&Self, SelectionPoint) -> Option<SelectionPoint>,
    ) -> Option<(SelectionPoint, usize)> {
        // Preserve context on ordinary lines. In a long record stop at a delimiter,
        // never in the middle of a path or URL just because the scan budget ran out.
        const RADIUS: usize = 2048;
        const MAX_TOKEN: usize = 4096;
        let mut boundary = None;
        for distance in 0..MAX_TOKEN {
            let Some(next) = self.adjacent_character(point, step) else {
                return Some((point, distance));
            };
            let cell = &self.cells(next.line)[next.column];
            if cell.flags.contains(Flags::HIDDEN) {
                return Some((point, distance));
            }
            if (cell.c.is_whitespace()
                && self
                    .adjacent_character(next, Self::previous_cell)
                    .is_none_or(|prev| self.cells(prev.line)[prev.column].c != '\\'))
                || matches!(cell.c, '<' | '>' | '。' | '；' | '，')
            {
                boundary = Some((point, distance));
            } else if matches!(cell.c, '"' | '\'' | '`') && boundary.is_none() {
                boundary = Some((next, distance + 1));
            }
            if distance >= RADIUS && boundary.is_some() {
                break;
            }
            point = next;
        }
        boundary
    }

    fn mapped_text(
        &self,
        point: SelectionPoint,
        mut current: SelectionPoint,
        last: SelectionPoint,
        count: usize,
    ) -> Option<MappedText> {
        // Map UTF-8 byte ranges back to cells, including soft wraps and wide glyphs.
        let mut text = String::with_capacity(count);
        let mut positions = Vec::with_capacity(count);
        let mut clicked = 0;
        loop {
            if current == point {
                clicked = text.len();
            }
            append_cell(&mut text, &self.cells(current.line)[current.column]);
            positions.push((text.len(), current));
            if current == last {
                break;
            }
            current = self.adjacent_character(current, Self::next_cell)?;
        }
        Some(MappedText {
            text,
            clicked,
            positions,
        })
    }

    fn adjacent_character(
        &self,
        mut point: SelectionPoint,
        step: fn(&Self, SelectionPoint) -> Option<SelectionPoint>,
    ) -> Option<SelectionPoint> {
        while let Some(next) = step(self, point) {
            if !self.cells(next.line)[next.column]
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                return Some(next);
            }
            point = next;
        }
        None
    }

    fn logical_line(&self, line: i64) -> Option<(SelectionPoint, SelectionPoint)> {
        if !self.lines.contains(&line) {
            return None;
        }
        let mut start = SelectionPoint { line, column: 0 };
        while let Some(previous) = self.previous_cell(start) {
            start.line = previous.line;
        }
        let mut last = line;
        loop {
            let column = self.cells(last).len().saturating_sub(1);
            let Some(next) = self.next_cell(SelectionPoint { line: last, column }) else {
                break;
            };
            last = next.line;
        }
        let end = SelectionPoint {
            line: last,
            column: content_end(self.cells(last)),
        };
        (start < end).then_some((start, end))
    }

    fn previous_cell(&self, point: SelectionPoint) -> Option<SelectionPoint> {
        if let Some(column) = point.column.checked_sub(1) {
            return Some(SelectionPoint {
                line: point.line,
                column,
            });
        }
        let line = point.line - 1;
        if !self.lines.contains(&line)
            || self
                .history
                .is_some_and(|history| history.next_visible(line) != line)
        {
            return None;
        }
        let cells = self.cells(line);
        cells
            .last()
            .filter(|cell| cell.flags.contains(Flags::WRAPLINE))
            .map(|_| SelectionPoint {
                line,
                column: cells.len() - 1,
            })
    }

    fn next_cell(&self, point: SelectionPoint) -> Option<SelectionPoint> {
        let cells = self.cells(point.line);
        let column = point.column + 1;
        if column < cells.len() {
            return Some(SelectionPoint {
                line: point.line,
                column,
            });
        }
        let line = point.line + 1;
        (cells
            .last()
            .is_some_and(|cell| cell.flags.contains(Flags::WRAPLINE))
            && self.lines.contains(&line)
            && self
                .history
                .is_none_or(|history| history.next_visible(line) == line)
            && !self.cells(line).is_empty())
        .then_some(SelectionPoint { line, column: 0 })
    }
}

fn word_cell(cell: &Cell) -> bool {
    !cell.flags.contains(Flags::HIDDEN)
        && (cell.c.is_alphanumeric() || matches!(cell.c, '_' | '-' | '~' | '$' | '%' | '+' | '#'))
}

fn structured_range(text: &str, clicked: usize) -> Option<Range<usize>> {
    if (text.contains(':') || text.bytes().any(|b| b.is_ascii_digit()))
        && let Some(address) = highlight::address_at(text, clicked)
    {
        return Some(address);
    }

    // Colons and brackets delimit log fields, except for a Windows drive prefix.
    static PATH_OR_CLASS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?:\b[A-Za-z]:)?[^:\[\]]*[/\\][^:\[\]]*",
            r"|[A-Za-z_$][A-Za-z0-9_$]*(?:\.[A-Za-z_$][A-Za-z0-9_$]*)+",
        ))
        .expect("valid path or qualified name pattern")
    });
    PATH_OR_CLASS.find_iter(text).find_map(|found| {
        let value = text[found.range()].trim_end_matches('.');
        let range = found.start()..found.start() + value.len();
        range.contains(&clicked).then_some(range)
    })
}
