use std::ops::Range;

use alacritty_terminal::grid::{Dimensions, Grid};
use alacritty_terminal::index::Line;
use alacritty_terminal::term::cell::{Cell, Flags};

use super::history::History;
use super::paint::{append_cell, content_end};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SelectionPoint {
    pub line: i64,
    pub column: usize,
}

#[derive(Default)]
pub(super) struct Selection {
    pub revision: u64,
    endpoints: Option<(SelectionPoint, SelectionPoint)>,
}

impl Selection {
    pub fn reset(&mut self) {
        self.endpoints = None;
        self.revision = self.revision.wrapping_add(1);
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
        let mut line = selected.start.line;
        while line <= selected.end.line {
            let cells = rows.cells(line);
            if let Some(range) = selected.columns(line, cells.len()) {
                let end = content_end(cells).min(range.end);
                if let Some(cells) = cells.get(range.start..end) {
                    for cell in cells {
                        if !cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                            append_cell(&mut text, cell);
                        }
                    }
                }
            }
            let next = rows
                .history
                .map_or(line + 1, |history| history.next_visible(line + 1));
            if next <= selected.end.line
                && (next != line + 1
                    || !cells
                        .last()
                        .is_some_and(|cell| cell.flags.contains(Flags::WRAPLINE)))
            {
                text.push('\n');
            }
            line = next;
        }
        Some(text)
    }
}

pub(super) struct SelectedCells {
    start: SelectionPoint,
    end: SelectionPoint,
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
            self.end.column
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
}
