use std::collections::VecDeque;
use std::sync::Arc;

use alacritty_terminal::grid::{Dimensions, Grid, Scroll};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};

use super::{
    GRID_HISTORY_LIMIT, ScrollPosition, SelectionPoint, WindowsShell,
    paint::{append_cell, content_end},
};
use super::{listing::Listing, undo};

const HISTORY_LINES: usize = 20_000;

pub(super) struct ObservedPrompt {
    pub directory: Option<super::Directory>,
    pub ran_mkdir: bool,
    pub submitted_command: Option<String>,
    pub had_output: bool,
    pub prompt_chars: usize,
}

#[derive(Clone, Copy)]
struct ScrollAnchor {
    line: i64,
    new_output: bool,
}

pub(super) struct History {
    pub origin: i64,
    local_shell: Option<WindowsShell>,
    archived: VecDeque<Box<[Cell]>>,
    top: Option<ScrollAnchor>,
    first_number: i64,
    // Each entry is the physical row immediately after a complete history line.
    history_ends: VecDeque<i64>,
    primary_history_size: Option<usize>,
    prompt: Option<Prompt>,
    pending: Option<Command>,
    paste_prompt: Option<PromptStyle>,
    blocks: VecDeque<Output>,
    folded: Vec<FoldedRange>,
    prompts: VecDeque<(i64, usize)>,
    // A directory change applies to subsequent output until the next change.
    directories: VecDeque<(i64, Option<Arc<[u8]>>)>,
}

impl History {
    pub fn new(local_shell: Option<WindowsShell>) -> Self {
        Self {
            origin: 1,
            local_shell,
            archived: VecDeque::new(),
            top: None,
            first_number: 1,
            history_ends: VecDeque::new(),
            primary_history_size: None,
            prompt: None,
            pending: None,
            paste_prompt: None,
            blocks: VecDeque::new(),
            folded: Vec::new(),
            prompts: VecDeque::new(),
            directories: VecDeque::new(),
        }
    }

    pub fn first(&self, grid: &Grid<Cell>) -> i64 {
        self.origin - (self.archived.len() + grid.history_size()) as i64
    }

    pub fn completed_history_end(&self, grid: &Grid<Cell>) -> i64 {
        self.history_ends
            .back()
            .copied()
            .unwrap_or_else(|| self.first(grid))
    }

    pub fn cells<'a>(&'a self, grid: &'a Grid<Cell>, line: i64) -> &'a [Cell] {
        let first_live = self.origin - grid.history_size() as i64;
        if line < first_live {
            &self.archived[(line - self.first(grid)) as usize]
        } else {
            &grid[Line((line - self.origin) as i32)][..]
        }
    }

    pub fn compact(&mut self, grid: &mut Grid<Cell>, synchronized: bool) {
        const RECENT_ROWS: usize = 2_000;
        const ARCHIVE_BATCH: usize = 256;

        self.trim(grid);
        self.prune(self.first(grid));

        // A pending synchronized update may flip to the alternate screen after restoration.
        if synchronized && self.archived.is_empty() {
            return;
        }

        let live = grid.history_size();
        if live < RECENT_ROWS + ARCHIVE_BATCH {
            return;
        }

        let blank = Cell::default();
        for line in -(live as i32)..-(RECENT_ROWS as i32) {
            let cells = &grid[Line(line)][..];
            // Styled blanks and wrap markers must survive compaction too.
            let end = cells
                .iter()
                .rposition(|cell| *cell != blank)
                .map_or(0, |index| index + 1);
            self.archived.push_back(cells[..end].into());
        }
        Self::shrink_grid(grid, RECENT_ROWS);
    }

    fn trim(&mut self, grid: &mut Grid<Cell>) {
        let expired = self.history_ends.len().saturating_sub(HISTORY_LINES);
        if expired == 0 {
            return;
        }

        let rows = (self.history_ends[expired - 1] - self.first(grid)) as usize;
        self.history_ends.drain(..expired);
        self.first_number += expired as i64;

        let archived = rows.min(self.archived.len());
        self.archived.drain(..archived);
        if rows > archived {
            let live = grid.history_size() - (rows - archived);
            Self::shrink_grid(grid, live);
        }
    }

    fn shrink_grid(grid: &mut Grid<Cell>, rows: usize) {
        grid.update_history(rows);
        grid.update_history(GRID_HISTORY_LIMIT);
    }

    pub fn restore(&mut self, grid: &mut Grid<Cell>) {
        if self.archived.is_empty() {
            return;
        }

        // Restore the original width and row order before the terminal reflows the grid.
        let total = grid.history_size() + self.archived.len();
        grid.update_history(total);
        grid.initialize_all();
        grid.update_history(GRID_HISTORY_LIMIT);
        for (index, cells) in self.archived.drain(..).enumerate() {
            let line = Line(index as i32 - total as i32);
            grid[line][..Column(cells.len())].clone_from_slice(&cells);
        }
    }

    pub fn advance(&mut self, grid: &Grid<Cell>, before: usize, pinned: usize, cursor_moved: bool) {
        let after = grid.history_size();
        if before > 0 && (after < before || pinned == 0) {
            self.archived.clear();
            self.first_number += self.history_ends.len() as i64;
            self.history_ends.clear();
            self.reset_anchors();
            self.origin += after as i64;
            self.record_history_ends(grid, after);
            return;
        }

        let added = after - before;
        let scrolled = if after == GRID_HISTORY_LIMIT {
            added.max(pinned.saturating_sub(1))
        } else {
            added
        };
        if let Some(top) = &mut self.top {
            // Ignore control-only updates such as color changes while browsing history.
            top.new_output |= scrolled > 0 || cursor_moved;
        }
        self.origin += scrolled as i64;
        if scrolled > added {
            // The native grid discarded rows at its physical indexing limit.
            self.archived.clear();
            let first = self.first(grid);
            let expired = self.history_ends.partition_point(|&end| end <= first);
            self.history_ends.drain(..expired);
            self.first_number += expired as i64;
        }
        self.record_history_ends(grid, scrolled.min(after));
    }

    fn record_history_ends(&mut self, grid: &Grid<Cell>, rows: usize) {
        let origin = self.origin;
        self.history_ends.extend(
            (-(rows as i32)..0)
                .filter(|&line| !wraps(&grid[Line(line)][..]))
                .map(|line| origin + i64::from(line) + 1),
        );
    }

    fn prune(&mut self, first: i64) {
        while self
            .directories
            .get(1)
            .is_some_and(|(line, _)| *line <= first)
        {
            self.directories.pop_front();
        }
        if let Some((line, _)) = self.directories.front_mut() {
            *line = (*line).max(first);
        }
        while self.prompts.front().is_some_and(|&(line, _)| line < first) {
            self.prompts.pop_front();
        }
        let mut folds_expired = false;
        while self
            .blocks
            .front()
            .is_some_and(|block| block.heading < first)
        {
            folds_expired |= self.blocks.pop_front().is_some_and(|block| block.collapsed);
        }
        if folds_expired {
            self.rebuild_folds();
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|command| command.prompt.line < first)
        {
            self.pending = None;
        }
        if self
            .prompt
            .as_ref()
            .is_some_and(|prompt| prompt.line < first)
        {
            self.prompt = None;
        }
    }

    pub fn resize(&mut self, grid: &Grid<Cell>, before: usize, previous_rows: Option<LogicalRows>) {
        let after = grid.history_size();
        self.origin += after as i64 - before as i64;
        if let Some(previous) = previous_rows {
            let rows = LogicalRows::new(grid, self.origin);
            self.history_ends.clear();
            self.history_ends.extend(
                rows.starts
                    .iter()
                    .copied()
                    .skip(1)
                    .take_while(|&line| line <= self.origin),
            );
            let remap = |line| previous.remap(line, &rows);
            self.top = self.top.and_then(|top| {
                Some(ScrollAnchor {
                    line: remap(top.line)?,
                    ..top
                })
            });
            self.prompts.retain_mut(|(line, _)| {
                if let Some(mapped) = remap(*line) {
                    *line = mapped;
                    true
                } else {
                    false
                }
            });
            self.directories.retain_mut(|(line, _)| {
                if let Some(mapped) = remap(*line) {
                    *line = mapped;
                    true
                } else {
                    false
                }
            });
            self.prompt = self.prompt.take().and_then(|mut prompt| {
                prompt.line = remap(prompt.line)?;
                Some(prompt)
            });
            self.pending = self.pending.take().and_then(|mut command| {
                command.prompt.line = remap(command.prompt.line)?;
                command.last_input = remap(command.last_input)?;
                Some(command)
            });
            self.blocks.retain_mut(|block| {
                let (Some(heading), Some(output), Some(end)) =
                    (remap(block.heading), remap(block.output), remap(block.end))
                else {
                    return false;
                };
                if heading >= output || output >= end {
                    return false;
                }
                block.heading = heading;
                block.output = output;
                block.end = end;
                true
            });
            self.rebuild_folds();
        } else if after > before {
            self.record_history_ends(grid, after - before);
        } else {
            let end = self
                .history_ends
                .partition_point(|&line| line <= self.origin);
            self.history_ends.truncate(end);
        }
        self.resume_if_at_bottom(grid);
    }

    pub fn reset_anchors(&mut self) {
        self.top = None;
        self.prompt = None;
        self.pending = None;
        self.blocks.clear();
        self.folded.clear();
        self.prompts.clear();
        self.directories.clear();
    }

    pub fn clear_screen(&mut self) {
        let origin = self.origin;
        self.top = None;
        self.prompt = None;
        self.pending = None;
        self.blocks.retain(|block| block.end <= origin);
        self.rebuild_folds();
        self.prompts.retain(|&(line, _)| line < origin);
        let current = self.directories.back().and_then(|(_, path)| path.clone());
        self.record_directory(origin, current);
    }

    pub fn end_session(&mut self, grid: &mut Grid<Cell>) {
        // Scroll the occupied part of the primary screen into searchable history.
        // A new shell must not inherit an unfinished prompt or a pending paste.
        grid.cursor = Default::default();
        grid.saved_cursor = Default::default();
        let before = grid.history_size();
        grid.clear_viewport();
        self.advance(grid, before, 1, false);
        self.clear_screen();
        self.stop_paste_wait();
        self.record_directory(self.origin, None);
        self.compact(grid, false);
    }

    pub fn record_directory(&mut self, line: i64, path: Option<Arc<[u8]>>) {
        while self
            .directories
            .back()
            .is_some_and(|(start, _)| *start >= line)
        {
            self.directories.pop_back();
        }
        if self.directories.back().and_then(|(_, old)| old.as_deref()) != path.as_deref() {
            self.directories.push_back((line, path));
        }
    }

    pub fn directory_at(&self, line: i64) -> Option<Arc<[u8]>> {
        let end = self
            .directories
            .partition_point(|(start, _)| *start <= line);
        self.directories.get(end.checked_sub(1)?)?.1.clone()
    }

    pub fn is_local(&self) -> bool {
        self.local_shell.is_some()
    }

    pub fn restart_numbering(&mut self) {
        self.first_number = 1;
    }

    pub fn screen_numbers(&self, grid: &Grid<Cell>) -> Vec<i64> {
        let mut next = self.first_number + self.history_ends.len() as i64;
        (0..grid.screen_lines() as i32)
            .map(|line| {
                let number = next;
                next += i64::from(!wraps(&grid[Line(line)][..]));
                number
            })
            .collect()
    }

    pub fn number(&self, line: i64, screen_numbers: &[i64]) -> i64 {
        if line >= self.origin {
            screen_numbers[(line - self.origin) as usize]
        } else {
            self.first_number + self.history_ends.partition_point(|&end| end <= line) as i64
        }
    }

    pub fn is_continuation(&self, grid: &Grid<Cell>, line: i64) -> bool {
        line > self.first(grid) && wraps(self.cells(grid, line - 1))
    }

    pub fn enter_alternate(&mut self, primary_history_size: usize) {
        self.top = None;
        self.primary_history_size = Some(primary_history_size);
    }

    pub fn leave_alternate(&mut self, grid: &Grid<Cell>) {
        let after = grid.history_size();
        let before = self.primary_history_size.take().unwrap_or(after);
        self.origin += after as i64 - before as i64;
        // The primary screen may have been reflowed while the alternate screen was active.
        self.history_ends.clear();
        self.record_history_ends(grid, after);
    }

    pub fn has_prompt(&self) -> bool {
        self.prompt.is_some()
    }

    pub fn shell_prompt_for_restore(&self, directory_reported: bool) -> bool {
        // Fixed prompts also include arbitrary interactive programs ending
        // in '>'. Only accept a recognizable shell prompt on reconnect.
        match self.prompt.as_ref().map(|prompt| &prompt.style) {
            Some(PromptStyle::HostPath(..) | PromptStyle::Bracketed(..)) => true,
            Some(PromptStyle::Fixed(text)) => {
                matches!(text.as_str(), "$" | "#" | "%" | "❯")
                    || (directory_reported && text.ends_with(['$', '#', '%', '❯']))
            }
            _ => false,
        }
    }

    pub fn at_prompt(&self, grid: &Grid<Cell>) -> bool {
        let cursor = grid.cursor.point;
        let line = self.origin + cursor.line.0 as i64;
        self.prompt
            .as_ref()
            .is_some_and(|prompt| prompt.line == line)
            && self.prompt_end(line) == Some(cursor.column.0)
            && grid[cursor.line][..][cursor.column.0..].iter().all(|cell| {
                cell.c == ' '
                    && cell
                        .zerowidth()
                        .is_none_or(|characters| characters.is_empty())
            })
    }

    pub fn windows_shell(&self) -> Option<WindowsShell> {
        self.windows_shell_for(&self.prompt.as_ref()?.style)
    }

    fn windows_shell_for(&self, style: &PromptStyle) -> Option<WindowsShell> {
        match style {
            PromptStyle::Windows(false) => Some(WindowsShell::Cmd),
            PromptStyle::Windows(true) => Some(WindowsShell::PowerShell),
            PromptStyle::Fixed(_) => self.local_shell,
            _ => None,
        }
    }

    pub fn at_cmd_continuation(&self, grid: &Grid<Cell>) -> bool {
        const PROMPT: &str = "More?";
        let Some(command) = &self.pending else {
            return false;
        };
        let cursor = grid.cursor.point;
        let line = self.origin + i64::from(cursor.line.0);
        if self.windows_shell_for(&command.prompt.style) != Some(WindowsShell::Cmd)
            || line <= command.last_input
            || command.last_input < self.first(grid)
            || (cursor.column.0 != PROMPT.len() && cursor.column.0 != PROMPT.len() + 1)
        {
            return false;
        }
        let first_unwrapped = (command.last_input..line).find(|&row| !wraps(self.cells(grid, row)));
        if first_unwrapped != Some(line - 1) {
            return false;
        }
        let row = &grid[cursor.line][..];
        row.get(..PROMPT.len())
            .is_some_and(|cells| cells.iter().map(|cell| cell.c).eq(PROMPT.chars()))
            && row[PROMPT.len()..]
                .iter()
                .all(|cell| cell.c == ' ' && cell.zerowidth().is_none_or(|marks| marks.is_empty()))
    }

    pub fn is_scrolled(&self) -> bool {
        self.top.is_some()
    }

    pub fn has_new_output(&self) -> bool {
        self.top.is_some_and(|top| top.new_output)
    }

    pub fn editable_input<'a>(
        &'a self,
        grid: &'a Grid<Cell>,
        command_end: Option<SelectionPoint>,
    ) -> Option<EditableInput<'a>> {
        let prompt = self.prompt.as_ref()?;
        let start = SelectionPoint {
            line: prompt.line,
            column: self.prompt_end(prompt.line)?,
        };
        let cursor = SelectionPoint {
            line: self.origin + grid.cursor.point.line.0 as i64,
            column: grid.cursor.point.column.0 + usize::from(grid.cursor.input_needs_wrap),
        };
        if start.line < self.first(grid) || cursor < start {
            return None;
        }
        let prompt_cells = self.cells(grid, start.line).get(..start.column)?;
        let mut prompt_text = String::with_capacity(start.column);
        for cell in prompt_cells {
            append_cell(&mut prompt_text, cell);
        }
        if PromptStyle::read(&prompt_text).as_ref() != Some(&prompt.style) {
            return None;
        }
        let last_grid_line = self.origin + grid.screen_lines() as i64 - 1;
        let last = (start.line..last_grid_line)
            .find(|&line| !wraps(self.cells(grid, line)))
            .unwrap_or(last_grid_line);
        if last < cursor.line {
            return None;
        }
        let cells = self.cells(grid, last);
        let cursor_end = if last == cursor.line {
            cursor.column
        } else {
            0
        };
        // The cursor may have moved left across trailing spaces during selection.
        let known_end = command_end
            .filter(|point| point.line == last && point.column <= cells.len())
            .map_or(0, |point| point.column);
        let end = SelectionPoint {
            line: last,
            column: content_end(cells).max(cursor_end).max(known_end),
        };
        (start <= end).then_some(EditableInput {
            history: self,
            grid,
            start,
            end,
            cursor,
            native_undo: self.windows_shell_for(&prompt.style) == Some(WindowsShell::PowerShell),
        })
    }

    pub fn cancel_prompt(&mut self) {
        self.prompt = None;
        if let Some(command) = &mut self.pending {
            command.record_after_prompt = false;
        }
    }

    pub fn stop_paste_wait(&mut self) {
        self.paste_prompt = None;
    }

    pub fn submit(
        &mut self,
        grid: &Grid<Cell>,
        wait_for_paste: bool,
        cmd_start: Option<i64>,
        record_after_prompt: bool,
    ) {
        self.paste_prompt = None;
        if let Some(prompt) = self.prompt.take() {
            // The submitted line can leave scrollback before a long-running command finishes.
            if wait_for_paste {
                self.paste_prompt = Some(prompt.style.clone());
            }
            let last_input = cmd_start.unwrap_or(self.origin + grid.cursor.point.line.0 as i64);
            if last_input >= prompt.line {
                self.pending = Some(Command {
                    prompt,
                    last_input,
                    record_after_prompt,
                });
            }
        } else if let Some(command) = &mut self.pending {
            // A second submission before a new prompt can be part of a continuation.
            command.record_after_prompt = false;
        }
    }

    pub fn continue_cmd(&mut self, grid: &Grid<Cell>) {
        if let Some(command) = &mut self.pending {
            command.last_input = self.origin + i64::from(grid.cursor.point.line.0);
        }
    }

    pub fn submitted_clear(&self, grid: &Grid<Cell>) -> bool {
        let Some(command) = &self.pending else {
            return false;
        };
        let Some(start) = self.prompt_end(command.prompt.line) else {
            return false;
        };
        let end = self.origin + grid.screen_lines() as i64;
        is_clear_command(
            &command.input(grid, self, start, end),
            self.windows_shell_for(&command.prompt.style),
        )
    }

    pub fn observe_prompt(&mut self, grid: &Grid<Cell>) -> Option<ObservedPrompt> {
        if self.prompt.is_some() {
            return None;
        }
        let cursor = grid.cursor.point;
        let line = self.origin + cursor.line.0 as i64;
        if self
            .pending
            .as_ref()
            .is_some_and(|command| line <= command.last_input)
        {
            return None;
        }
        let cells = &grid[cursor.line][..];
        let end = cursor.column.0;
        if end == 0
            || end > 256
            || cells.get(end - 1).is_none_or(|cell| {
                !matches!(cell.c, ' ' | '>')
                    && !(self.local_shell.is_some() && matches!(cell.c, '$' | '#' | '%' | '❯'))
            })
        {
            return None;
        }
        let mut text = String::with_capacity(end);
        for cell in &cells[..end] {
            append_cell(&mut text, cell);
        }
        let style = PromptStyle::read(&text)?;
        let local_prompt = self.local_shell.is_some()
            && self.windows_shell_for(&style) == self.local_shell
            && content_end(cells) <= end;
        if cells[end - 1].c != ' ' && !matches!(style, PromptStyle::Windows(_)) && !local_prompt {
            return None;
        }
        if self.local_shell == Some(WindowsShell::PowerShell)
            && matches!(&style, PromptStyle::Fixed(text) if text == ">>")
        {
            return None;
        }
        let expected = self
            .paste_prompt
            .as_ref()
            .or_else(|| self.pending.as_ref().map(|command| &command.prompt.style));
        if expected.is_some_and(|expected| {
            let same_local_shell = self.paste_prompt.is_none()
                && local_prompt
                && self.windows_shell_for(expected) == self.local_shell;
            expected != &style && !same_local_shell
        }) {
            return None;
        }
        self.paste_prompt = None;
        let mut ran_mkdir = false;
        let mut submitted_command = None;
        let mut had_output = false;
        if let Some(command) = self.pending.take() {
            let mut listing = None;
            if let Some(start) = self.prompt_end(command.prompt.line) {
                let text = command.input(grid, self, start, line);
                ran_mkdir = Command::ran_mkdir(&text);
                if !self.is_local() {
                    listing = Listing::parse(text.trim_ascii(), || {
                        self.directory_at(command.prompt.line)
                    })
                    .map(Arc::new);
                }
                if command.record_after_prompt {
                    submitted_command = Some(text);
                }
            }
            let mut output = command.last_input + 1;
            while output < line && wraps(self.cells(grid, output - 1)) {
                output += 1;
            }
            if output < line {
                had_output = true;
                self.blocks.push_back(Output {
                    heading: command.prompt.line,
                    output,
                    end: line,
                    listing,
                    collapsed: false,
                });
            }
        }
        match self.prompts.binary_search_by_key(&line, |&(row, _)| row) {
            Ok(index) => self.prompts[index].1 = end,
            Err(index) => self.prompts.insert(index, (line, end)),
        }
        let directory = if self.is_local() {
            let path = match &style {
                PromptStyle::Windows(powershell) => text
                    .trim_end()
                    .strip_prefix(if *powershell { "PS " } else { "" })
                    .and_then(|p| p.strip_suffix('>')),
                _ => None,
            };
            self.record_directory(line, path.map(|path| Arc::from(path.as_bytes())));
            None
        } else {
            style.directory(&text)
        };
        self.prompt = Some(Prompt { line, style });
        Some(ObservedPrompt {
            directory,
            ran_mkdir,
            submitted_command,
            had_output,
            prompt_chars: text.chars().filter(|&c| c != ' ').count(),
        })
    }

    pub fn prompt_end(&self, line: i64) -> Option<usize> {
        let index = self
            .prompts
            .binary_search_by_key(&line, |&(row, _)| row)
            .ok()?;
        Some(self.prompts[index].1)
    }

    pub fn listing_at(&self, line: i64) -> Option<Arc<Listing>> {
        let index = self.blocks.partition_point(|block| block.output <= line);
        let block = self.blocks.get(index.checked_sub(1)?)?;
        if line >= block.end {
            return None;
        }
        block.listing.clone()
    }

    pub fn toggle(&mut self, grid: &Grid<Cell>, line: i64) {
        if let Ok(index) = self
            .blocks
            .binary_search_by_key(&line, |block| block.heading)
        {
            let block = &mut self.blocks[index];
            block.collapsed = !block.collapsed;
            self.rebuild_folds();
            self.resume_if_at_bottom(grid);
        }
    }

    pub fn expand_all(&mut self) -> bool {
        if self.folded.is_empty() {
            return false;
        }
        for block in &mut self.blocks {
            block.collapsed = false;
        }
        self.folded.clear();
        true
    }

    pub fn fold(&self, line: i64) -> Option<bool> {
        let index = self
            .blocks
            .binary_search_by_key(&line, |block| block.heading)
            .ok()?;
        Some(self.blocks[index].collapsed)
    }

    fn rebuild_folds(&mut self) {
        self.folded.clear();
        let mut hidden_before = 0;
        for block in self.blocks.iter().filter(|block| block.collapsed) {
            self.folded.push(FoldedRange {
                start: block.output,
                end: block.end,
                hidden_before,
            });
            hidden_before += block.end - block.output;
        }
    }

    pub fn next_visible(&self, line: i64) -> i64 {
        let index = self.folded.partition_point(|range| range.end <= line);
        self.folded
            .get(index)
            .filter(|range| range.start <= line)
            .map_or(line, |range| range.end)
    }

    // The first hidden row and the next visible row have the same rank.
    fn rank(&self, line: i64) -> i64 {
        let index = self.folded.partition_point(|range| range.start < line);
        let Some(index) = index.checked_sub(1) else {
            return line;
        };
        let range = &self.folded[index];
        line - range.hidden_before - (line.min(range.end) - range.start)
    }

    fn line_at_rank(&self, rank: i64) -> i64 {
        let index = self
            .folded
            .partition_point(|range| range.start - range.hidden_before <= rank);
        index.checked_sub(1).map_or(rank, |index| {
            let range = &self.folded[index];
            rank + range.hidden_before + range.end - range.start
        })
    }

    fn scroll_bounds(&self, grid: &Grid<Cell>) -> (i64, i64) {
        let page = grid.screen_lines();
        let first = self.rank(self.first(grid));
        let bottom = self.rank(self.origin + page as i64) - page as i64;
        (first, bottom.max(first))
    }

    fn resume_if_at_bottom(&mut self, grid: &Grid<Cell>) {
        if let Some(top) = self.top {
            let (first, bottom) = self.scroll_bounds(grid);
            if first == bottom || self.rank(top.line) >= bottom {
                self.top = None;
            }
        }
    }

    fn set_top(&mut self, top: i64, bottom: i64) {
        self.top = (top < bottom).then(|| ScrollAnchor {
            line: self.line_at_rank(top),
            new_output: self.has_new_output(),
        });
    }

    pub fn viewport(&self, grid: &Grid<Cell>) -> (i64, Option<ScrollPosition>) {
        let (first, bottom) = self.scroll_bounds(grid);
        let top = self
            .top
            .map_or(bottom, |anchor| self.rank(anchor.line).clamp(first, bottom));
        let max_offset = (bottom - first) as usize;
        let position = (max_offset > 0).then_some(ScrollPosition {
            offset: (top - first) as usize,
            max_offset,
            page: grid.screen_lines(),
        });
        (self.line_at_rank(top), position)
    }

    pub fn reveal(&mut self, grid: &Grid<Cell>, line: i64) {
        let index = self.blocks.partition_point(|block| block.output <= line);
        if let Some(block) = index
            .checked_sub(1)
            .and_then(|index| self.blocks.get_mut(index))
            && block.collapsed
            && line < block.end
        {
            block.collapsed = false;
            self.rebuild_folds();
        }
        let rank = self.rank(line);
        let (top, _) = self.viewport(grid);
        let top = self.rank(top);
        let page = grid.screen_lines() as i64;
        if !(top..top + page).contains(&rank) {
            let (first, bottom) = self.scroll_bounds(grid);
            let top = (rank - page / 3).clamp(first, bottom);
            self.set_top(top, bottom);
        }
    }

    pub fn seek_scroll(&mut self, grid: &Grid<Cell>, fraction: f32) {
        if fraction >= 1.0 {
            self.top = None;
            return;
        }
        let (first, bottom) = self.scroll_bounds(grid);
        let offset = (fraction.max(0.0) * (bottom - first) as f32).round() as i64;
        let top = first + offset;
        self.set_top(top, bottom);
    }

    pub fn scroll(&mut self, grid: &Grid<Cell>, scroll: Scroll) {
        let delta = match scroll {
            Scroll::Top => {
                let (first, bottom) = self.scroll_bounds(grid);
                self.set_top(first, bottom);
                return;
            }
            Scroll::Bottom => {
                self.top = None;
                return;
            }
            Scroll::PageUp => grid.screen_lines() as i64,
            Scroll::PageDown => -(grid.screen_lines() as i64),
            Scroll::Delta(delta) => delta as i64,
        };
        let (first, bottom) = self.scroll_bounds(grid);
        let current = self
            .top
            .map_or(bottom, |anchor| self.rank(anchor.line).clamp(first, bottom));
        let top = (current - delta).clamp(first, bottom);
        self.set_top(top, bottom);
    }
}

fn wraps(cells: &[Cell]) -> bool {
    cells
        .last()
        .is_some_and(|cell| cell.flags.contains(Flags::WRAPLINE))
}

pub(super) struct EditableInput<'a> {
    history: &'a History,
    grid: &'a Grid<Cell>,
    pub start: SelectionPoint,
    pub end: SelectionPoint,
    pub cursor: SelectionPoint,
    pub native_undo: bool,
}

impl EditableInput<'_> {
    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }

    pub fn undo_line(&self) -> Option<undo::Line> {
        let mut text = String::new();
        for (_, cell) in self.cells(self.start, self.end) {
            if cell.c.is_control()
                || cell.flags.contains(Flags::HIDDEN)
                || cell
                    .zerowidth()
                    .is_some_and(|characters| !characters.is_empty())
            {
                return None;
            }
            text.push(cell.c);
            if text.len() > undo::MAX_TEXT_BYTES {
                return None;
            }
        }
        Some(undo::Line {
            prompt: self.start,
            text,
            cursor: self.offset(self.cursor),
        })
    }

    pub fn contains_line(&self, line: i64) -> bool {
        (self.start.line..=self.end.line).contains(&line)
    }

    pub fn offset(&self, point: SelectionPoint) -> usize {
        self.cells(self.start, point).count()
    }

    pub fn point(&self, offset: usize) -> Option<SelectionPoint> {
        self.cells(self.start, self.end)
            .map(|(point, _)| point)
            .chain(std::iter::once(self.end))
            .nth(offset)
    }

    pub fn text(&self, start: SelectionPoint, end: SelectionPoint) -> String {
        let mut text = String::new();
        for (_, cell) in self.cells(start, end) {
            append_cell(&mut text, cell);
        }
        text
    }

    fn cells(
        &self,
        start: SelectionPoint,
        end: SelectionPoint,
    ) -> impl Iterator<Item = (SelectionPoint, &Cell)> {
        let start = start.clamp(self.start, self.end);
        let end = end.clamp(self.start, self.end);
        (start.line..=end.line).flat_map(move |line| {
            let cells = self.history.cells(self.grid, line);
            let from = if line == start.line { start.column } else { 0 };
            let to = if line == end.line {
                end.column.min(cells.len())
            } else {
                cells.len()
            };
            cells[from..to]
                .iter()
                .enumerate()
                .filter_map(move |(index, cell)| {
                    let spacer = cell
                        .flags
                        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
                    (!spacer).then_some((
                        SelectionPoint {
                            line,
                            column: from + index,
                        },
                        cell,
                    ))
                })
        })
    }
}

struct FoldedRange {
    start: i64,
    end: i64,
    hidden_before: i64,
}

pub(super) struct LogicalRows {
    starts: Vec<i64>,
    cursor_row: usize,
}

impl LogicalRows {
    pub fn new(grid: &Grid<Cell>, origin: i64) -> Self {
        let mut starts = Vec::new();
        let mut continuation = false;
        for line in -(grid.history_size() as i32)..grid.screen_lines() as i32 {
            if !continuation {
                starts.push(origin + line as i64);
            }
            continuation = wraps(&grid[Line(line)][..]);
        }
        let cursor = origin + grid.cursor.point.line.0 as i64;
        let cursor_row = starts.partition_point(|&line| line <= cursor) - 1;
        Self { starts, cursor_row }
    }

    fn remap(&self, line: i64, target: &Self) -> Option<i64> {
        let row = self
            .starts
            .partition_point(|&start| start <= line)
            .checked_sub(1)?;
        let relative = row as i64 - self.cursor_row as i64;
        // Reflow can discard old history. Align the remaining logical rows at the cursor.
        let index = usize::try_from(target.cursor_row as i64 + relative).ok()?;
        target.starts.get(index).copied()
    }
}

struct Output {
    heading: i64,
    output: i64,
    end: i64,
    listing: Option<Arc<Listing>>,
    collapsed: bool,
}

pub(super) fn is_clear_command(text: &str, shell: Option<WindowsShell>) -> bool {
    let text = text.trim_ascii();
    match shell {
        Some(WindowsShell::Cmd) => text.eq_ignore_ascii_case("cls"),
        Some(WindowsShell::PowerShell) => ["clear", "cls", "Clear-Host"]
            .iter()
            .any(|command| text.eq_ignore_ascii_case(command)),
        None => text == "clear",
    }
}

struct Command {
    prompt: Prompt,
    last_input: i64,
    record_after_prompt: bool,
}

impl Command {
    fn input(&self, grid: &Grid<Cell>, history: &History, start: usize, end: i64) -> String {
        // Read the echoed text so delayed echo and line edits are reflected in the command.
        let mut text = String::new();
        let mut column = start;
        for row in self.prompt.line..end {
            let cells = history.cells(grid, row);
            for cell in cells.iter().skip(column) {
                append_cell(&mut text, cell);
            }
            if !cells
                .last()
                .is_some_and(|cell| cell.flags.contains(Flags::WRAPLINE))
            {
                break;
            }
            column = 0;
        }
        text
    }

    fn ran_mkdir(text: &str) -> bool {
        let mut words = text
            .split_ascii_whitespace()
            .map(|word| word.rsplit('/').next().unwrap_or(word));
        let command = match words.next() {
            Some("command" | "sudo") => words.next(),
            command => command,
        };
        command == Some("mkdir")
    }
}

struct Prompt {
    line: i64,
    style: PromptStyle,
}

#[derive(Clone, PartialEq, Eq)]
enum PromptStyle {
    Bracketed(String, char),
    HostPath(String, char),
    Windows(bool),
    Fixed(String),
}

impl PromptStyle {
    fn directory(&self, text: &str) -> Option<super::Directory> {
        let (path, marker) = match self {
            Self::Bracketed(host, marker) => {
                let path = text.trim_end().strip_prefix('[')?.strip_prefix(host)?;
                (path, marker)
            }
            Self::HostPath(host, marker) => {
                let path = text.trim_end().strip_prefix(host)?.strip_prefix(':')?;
                (path, marker)
            }
            Self::Fixed(_) | Self::Windows(_) => return None,
        };
        let path = path.strip_suffix(*marker)?;
        let path = if matches!(self, Self::Bracketed(..)) {
            path.strip_suffix(']')?
        } else {
            path
        };
        super::Directory::prompt(path)
    }

    fn read(text: &str) -> Option<Self> {
        let text = text.trim_end_matches(' ');
        let marker = text.chars().next_back()?;
        if !matches!(marker, '$' | '#' | '%' | '>' | '❯') {
            return None;
        }
        let prefix = &text[..text.len() - marker.len_utf8()];
        if marker == '>' {
            let (powershell, path) = prefix
                .strip_prefix("PS ")
                .map_or((false, prefix), |path| (true, path));
            let drive_path = path.split_once(':').is_some_and(|(drive, path)| {
                !drive.is_empty()
                    && drive
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    && (powershell || drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic())
                    && path.starts_with(['\\', '/'])
            });
            if drive_path || (powershell && path.starts_with("\\\\")) {
                return Some(Self::Windows(powershell));
            }
        }
        // Common Bash prompts keep user@host fixed while the working directory changes.
        if let Some(body) = prefix
            .strip_prefix('[')
            .and_then(|body| body.strip_suffix(']'))
            && let Some(host) = body.split_ascii_whitespace().next()
            && host.contains('@')
        {
            return Some(Self::Bracketed(host.into(), marker));
        }
        if let Some((host, _)) = prefix.split_once(':')
            && host.contains('@')
            && !host.contains(char::is_whitespace)
        {
            return Some(Self::HostPath(host.into(), marker));
        }
        Some(Self::Fixed(text.into()))
    }
}
