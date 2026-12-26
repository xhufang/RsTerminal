use std::ops::{DerefMut, RangeInclusive};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Direction, Line};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Cell;
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::vte::ansi::{
    CursorShape, CursorStyle as TerminalCursor, NamedPrivateMode, Processor,
};
use alacritty_terminal::vte::{Params, Parser, Perform};
use iced::Color;
use iced::keyboard::{Key, Modifiers, key::Named};
use iced::widget::text::Span;
use uuid::Uuid;

mod activity;
pub(crate) mod caret;
mod directory;
mod highlight;
mod history;
mod input;
pub(crate) mod keyboard;
mod link;
mod listing;
mod paint;
pub(crate) mod paste_setup;
mod recommendation;
mod search;
mod selection;
mod undo;

use directory::Directory;
use history::{EditableInput, History, LogicalRows, is_clear_command};
pub(crate) use input::{CommandSelectionTarget, DELETE_KEY, Input, cursor_key};
use input::{command_position_keys, paste_bytes};
pub(crate) use link::{LinkTarget, SourceLocation, TerminalLink};
pub(crate) use paint::ansi_colors;
use paint::{Painter, Palette, content_end};
pub(crate) use recommendation::{
    CommandHistory, CommandHistoryStore, HistoryMaintenance, HistorySource, SavedCommands,
    Suggestion,
};
#[cfg(windows)]
pub(crate) use recommendation::{HistoryRelocationProgress, HistoryRelocationUpdate};
use search::SearchHighlights;
pub(crate) use search::{SearchResult, SearchUpdate, literal_regex};
pub(crate) use selection::{MouseSelection, SelectionPoint};
use selection::{Rows, Selection};

use crate::storage::{CommandSettings, HistoryOrder};
use crate::style::{
    Appearance, AppearanceSettings, CursorStyle, MAX_FONT_SIZE, MIN_FONT_SIZE, TERMINAL_FONT_SIZE,
};

// JetBrains Mono advances 600 font units per 1000 units per em.
pub(crate) const MONO_ADVANCE: f32 = 0.6;
pub(crate) const CELL_WIDTH: f32 = TERMINAL_FONT_SIZE * MONO_ADVANCE;
// IDEA's console rows are 33 physical pixels high at 150% scaling.
pub(crate) const CELL_HEIGHT: f32 = 22.0;
// Alacritty indexes physical rows with i32. The logical cap is enforced by History.
const GRID_HISTORY_LIMIT: usize = i32::MAX as usize / 2;
const OUTPUT_CHUNK_BYTES: usize = 1_024;
const OUTPUT_BATCH_BYTES: usize = 4 * OUTPUT_CHUNK_BYTES;
const CLEAR_COMMAND: &[u8] = b"clear";

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct TerminalMetrics {
    pub font_size: f32,
    pub cell_width: f32,
    pub cell_height: f32,
}

impl TerminalMetrics {
    pub fn new(font_size: f32, line_spacing: u8) -> Self {
        let font_size = font_size
            .round()
            .clamp(f32::from(MIN_FONT_SIZE), f32::from(MAX_FONT_SIZE));
        let height = CELL_HEIGHT * font_size / TERMINAL_FONT_SIZE;
        Self {
            font_size,
            cell_width: font_size * MONO_ADVANCE,
            // Fold buttons and text must advance by the same whole number of pixels.
            cell_height: (height * f32::from(line_spacing) / 100.0).round(),
        }
    }

    pub fn scaled(self, pixels: f32) -> f32 {
        (pixels * self.font_size / TERMINAL_FONT_SIZE).round()
    }
}

impl From<&AppearanceSettings> for TerminalMetrics {
    fn from(settings: &AppearanceSettings) -> Self {
        Self::new(f32::from(settings.font_size), settings.line_spacing)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CommandSelection {
    revision: u64,
    start: SelectionPoint,
    end: SelectionPoint,
    offset: usize,
    len: usize,
}

#[derive(Clone, Copy)]
pub(crate) struct ScrollPosition {
    pub offset: usize,
    pub max_offset: usize,
    pub page: usize,
}

#[derive(Clone)]
pub(crate) struct Screen {
    pub content: ScreenContent,
    pub foreground: Color,
    pub background: Color,
    pub cursor_color: Color,
    pub cursor_style: CursorStyle,
    pub cursor_blink: bool,
    pub rows: Arc<[ScreenRow]>,
    pub gutter_digits: u32,
    pub cursor: Option<(usize, usize)>,
    pub completion_position: Option<(usize, usize)>,
    pub continuation_position: Option<(usize, usize)>,
    pub columns: usize,
    pub selection_revision: u64,
    pub scroll_position: Option<ScrollPosition>,
    pub new_output: bool,
    pub searchable: bool,
}

impl Screen {
    pub fn empty(appearance: Appearance) -> Self {
        let colors = appearance.colors();
        Self {
            content: ScreenContent::Plain(Arc::default()),
            foreground: colors.terminal_foreground,
            background: colors.terminal,
            cursor_color: colors.terminal_cursor,
            cursor_style: CursorStyle::Bar,
            cursor_blink: false,
            rows: Arc::default(),
            gutter_digits: 2,
            cursor: None,
            completion_position: None,
            continuation_position: None,
            columns: 0,
            selection_revision: 0,
            scroll_position: None,
            new_output: false,
            searchable: false,
        }
    }

    pub fn is_scrolled(&self) -> bool {
        self.scroll_position
            .is_some_and(|position| position.offset < position.max_offset)
    }
}

#[derive(Clone, PartialEq)]
pub(crate) enum ScreenContent {
    Plain(Arc<str>),
    Rich(Arc<[Span<'static>]>),
}

pub(crate) struct ScreenRow {
    pub line: i64,
    pub number: Option<RowNumber>,
    pub fold: Option<(i64, bool)>,
    pub text_columns: TextColumns,
}

pub(crate) enum TextColumns {
    SingleByte(usize),
    Offsets(Box<[usize]>),
}

impl TextColumns {
    pub fn cell_span(&self, column: usize) -> usize {
        // The spacer after a full-width character contributes no bytes.
        match self {
            Self::Offsets(offsets)
                if column + 2 < offsets.len() && offsets[column + 1] == offsets[column + 2] =>
            {
                2
            }
            _ => 1,
        }
    }

    pub fn column_at(&self, byte: usize) -> usize {
        match self {
            Self::SingleByte(end) => byte.min(*end),
            Self::Offsets(offsets) => offsets.partition_point(|&offset| offset <= byte) - 1,
        }
    }

    pub fn byte_at(&self, column: usize) -> usize {
        match self {
            Self::SingleByte(end) => column.min(*end),
            Self::Offsets(offsets) => offsets[column.min(offsets.len() - 1)],
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum RowNumber {
    Logical(i64),
    Continuation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Size {
    pub columns: u32,
    pub rows: u32,
}

impl Default for Size {
    fn default() -> Self {
        Self {
            columns: 100,
            rows: 32,
        }
    }
}

impl Size {
    pub fn from_pixels(size: iced::Size, metrics: TerminalMetrics) -> Self {
        Self {
            columns: ((size.width / metrics.cell_width) as u32).clamp(2, 512),
            rows: ((size.height / metrics.cell_height) as u32).clamp(1, 256),
        }
    }
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }

    fn screen_lines(&self) -> usize {
        self.rows as usize
    }

    fn columns(&self) -> usize {
        self.columns as usize
    }
}

#[derive(Clone, Default)]
struct Replies(Arc<Mutex<Vec<u8>>>);

impl EventListener for Replies {
    fn send_event(&self, event: Event) {
        if let Event::PtyWrite(reply) = event {
            self.0.lock().unwrap().extend_from_slice(reply.as_bytes());
        }
    }
}

#[derive(PartialEq)]
struct ScreenKey {
    appearance: Appearance,
    search: Option<(u64, Option<usize>)>,
}

struct Emulator {
    default_cursor: TerminalCursor,
    cached_screen: Option<(ScreenKey, Screen)>,
    grid: Term<Replies>,
    parser: Processor,
    sequence_parser: Parser,
    replies: Replies,
    history: History,
    recommendations: Option<recommendation::History>,
    search_revision: u64,
    output_revision: u64,
    selection: Selection,
    undo: undo::History,
    directory: Option<Directory>,
    restore_pending: bool,
    directory_reported: bool,
    awaiting_prompt: bool,
    command_started: Option<Instant>,
    prompt_revision: u64,
    paste_setup: Option<(Uuid, Option<paste_setup::Reply>)>,
    clear_input: ClearInput,
    clear_requested_at: Option<i64>,
    clear_output: ClearOutput,
    completed_mkdirs: u64,
}

pub(crate) struct ContinuationOrigin {
    pub command: String,
    pub cursor: usize,
    pub selection: Option<usize>,
    pub command_rows: usize,
    start: SelectionPoint,
    pub prompt_revision: u64,
    pub windows_shell: Option<WindowsShell>,
}

impl ContinuationOrigin {
    pub fn prompt_column(&self) -> usize {
        self.start.column
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum WindowsShell {
    Cmd,
    PowerShell,
}

pub(crate) struct ShellState {
    pub directory: Option<Arc<[u8]>>,
    pub completed_mkdirs: u64,
}

pub(crate) struct Terminal {
    emulator: FairMutex<Emulator>,
    activity: activity::TabActivity,
    visible: AtomicBool,
    redraw_pending: AtomicBool,
    paste_waiting: AtomicBool,
}

fn terminal_config(default_cursor_style: TerminalCursor) -> Config {
    Config {
        scrolling_history: GRID_HISTORY_LIMIT,
        kitty_keyboard: true,
        default_cursor_style,
        ..Config::default()
    }
}

impl Terminal {
    pub fn new(
        size: Size,
        commands: Option<CommandHistory>,
        local_shell: Option<WindowsShell>,
    ) -> Self {
        let replies = Replies::default();
        let default_cursor = TerminalCursor {
            shape: CursorShape::Beam,
            blinking: true,
        };
        let config = terminal_config(default_cursor);
        Self {
            emulator: FairMutex::new(Emulator {
                default_cursor,
                cached_screen: None,
                grid: Term::new(config, &size, replies.clone()),
                parser: Processor::new(),
                sequence_parser: Parser::new(),
                replies,
                history: History::new(local_shell),
                recommendations: commands.map(recommendation::History::new),
                search_revision: 0,
                output_revision: 0,
                selection: Selection::default(),
                undo: undo::History::default(),
                directory: None,
                restore_pending: false,
                directory_reported: false,
                awaiting_prompt: false,
                command_started: None,
                prompt_revision: 0,
                paste_setup: None,
                clear_input: ClearInput::default(),
                clear_requested_at: None,
                clear_output: ClearOutput::default(),
                completed_mkdirs: 0,
            }),
            activity: activity::TabActivity::default(),
            visible: AtomicBool::new(false),
            redraw_pending: AtomicBool::new(false),
            paste_waiting: AtomicBool::new(false),
        }
    }

    pub fn new_ssh(
        size: Size,
        commands: CommandHistory,
        previous: Option<&Self>,
        separate: bool,
        restore_pending: bool,
    ) -> Self {
        let screen = match previous {
            Some(previous) => previous.resume_ssh(size, commands),
            None => Self::new(size, Some(commands), None),
        };
        screen.mutate().restore_pending = restore_pending;
        if separate {
            let message = crate::i18n::tr("Previous SSH session ended");
            let _ = screen.advance(format!("\x1b[90m--- {message} ---\x1b[0m\r\n").as_bytes());
        }
        screen
    }

    fn resume_ssh(&self, size: Size, commands: CommandHistory) -> Self {
        // Move the primary grid and its line metadata together. The old reader
        // can still finish, but has no access to the new shell's parser or grid.
        let mut old = self.mutate();
        let Emulator { grid, history, .. } = &mut *old;
        if grid.mode().contains(TermMode::ALT_SCREEN) {
            grid.swap_alt();
            history.leave_alternate(grid.grid());
        }
        let original = Size {
            columns: grid.columns() as u32,
            rows: grid.screen_lines() as u32,
        };
        let screen = Self::new(original, Some(commands), None);
        {
            let mut next = screen.mutate();
            history.end_session(grid.grid_mut());
            std::mem::swap(grid.grid_mut(), next.grid.grid_mut());
            std::mem::swap(history, &mut next.history);
        }
        drop(old);
        if original != size {
            screen.resize(size);
        }
        screen
    }

    pub fn advance(&self, mut bytes: &[u8]) -> Vec<u8> {
        let mut output = activity::Output::default();
        // Each terminal has one output reader. Give waiting input, paint and
        // search operations a turn between batches, preserving parser state.
        loop {
            let (batch, rest) = bytes.split_at(bytes.len().min(OUTPUT_BATCH_BYTES));
            let mut terminal = self.mutate();
            for chunk in batch.chunks(OUTPUT_CHUNK_BYTES) {
                terminal.advance(chunk, &mut output);
            }
            if !batch.is_empty() {
                terminal.output_revision = terminal.output_revision.wrapping_add(1);
            }
            if rest.is_empty() {
                // A partial line at a batch boundary can look like a prompt.
                return self.finish_output(&mut terminal, output);
            }
            bytes = rest;
        }
    }

    // A snapshot belongs to the same lock as its grid. An output event in
    // one pane therefore only invalidates the painter for that pane.
    fn mutate(&self) -> impl DerefMut<Target = Emulator> + '_ {
        let mut terminal = self.emulator.lock();
        terminal.cached_screen = None;
        terminal
    }

    pub fn sync_deadline(&self) -> Option<Instant> {
        self.emulator.lock().parser.sync_timeout().sync_timeout()
    }

    pub fn finish_sync(&self) -> Vec<u8> {
        let mut terminal = self.mutate();
        terminal.parse(Processor::stop_sync);
        terminal.output_revision = terminal.output_revision.wrapping_add(1);
        self.finish_output(&mut terminal, activity::Output::default())
    }

    fn finish_output(&self, terminal: &mut Emulator, output: activity::Output) -> Vec<u8> {
        let completion = terminal.observe_prompt();
        if self.activity.watching()
            && output.needs_attention(
                terminal,
                completion,
                self.paste_waiting.load(Ordering::Acquire),
            )
        {
            self.activity.record();
        }
        std::mem::take(&mut *terminal.replies.0.lock().unwrap())
    }

    pub fn resize(&self, size: Size) {
        let mut terminal = self.mutate();
        let Emulator {
            grid,
            history,
            parser,
            selection,
            search_revision,
            ..
        } = &mut *terminal;
        let reflow = grid.columns() != size.columns();
        if reflow || grid.screen_lines() != size.screen_lines() {
            selection.reset();
            *search_revision = search_revision.wrapping_add(1);
        }
        let alternate = grid.mode().contains(TermMode::ALT_SCREEN);
        if reflow && !alternate {
            history.restore(grid.grid_mut());
        }
        let before = grid.grid().history_size();
        let previous_rows =
            (reflow && !alternate).then(|| LogicalRows::new(grid.grid(), history.origin));
        grid.resize(size);
        if alternate {
            if reflow {
                history.reset_anchors();
            }
        } else {
            history.resize(grid.grid(), before, previous_rows);
            let synchronized = parser.sync_timeout().sync_timeout().is_some();
            history.compact(grid.grid_mut(), synchronized);
        }
        let _ = terminal.observe_prompt();
    }

    pub fn scroll(&self, scroll: Scroll) {
        let mut terminal = self.mutate();
        if !terminal.grid.mode().contains(TermMode::ALT_SCREEN) {
            let Emulator { grid, history, .. } = &mut *terminal;
            history.scroll(grid.grid(), scroll);
        }
    }

    pub fn seek_scroll(&self, fraction: f32) {
        let mut terminal = self.mutate();
        if !terminal.grid.mode().contains(TermMode::ALT_SCREEN) {
            let Emulator { grid, history, .. } = &mut *terminal;
            history.seek_scroll(grid.grid(), fraction);
        }
    }

    pub fn toggle_output(&self, line: i64) {
        let mut terminal = self.mutate();
        let Emulator { grid, history, .. } = &mut *terminal;
        history.toggle(grid.grid(), line);
        terminal.selection.reset();
    }

    pub fn expand_all_outputs(&self) {
        let mut terminal = self.emulator.lock();
        if terminal.history.expand_all() {
            terminal.cached_screen = None;
            terminal.selection.reset();
        }
    }

    pub fn select(&self, revision: u64, point: SelectionPoint, extend: bool) {
        let mut terminal = self.mutate();
        if revision != terminal.selection.revision {
            return;
        }
        let command_end = if extend {
            terminal.selection.command_input_end
        } else {
            terminal
                .editable_input()
                .filter(|input| input.contains_line(point.line))
                .map(|input| input.end)
        };
        let Emulator {
            grid,
            history,
            selection,
            ..
        } = &mut *terminal;
        let history = (!grid.mode().contains(TermMode::ALT_SCREEN)).then_some(&*history);
        selection.update(point, Rows::new(grid.grid(), history), extend);
        selection.command_input_end = command_end;
    }

    pub fn command_drag_range(
        &self,
        revision: u64,
        line: i64,
    ) -> Option<RangeInclusive<SelectionPoint>> {
        let terminal = self.emulator.lock();
        if revision != terminal.selection.revision || self.paste_waiting.load(Ordering::Acquire) {
            return None;
        }
        let input = terminal
            .editable_input()
            .filter(|input| input.contains_line(line))?;
        Some(input.start..=input.end)
    }

    pub fn select_mouse(&self, revision: u64, target: MouseSelection) -> bool {
        let mut terminal = self.mutate();
        let Emulator {
            grid,
            history,
            selection,
            ..
        } = &mut *terminal;
        if revision != selection.revision {
            return false;
        }
        let history = (!grid.mode().contains(TermMode::ALT_SCREEN)).then_some(&*history);
        selection.select_mouse(target, Rows::new(grid.grid(), history));
        true
    }

    pub fn clear_selection(&self) -> bool {
        let mut terminal = self.mutate();
        let history =
            (!terminal.grid.mode().contains(TermMode::ALT_SCREEN)).then_some(&terminal.history);
        if terminal.editable_selection().is_none()
            && terminal
                .selection
                .text(Rows::new(terminal.grid.grid(), history))
                .is_none()
        {
            return false;
        }
        terminal.selection.reset();
        true
    }

    pub fn selected_text(&self) -> Option<String> {
        let terminal = self.emulator.lock();
        if terminal.selection.command_input_end.is_some()
            && let Some((input, selection)) = terminal.editable_selection()
            && selection.start >= input.start
            && input.contains_line(selection.end.line)
        {
            return Some(input.text(selection.start, selection.end));
        }
        let history =
            (!terminal.grid.mode().contains(TermMode::ALT_SCREEN)).then_some(&terminal.history);
        terminal
            .selection
            .text(Rows::new(terminal.grid.grid(), history))
    }

    pub fn command_selection(&self) -> Option<CommandSelection> {
        self.emulator
            .lock()
            .editable_selection()
            .map(|(_, selection)| selection)
    }

    pub fn has_editable_command(&self) -> bool {
        self.emulator.lock().editable_input().is_some()
    }

    pub fn continuation_origin(&self) -> Option<ContinuationOrigin> {
        let terminal = self.emulator.lock();
        let input = terminal.live_command_input()?;
        let (command, cursor, selection) =
            if let Some((_, selection)) = terminal.editable_selection() {
                (
                    input.text(input.start, input.end),
                    input.text(input.start, selection.end).len(),
                    Some(input.text(input.start, selection.start).len()),
                )
            } else if let Some(expected) = terminal.undo.expected_line(input.start) {
                let cursor = expected
                    .text
                    .char_indices()
                    .nth(expected.cursor)
                    .map_or(expected.text.len(), |(index, _)| index);
                (expected.text.clone(), cursor, None)
            } else {
                (
                    input.text(input.start, input.end),
                    input.text(input.start, input.cursor).len(),
                    None,
                )
            };
        Some(ContinuationOrigin {
            command,
            cursor,
            selection,
            command_rows: (input.end.line - input.start.line + 1) as usize,
            start: input.start,
            prompt_revision: terminal.prompt_revision,
            windows_shell: terminal.history.windows_shell(),
        })
    }

    pub fn command_history_pending(&self) -> bool {
        self.emulator.lock().undo.pending()
    }

    pub fn watch_paste_setup(&self, id: Option<Uuid>) {
        self.emulator.lock().paste_setup = id.map(|id| (id, None));
    }

    pub fn paste_setup_reply(&self, id: Uuid) -> Option<paste_setup::Reply> {
        self.emulator
            .lock()
            .paste_setup
            .filter(|(current, _)| *current == id)
            .and_then(|(_, reply)| reply)
    }

    pub fn clear_command_undo(&self) {
        self.emulator.lock().undo = undo::History::default();
    }

    pub fn set_paste_waiting(&self, waiting: bool) {
        self.paste_waiting.store(waiting, Ordering::Release);
        if !waiting {
            self.emulator.lock().history.stop_paste_wait();
        }
    }

    pub fn has_running_command(&self) -> bool {
        let terminal = self.emulator.lock();
        terminal.grid.mode().contains(TermMode::ALT_SCREEN)
            || (terminal.awaiting_prompt && terminal.command_started.is_some())
    }

    pub fn modes(&self) -> TermMode {
        *self.emulator.lock().grid.mode()
    }

    pub fn shell_state(&self) -> ShellState {
        let terminal = self.emulator.lock();
        ShellState {
            directory: terminal
                .directory
                .as_ref()
                .map(|directory| directory.path.clone()),
            completed_mkdirs: terminal.completed_mkdirs,
        }
    }

    pub fn set_pane_state(&self, visible: bool, focused: bool) {
        self.activity.focus(focused);
        self.visible.store(visible, Ordering::Relaxed);
    }

    pub fn mark_activity(&self) {
        self.activity.record();
    }

    pub fn has_activity(&self) -> bool {
        self.activity.unread()
    }

    pub fn queue_redraw(&self) -> bool {
        // Echo can finish a pending undo or allow the next pasted command in an inactive tab.
        let notify = self.visible.load(Ordering::Relaxed) || self.activity.pending() || {
            let terminal = self.emulator.lock();
            terminal.paste_setup.is_some()
                || terminal.undo.pending()
                || (terminal.restore_pending && terminal.prompt_revision != 0)
                || (self.paste_waiting.load(Ordering::Acquire)
                    && (terminal.at_prompt() || terminal.at_cmd_continuation()))
        };
        notify && !self.redraw_pending.swap(true, Ordering::AcqRel)
    }

    pub fn redraw(&self) {
        self.activity.redrawn();
        self.redraw_pending.store(false, Ordering::Release);
    }

    pub fn screen(
        &self,
        appearance: Appearance,
        settings: &AppearanceSettings,
        search: Option<(&SearchResult, Option<usize>)>,
        continuation: Option<&ContinuationOrigin>,
        completion: Option<&Suggestion>,
    ) -> Screen {
        let mut terminal = self.emulator.lock();
        // Change the emulator default so DECSCUSR and hide/show from applications still win.
        let cursor = TerminalCursor {
            shape: match settings.cursor_style {
                CursorStyle::Bar => CursorShape::Beam,
                CursorStyle::Block => CursorShape::Block,
                CursorStyle::Underline => CursorShape::Underline,
            },
            blinking: settings.cursor_blink,
        };
        if cursor != terminal.default_cursor {
            terminal.grid.set_options(terminal_config(cursor));
            terminal.default_cursor = cursor;
            terminal.cached_screen = None;
        }
        let key = ScreenKey {
            appearance,
            search: search.map(|(result, active)| (result.generation, active)),
        };
        let mut screen = if let Some((cached_key, screen)) = &terminal.cached_screen
            && *cached_key == key
        {
            screen.clone()
        } else {
            let screen = Self::paint_screen(&terminal, appearance, search);
            terminal.cached_screen = Some((key, screen.clone()));
            screen
        };
        if let Some(suggestion) = completion
            && !self.paste_waiting.load(Ordering::Acquire)
            && terminal.suggestion_is_current(suggestion)
        {
            screen.completion_position = screen.cursor;
        }
        if let Some(origin) = continuation
            && screen.searchable
            && !screen.is_scrolled()
        {
            let start = if origin.prompt_revision == terminal.prompt_revision
                && let Some(input) = terminal.live_command_input()
            {
                input.start
            } else {
                origin.start
            };
            let row = screen
                .rows
                .iter()
                .position(|row| row.line == start.line)
                .or_else(|| screen.cursor.map(|(row, _)| row))
                .unwrap_or_else(|| screen.rows.len().saturating_sub(1));
            screen.continuation_position = Some((row, start.column));
        }
        screen
    }

    fn paint_screen(
        terminal: &Emulator,
        appearance: Appearance,
        search: Option<(&SearchResult, Option<usize>)>,
    ) -> Screen {
        let content = terminal.grid.renderable_content();
        let grid = terminal.grid.grid();
        let alternate = content.mode.contains(TermMode::ALT_SCREEN);
        let (mut matches, active_match) = search
            .filter(|(result, _)| !alternate && result.revision == terminal.search_revision)
            .map_or((&[][..], None), |(result, active)| {
                (
                    result.matches(),
                    active.and_then(|index| result.matches().get(index)),
                )
            });
        let rows = Rows::new(grid, (!alternate).then_some(&terminal.history));
        let selection = terminal.selection.cells(&rows);
        let palette = Palette::new(content.colors, appearance);
        let page = grid.screen_lines();
        let mut painter = Painter::new(&palette, grid.columns(), page);
        let mut rendered_rows = Vec::with_capacity(page);
        let mut screen = Screen {
            foreground: palette.foreground,
            background: palette.background,
            cursor_color: palette.cursor,
            cursor_style: match content.cursor.shape {
                CursorShape::Block | CursorShape::HollowBlock => CursorStyle::Block,
                CursorShape::Underline => CursorStyle::Underline,
                CursorShape::Beam | CursorShape::Hidden => CursorStyle::Bar,
            },
            cursor_blink: terminal.default_cursor.blinking && terminal.grid.cursor_style().blinking,
            columns: grid.columns(),
            selection_revision: terminal.selection.revision,
            new_output: terminal.history.has_new_output(),
            searchable: !alternate,
            ..Screen::empty(appearance)
        };
        let cursor = (content.cursor.shape != CursorShape::Hidden).then_some(content.cursor.point);
        let (mut line, scroll_position) = if alternate {
            (1, None)
        } else {
            terminal.history.viewport(grid)
        };
        let screen_numbers = if alternate {
            Vec::new()
        } else {
            terminal.history.screen_numbers(grid)
        };
        screen.scroll_position = scroll_position;
        // Derive the width from the live grid, not the scrolled viewport.
        // Scrolling over a power of ten must not trigger a PTY resize.
        screen.gutter_digits = screen_numbers
            .last()
            .map_or(2, |last| (last.unsigned_abs().max(1).ilog10() + 1).max(2));
        let origin = if alternate {
            1
        } else {
            terminal.history.origin
        };
        let end = origin + grid.screen_lines() as i64;
        let mut previous = None;
        let mut padded = Vec::new();
        while line < end && rendered_rows.len() < page {
            let grid_line = Line((line - origin) as i32);
            if !rendered_rows.is_empty() {
                painter.newline();
            }
            let prompt_end = if alternate {
                None
            } else {
                terminal.history.prompt_end(line)
            };
            let cells = rows.cells(line);
            let content_end = content_end(cells);
            let command_end = terminal
                .selection
                .command_input_end
                .filter(|point| point.line == line)
                .map_or(0, |point| point.column.min(cells.len()));
            let selected = selection
                .as_ref()
                .and_then(|selection| selection.columns(line, content_end.max(command_end)));
            let content_end = content_end.max(selected.as_ref().map_or(0, |range| range.end));
            let pad_to = prompt_end.unwrap_or_default().min(grid.columns());
            let cells = if pad_to > cells.len() {
                padded.clear();
                padded.extend_from_slice(cells);
                padded.resize(pad_to, Cell::default());
                padded.as_slice()
            } else {
                cells
            };
            matches = &matches[matches.partition_point(|item| item.end.line < line)..];
            let search = SearchHighlights {
                line,
                matches: &matches[..matches.partition_point(|item| item.start.line <= line)],
                active: active_match,
            };
            let has_text = painter.row(
                cells,
                content_end,
                prompt_end,
                !alternate,
                previous == Some(line - 1),
                selected,
                search,
            );
            if let Some(cursor) = cursor.filter(|cursor| cursor.line == grid_line) {
                screen.cursor = Some((rendered_rows.len(), cursor.column.0));
            }
            rendered_rows.push(ScreenRow {
                line,
                text_columns: painter.text_columns(),
                number: (!alternate && (grid_line <= grid.cursor.point.line || has_text)).then(
                    || {
                        if terminal.history.is_continuation(grid, line) {
                            RowNumber::Continuation
                        } else {
                            RowNumber::Logical(terminal.history.number(line, &screen_numbers))
                        }
                    },
                ),
                fold: if alternate {
                    None
                } else {
                    terminal
                        .history
                        .fold(line)
                        .map(|collapsed| (line, collapsed))
                },
            });
            previous = Some(line);
            line += 1;
            if !alternate {
                line = terminal.history.next_visible(line);
            }
        }
        screen.rows = rendered_rows.into();
        screen.content = painter.finish();
        screen
    }

    pub fn command_suggestions(
        &self,
        history_only: bool,
        settings: CommandSettings,
    ) -> Vec<Suggestion> {
        // Explicitly opening the History menu is independent of automatic suggestions.
        if (!history_only && !settings.autocomplete) || self.paste_waiting.load(Ordering::Acquire) {
            return Vec::new();
        }
        let terminal = self.emulator.lock();
        let Some(history) = &terminal.recommendations else {
            return Vec::new();
        };
        if !history_only && (history.filled_suggestion || history.browsing_shell_history) {
            return Vec::new();
        }
        let Some((prefix, origin)) = terminal.recommendation_context() else {
            return Vec::new();
        };
        if !history_only && prefix.is_empty() {
            return Vec::new();
        }
        let prefix: Arc<str> = prefix.into();
        let builtins =
            (!history_only && settings.suggest_builtins && history.source().uses_builtins())
                .then(|| recommendation::builtins(&prefix))
                .into_iter()
                .flatten();
        let mut commands = if history_only || settings.suggest_history {
            history.matching(
                &prefix,
                settings.order == HistoryOrder::Frequent,
                settings.suggestion_limit,
            )
        } else {
            Vec::new()
        };
        for builtin in builtins {
            if commands.len() >= settings.suggestion_limit {
                break;
            }
            if !commands.iter().any(|command| command.as_ref() == builtin) {
                commands.push(Arc::from(builtin));
            }
        }
        commands
            .into_iter()
            .map(|command| Suggestion::new(command, prefix.clone(), origin))
            .collect()
    }

    pub fn suggestion_is_current(&self, suggestion: &Suggestion) -> bool {
        !self.paste_waiting.load(Ordering::Acquire)
            && self.emulator.lock().suggestion_is_current(suggestion)
    }
}

impl Emulator {
    fn is_clear_submission(&self, command: Option<&str>, clear_input: ClearInput) -> bool {
        let shell = self.history.windows_shell();
        if let Some(command) = command {
            return is_clear_command(command, shell);
        }
        if let Some(input) = self.command_input()
            && let Some(expected) = self.undo.expected_line(input.start)
            && is_clear_command(&expected.text, shell)
        {
            return true;
        }
        clear_input.is_clear()
    }

    fn recommendation_input(&self, source: HistorySource) -> Option<EditableInput<'_>> {
        if !source.matches_prompt(self.history.windows_shell()) {
            return None;
        }
        let input = self.command_input()?;
        let rows = (input.end.line - input.start.line) as usize;
        let columns = rows
            .saturating_mul(self.grid.columns())
            .saturating_add(input.end.column)
            .saturating_sub(input.start.column);
        (columns <= recommendation::MAX_COMMAND_BYTES).then_some(input)
    }

    fn submitted_recommendation(&self) -> Option<recommendation::Submission> {
        use recommendation::Submission;

        let history = self.recommendations.as_ref()?;
        if !history.recording() {
            return None;
        }
        let input = self.recommendation_input(history.source())?;
        let waiting_for_echo = history.last_input_at == Some(self.output_revision);
        if input.native_undo && (waiting_for_echo || input.cursor != input.end) {
            // PSReadLine clears its inline prediction before accepting the command.
            return Some(Submission::AwaitPrompt);
        }
        let line = input.undo_line()?;
        let text = match self.undo.expected_line(input.start) {
            Some(expected) if !input.native_undo => expected.text.as_str(),
            _ if waiting_for_echo => return None,
            _ => line.text.as_str(),
        };
        recommendation::Entry::from_input(history.source(), text).map(Submission::Ready)
    }

    fn recommendation_context(&self) -> Option<(String, recommendation::Origin)> {
        let history = self.recommendations.as_ref()?;
        if history.last_input_at == Some(self.output_revision)
            || self
                .selection
                .endpoints()
                .is_some_and(|(start, end)| start != end)
            || self.undo.pending()
            || self.paste_setup.is_some()
        {
            return None;
        }
        let input = self.recommendation_input(history.source())?;
        if input.start.line != input.end.line
            || input.cursor != input.end
            || input.end.column >= self.grid.columns()
        {
            return None;
        }
        let line = input.undo_line()?;
        if line.text.len() > recommendation::MAX_COMMAND_BYTES
            || self
                .undo
                .expected_line(input.start)
                .is_some_and(|expected| {
                    expected.text != line.text || expected.cursor != line.cursor
                })
        {
            return None;
        }
        Some((
            line.text,
            recommendation::Origin {
                cursor: input.cursor,
                prompt_revision: self.prompt_revision,
                selection_revision: self.selection.revision,
            },
        ))
    }

    fn suggestion_is_current(&self, suggestion: &Suggestion) -> bool {
        self.recommendation_context()
            .is_some_and(|(prefix, origin)| suggestion.matches(&prefix, origin))
    }

    fn at_prompt(&self) -> bool {
        !self.grid.mode().contains(TermMode::ALT_SCREEN) && self.history.at_prompt(self.grid.grid())
    }

    fn at_cmd_continuation(&self) -> bool {
        self.awaiting_prompt
            && !self
                .grid
                .mode()
                .intersects(TermMode::ALT_SCREEN | TermMode::MOUSE_MODE)
            && self.history.at_cmd_continuation(self.grid.grid())
    }

    fn editable_input(&self) -> Option<EditableInput<'_>> {
        self.command_input().filter(|input| !input.is_empty())
    }

    fn command_input(&self) -> Option<EditableInput<'_>> {
        if self.history.is_scrolled() {
            return None;
        }
        self.live_command_input()
    }

    fn live_command_input(&self) -> Option<EditableInput<'_>> {
        let mode = *self.grid.mode();
        if self.awaiting_prompt
            || mode.intersects(TermMode::ALT_SCREEN | TermMode::MOUSE_MODE)
            || !mode.contains(TermMode::SHOW_CURSOR)
        {
            return None;
        }
        self.history
            .editable_input(self.grid.grid(), self.selection.command_input_end)
    }

    fn continuation_input(
        &self,
        origin: &ContinuationOrigin,
    ) -> Result<EditableInput<'_>, &'static str> {
        self.live_command_input()
            .filter(|input| {
                self.prompt_revision == origin.prompt_revision
                    && input.text(input.start, input.end) == origin.command
            })
            .ok_or("The terminal input changed. The continuation was kept.")
    }

    fn prepare_undo_edit(&mut self, change: undo::Change<'_>) -> undo::Update {
        match self.command_input().and_then(|input| input.undo_line()) {
            Some(line) => self.undo.prepare_edit(line, change),
            None => undo::Update::Invalidate,
        }
    }

    fn prepare_protocol_key_edit(&mut self, key: &keyboard::KeyInput) -> undo::Update {
        if let Some(text) = key.text_for_edit() {
            return self.prepare_undo_edit(undo::Change::Type(text));
        }
        if !(key.modifiers - Modifiers::SHIFT).is_empty() {
            return undo::Update::Invalidate;
        }

        // Keep tracking the command while the shell's echo is in flight.
        match (key.key.as_ref(), key.modifiers.is_empty()) {
            (Key::Named(Named::Shift), _) => undo::Update::Keep,
            (Key::Named(Named::Backspace), true) => self.prepare_undo_edit(undo::Change::Backspace),
            (Key::Named(Named::Delete), true) => self.prepare_undo_edit(undo::Change::Delete),
            (Key::Named(Named::ArrowLeft), true) => self.prepare_undo_motion(undo::Motion::Left),
            (Key::Named(Named::ArrowRight), true) => self.prepare_undo_motion(undo::Motion::Right),
            (Key::Named(Named::Home), true) => self.prepare_undo_motion(undo::Motion::Start),
            (Key::Named(Named::End), true) => self.prepare_undo_motion(undo::Motion::End),
            _ => undo::Update::Invalidate,
        }
    }

    fn prepare_undo_motion(&mut self, motion: undo::Motion) -> undo::Update {
        match self.command_input().and_then(|input| input.undo_line()) {
            Some(line) => self.undo.prepare_motion(line, motion),
            None => undo::Update::Invalidate,
        }
    }

    fn apply_command_history(
        &mut self,
        request: Option<undo::Direction>,
        send: impl FnOnce(Vec<u8>) -> Result<(), &'static str>,
    ) -> Result<bool, &'static str> {
        if request.is_none() && !self.undo.pending() {
            return Ok(false);
        }
        let Some(input) = self.command_input() else {
            return Ok(false);
        };
        let native_undo = input.native_undo;
        let allow_native = native_undo
            && !self.undo.local_required
            && matches!(request, Some(undo::Direction::Undo));
        let Some(observed) = input.undo_line() else {
            self.undo.invalidate();
            return Ok(!allow_native);
        };
        self.undo.observe(&observed);
        if allow_native && !self.undo.has_edits() {
            return Ok(false);
        }
        if let Some(direction) = request {
            self.undo.request(direction);
        }
        let Some(undo::Step {
            offset,
            delete,
            insert,
            line,
            position,
        }) = self.undo.next(&observed)
        else {
            return Ok(true);
        };
        let mode = *self.grid.mode();
        let mut bytes = command_position_keys(offset, mode);
        bytes.extend(std::iter::repeat_n(DELETE_KEY, delete).flatten());
        if !insert.is_empty() {
            bytes.extend(paste_bytes(insert, mode));
        }
        if line.cursor != offset + insert.chars().count() {
            bytes.extend(command_position_keys(line.cursor, mode));
        }
        if let Err(error) = send(bytes) {
            self.undo.cancel();
            return Err(error);
        }
        self.clear_input = ClearInput::default();
        self.clear_input.advance(line.text.as_bytes());
        self.selection.reset();
        self.undo.local_required |= native_undo;
        self.undo.applied(position, line);
        Ok(true)
    }

    fn editable_selection(&self) -> Option<(EditableInput<'_>, CommandSelection)> {
        let rows = Rows::new(self.grid.grid(), Some(&self.history));
        let selected = self.selection.cells(&rows)?;
        let input = self.editable_input()?;
        let start = input.offset(selected.start);
        let end = input.offset(selected.end);
        (start < end).then(|| {
            (
                input,
                CommandSelection {
                    revision: self.selection.revision,
                    start: selected.start,
                    end: selected.end,
                    offset: start,
                    len: end - start,
                },
            )
        })
    }

    fn finish_pointer_selection(
        &mut self,
        send: impl FnOnce(Vec<u8>) -> Result<(), &'static str>,
    ) -> Result<bool, &'static str> {
        let Some((anchor, active)) = self.selection.endpoints() else {
            return Ok(false);
        };
        let Some(input) = self.editable_input() else {
            return Ok(false);
        };
        let offset = input.offset(active);
        if !input.contains_line(anchor.line) && input.offset(anchor) == offset {
            return Ok(false);
        }
        let Some(caret) = input.point(offset) else {
            return Ok(false);
        };
        let input_end = input.end;
        self.move_command_caret(offset, send)?;
        self.selection.command_input_end = Some(input_end);
        self.selection.command_caret = Some(caret);
        Ok(true)
    }

    fn collapse_selection(
        &mut self,
        direction: Direction,
        send: impl FnOnce(Vec<u8>) -> Result<(), &'static str>,
    ) -> Result<bool, &'static str> {
        let Some((_, selection)) = self.editable_selection() else {
            return Ok(false);
        };
        let offset = match direction {
            Direction::Left => selection.offset,
            Direction::Right => selection.offset + selection.len,
        };
        self.move_command_caret(offset, send)?;
        self.selection.reset();
        Ok(true)
    }

    fn move_command_caret(
        &mut self,
        offset: usize,
        send: impl FnOnce(Vec<u8>) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let update = self.prepare_undo_motion(undo::Motion::To(offset));
        send(command_position_keys(offset, *self.grid.mode()))?;
        self.undo.apply(update);
        Ok(())
    }

    fn select_in_command(
        &mut self,
        target: CommandSelectionTarget,
        send: impl FnOnce(Vec<u8>) -> Result<(), &'static str>,
    ) -> Result<bool, &'static str> {
        let Some(input) = self.command_input() else {
            return Ok(false);
        };
        if input.is_empty() {
            if matches!(target, CommandSelectionTarget::All) {
                self.selection.reset();
            }
            return Ok(true);
        }
        let cursor = input.offset(input.cursor);
        let command_selection = self.selection.command_caret.is_some();
        let (anchor, active) = self
            .selection
            .endpoints()
            .map(|(anchor, end)| (input.offset(anchor), input.offset(end)))
            .filter(|(anchor, end)| command_selection || anchor != end)
            .unwrap_or((cursor, cursor));
        let previous_caret = self
            .selection
            .command_caret
            .map(|point| input.offset(point));
        let (anchor, next) = match target {
            CommandSelectionTarget::Step(Direction::Left) => (anchor, active.checked_sub(1)),
            CommandSelectionTarget::Step(Direction::Right) => (anchor, active.checked_add(1)),
            CommandSelectionTarget::Edge(Direction::Left) => (anchor, Some(0)),
            CommandSelectionTarget::Edge(Direction::Right) => {
                (anchor, Some(input.offset(input.end)))
            }
            CommandSelectionTarget::All => (0, Some(input.offset(input.end))),
            CommandSelectionTarget::Point(point) if input.contains_line(point.line) => {
                (anchor, Some(input.offset(point)))
            }
            CommandSelectionTarget::Point(_) => return Ok(false),
        };
        let Some(next) = next else {
            return Ok(true);
        };
        let Some(end) = input.point(next) else {
            return Ok(true);
        };
        let caret = anchor.max(next);
        let Some(anchor) = input.point(anchor) else {
            return Ok(false);
        };
        let mode = *self.grid.mode();
        let input_end = input.end;
        if previous_caret != Some(caret) {
            let bytes = match previous_caret {
                Some(previous) if previous + 1 == caret => {
                    cursor_key(b'C', mode.contains(TermMode::APP_CURSOR)).to_vec()
                }
                Some(previous) if caret + 1 == previous => {
                    cursor_key(b'D', mode.contains(TermMode::APP_CURSOR)).to_vec()
                }
                _ => command_position_keys(caret, mode),
            };
            let update = self.prepare_undo_motion(undo::Motion::To(caret));
            send(bytes)?;
            self.undo.apply(update);
        } else {
            self.undo.apply(undo::Update::Keep);
        }
        self.selection.select_command(anchor, end, input_end);
        Ok(true)
    }

    fn advance(&mut self, mut bytes: &[u8], output: &mut activity::Output) {
        while !bytes.is_empty() {
            let mut sequences = TerminalSequences::default();
            let consumed = self
                .sequence_parser
                .advance_until_terminated(&mut sequences, bytes);
            output.printed += sequences.output.printed;
            output.bell |= sequences.output.bell;
            let (parsed, remaining) = bytes.split_at(consumed);
            bytes = remaining;
            let parsed =
                if sequences.alternate.is_some() || !matches!(sequences.clear, ScreenClear::None) {
                    let (prefix, command) = parsed.split_at(parsed.len() - 1);
                    if !prefix.is_empty() {
                        self.parse(|parser, grid| parser.advance(grid, prefix));
                    }
                    command
                } else {
                    parsed
                };

            match sequences.clear {
                ScreenClear::Below | ScreenClear::All | ScreenClear::Saved => {
                    let cursor = self.grid.grid().cursor.point;
                    let saved = matches!(sequences.clear, ScreenClear::Saved);
                    let full_screen = matches!(sequences.clear, ScreenClear::All)
                        || (!saved && cursor.line.0 == 0 && cursor.column.0 == 0);
                    let primary = !self.grid.mode().contains(TermMode::ALT_SCREEN);
                    let clear_scrollback = full_screen
                        && primary
                        && (self.clear_requested_at.is_some()
                            || (self.awaiting_prompt
                                && self.history.submitted_clear(self.grid.grid())));
                    self.clear_output.screen |= primary && full_screen;
                    self.clear_output.scrollback |= primary && saved;
                    self.parse(|parser, grid| parser.advance(grid, parsed));
                    if clear_scrollback {
                        self.clear_requested_at = None;
                        self.clear_output.scrollback = true;
                        self.parse(|parser, grid| parser.advance(grid, b"\x1b[3J"));
                    }
                }
                ScreenClear::None => {
                    if sequences.alternate == Some(true)
                        && !self.grid.mode().contains(TermMode::ALT_SCREEN)
                    {
                        // Alacritty can reflow the primary grid while it is inactive.
                        self.history.restore(self.grid.grid_mut());
                    }
                    self.parse(|parser, grid| parser.advance(grid, parsed));
                }
            }
            if let Some(directory) = sequences.directory
                && !self.grid.mode().contains(TermMode::ALT_SCREEN)
            {
                // Compare the priority of OSC 7 and title reports only within this prompt.
                if !self.directory_reported {
                    self.directory = None;
                }
                directory.record(&mut self.directory);
                self.directory_reported = true;
                self.record_link_directory();
                self.awaiting_prompt = false;
            }
            if let Some((id, reply)) = sequences.paste_setup
                && let Some((pending, result)) = &mut self.paste_setup
                && id == *pending
            {
                *result = Some(reply);
            }
        }
    }

    fn finish_clear(&mut self, alternate: bool) {
        let output = std::mem::take(&mut self.clear_output);
        if alternate {
            return;
        }
        if output.screen {
            self.history.clear_screen();
            self.selection.reset();
            self.search_revision = self.search_revision.wrapping_add(1);
            self.undo = undo::History::default();
        }
        if output.scrollback {
            self.history.restart_numbering();
        }
    }

    fn parse(&mut self, parse: impl FnOnce(&mut Processor, &mut Term<Replies>)) {
        let before = self.grid.grid().history_size();
        let cursor = self.grid.grid().cursor.point;
        let alternate = self.grid.mode().contains(TermMode::ALT_SCREEN);
        if !alternate && before > 0 {
            // The grid advances a pinned display offset even when it replaces old scrollback.
            self.grid.grid_mut().scroll_display(Scroll::Delta(1));
        }
        parse(&mut self.parser, &mut self.grid);
        let after = self.grid.grid().history_size();
        let pinned = self.grid.grid().display_offset();
        self.grid.grid_mut().scroll_display(Scroll::Bottom);
        let now_alternate = self.grid.mode().contains(TermMode::ALT_SCREEN);
        let synchronized = self.parser.sync_timeout().sync_timeout().is_some();
        if alternate != now_alternate || after < before || (before > 0 && pinned == 0) {
            self.search_revision = self.search_revision.wrapping_add(1);
        }
        if alternate != now_alternate {
            self.restore_pending = false;
            self.undo = undo::History::default();
        }
        if alternate != now_alternate
            || after < before
            || pinned == GRID_HISTORY_LIMIT
            || (before > 0 && pinned == 0)
        {
            self.selection.reset();
        }
        if !now_alternate {
            if alternate {
                self.history.leave_alternate(self.grid.grid());
            } else {
                let grid = self.grid.grid();
                self.history
                    .advance(grid, before, pinned, grid.cursor.point != cursor);
            }
            self.history.compact(self.grid.grid_mut(), synchronized);
        } else if !alternate {
            self.history.enter_alternate(before);
        }
        if !synchronized && (self.clear_output.screen || self.clear_output.scrollback) {
            self.finish_clear(now_alternate);
        }
    }

    fn record_link_directory(&mut self) {
        if self.history.is_local() {
            return;
        }
        let line = self.history.origin + i64::from(self.grid.grid().cursor.point.line.0);
        self.history
            .record_directory(line, self.directory.as_ref().map(|dir| dir.path.clone()));
    }

    fn observe_prompt(&mut self) -> Option<activity::Completion> {
        if self.grid.mode().contains(TermMode::ALT_SCREEN) {
            return None;
        }
        let prompt = self.history.observe_prompt(self.grid.grid())?;
        self.prompt_revision = self.prompt_revision.wrapping_add(1);
        self.undo = undo::History::default();
        let line = self.history.origin + self.grid.grid().cursor.point.line.0 as i64;
        if self
            .clear_requested_at
            .is_some_and(|submitted| line > submitted)
        {
            self.clear_requested_at = None;
        }
        if !std::mem::take(&mut self.directory_reported) {
            // Without a fresh shell report, even a previously authoritative path is stale.
            // A basename-only prompt leaves the directory unknown for subsequent output.
            self.directory = prompt.directory;
        }
        self.record_link_directory();
        if let Some(history) = &self.recommendations
            && let Some(text) = prompt.submitted_command
            && let Some(entry) =
                recommendation::Entry::from_input(history.source(), text.trim_end_matches(' '))
        {
            history.record(entry);
        }
        if prompt.ran_mkdir {
            self.completed_mkdirs = self.completed_mkdirs.wrapping_add(1);
        }
        self.awaiting_prompt = false;
        self.command_started
            .take()
            .map(|started| activity::Completion {
                duration: started.elapsed(),
                had_output: prompt.had_output,
                prompt_chars: prompt.prompt_chars,
            })
    }
}

#[derive(Clone, Copy)]
struct ClearInput {
    matched: Option<usize>,
}

impl Default for ClearInput {
    fn default() -> Self {
        Self { matched: Some(0) }
    }
}

impl ClearInput {
    fn advance(&mut self, bytes: &[u8]) {
        match bytes {
            b"\x03" => {
                *self = Self::default();
                return;
            }
            b"\x0c" => return,
            _ => {}
        }
        let bytes = bytes
            .strip_prefix(b"\x1b[200~")
            .and_then(|paste| paste.strip_suffix(b"\x1b[201~"))
            .unwrap_or(bytes);
        // Only keep the matched prefix length. The terminal also receives sensitive input.
        for byte in bytes {
            let Some(matched) = self.matched else {
                break;
            };
            if *byte == b' ' && (matched == 0 || matched == CLEAR_COMMAND.len()) {
                continue;
            }
            self.matched = (CLEAR_COMMAND.get(matched) == Some(byte)).then_some(matched + 1);
        }
    }

    fn is_clear(self) -> bool {
        self.matched == Some(CLEAR_COMMAND.len())
    }
}

#[derive(Default)]
struct ClearOutput {
    screen: bool,
    scrollback: bool,
}

#[derive(Default)]
enum ScreenClear {
    #[default]
    None,
    Below,
    All,
    Saved,
}

#[derive(Default)]
struct TerminalSequences {
    output: activity::Output,
    clear: ScreenClear,
    alternate: Option<bool>,
    directory: Option<Directory>,
    paste_setup: Option<(Uuid, paste_setup::Reply)>,
}

impl Perform for TerminalSequences {
    fn print(&mut self, c: char) {
        self.output.printed += usize::from(c != ' ');
    }

    fn execute(&mut self, byte: u8) {
        // The parser consumes BEL terminating an OSC string separately.
        self.output.bell |= byte == 0x07;
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        if action == 'J' && intermediates.is_empty() && !ignore {
            self.clear = match params
                .iter()
                .next()
                .and_then(|param| param.first())
                .copied()
            {
                None | Some(0) => ScreenClear::Below,
                Some(2) => ScreenClear::All,
                Some(3) => ScreenClear::Saved,
                _ => ScreenClear::None,
            };
        }
        if matches!(action, 'h' | 'l')
            && intermediates == b"?"
            && !ignore
            && params.iter().any(|param| {
                param.first() == Some(&(NamedPrivateMode::SwapScreenAndSetRestoreCursor as u16))
            })
        {
            self.alternate = Some(action == 'h');
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        if let Some(directory) = Directory::osc(params) {
            directory.record(&mut self.directory);
        }
        if let Some(reply) = paste_setup::parse(params) {
            self.paste_setup = Some(reply);
        }
    }

    fn terminated(&self) -> bool {
        self.alternate.is_some()
            || self.directory.is_some()
            || !matches!(self.clear, ScreenClear::None)
    }
}
