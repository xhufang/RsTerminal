use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::Line;
use alacritty_terminal::term::cell::Cell;
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::vte::ansi::{ClearMode, CursorShape, Handler, NamedPrivateMode, Processor};
use alacritty_terminal::vte::{Params, Parser, Perform};
use iced::Color;
use iced::widget::text::Span;

mod directory;
mod highlight;
mod history;
mod paint;
mod selection;

use directory::Directory;
use history::{History, LogicalRows};
use paint::{Painter, Palette};
pub(crate) use selection::SelectionPoint;
use selection::{Rows, Selection};

use crate::style::{Appearance, TERMINAL_FONT_SIZE};

// JetBrains Mono advances 600 font units per 1000 units per em.
pub(crate) const CELL_WIDTH: f32 = TERMINAL_FONT_SIZE * 0.6;
// IDEA's console rows are 33 physical pixels high at 150% scaling.
pub(crate) const CELL_HEIGHT: f32 = 22.0;
// Alacritty indexes physical rows with i32. The logical cap is enforced by History.
const GRID_HISTORY_LIMIT: usize = i32::MAX as usize / 2;
const OUTPUT_CHUNK_BYTES: usize = 1_024;
const CLEAR_COMMAND: &[u8] = b"clear";

pub(crate) enum Input<'a> {
    Bytes(Vec<u8>),
    Paste(&'a str),
    Command { text: &'a str, has_next: bool },
}

#[derive(Clone, Copy)]
pub(crate) struct ScrollPosition {
    pub offset: usize,
    pub max_offset: usize,
    pub page: usize,
}

pub(crate) struct Screen {
    pub content: ScreenContent,
    pub foreground: Color,
    pub background: Color,
    pub cursor_color: Color,
    pub rows: Vec<ScreenRow>,
    pub cursor: Option<(usize, usize)>,
    pub columns: usize,
    pub selection_revision: u64,
    pub scroll_position: Option<ScrollPosition>,
}

impl Screen {
    pub fn empty(appearance: Appearance) -> Self {
        let colors = appearance.colors();
        Self {
            content: ScreenContent::Plain(String::new()),
            foreground: colors.terminal_foreground,
            background: colors.terminal,
            cursor_color: colors.terminal_cursor,
            rows: Vec::new(),
            cursor: None,
            columns: 0,
            selection_revision: 0,
            scroll_position: None,
        }
    }
}

pub(crate) enum ScreenContent {
    Plain(String),
    Rich(Vec<Span<'static>>),
}

pub(crate) struct ScreenRow {
    pub line: i64,
    pub number: Option<RowNumber>,
    pub fold: Option<(i64, bool)>,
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
    pub fn from_pixels(size: iced::Size) -> Self {
        Self {
            columns: ((size.width / CELL_WIDTH) as u32).clamp(2, 512),
            rows: ((size.height / CELL_HEIGHT) as u32).clamp(1, 256),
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

struct Emulator {
    grid: Term<Replies>,
    parser: Processor,
    sequence_parser: Parser,
    replies: Replies,
    history: History,
    selection: Selection,
    directory: Option<Directory>,
    awaiting_prompt: bool,
    clear_input: ClearInput,
    clear_requested_at: Option<i64>,
    completed_commands: u64,
    completed_mkdirs: u64,
}

pub(crate) struct ShellState {
    pub directory: Option<ShellDirectory>,
    pub completed_mkdirs: u64,
}

pub(crate) struct ShellDirectory {
    pub path: Arc<[u8]>,
    pub completed_commands: u64,
}

pub(crate) struct Terminal {
    emulator: Mutex<Emulator>,
    visible: AtomicBool,
    redraw_pending: AtomicBool,
    paste_waiting: AtomicBool,
}

impl Terminal {
    pub fn new(size: Size) -> Self {
        let replies = Replies::default();
        let config = Config {
            scrolling_history: GRID_HISTORY_LIMIT,
            ..Config::default()
        };
        Self {
            emulator: Mutex::new(Emulator {
                grid: Term::new(config, &size, replies.clone()),
                parser: Processor::new(),
                sequence_parser: Parser::new(),
                replies,
                history: History::default(),
                selection: Selection::default(),
                directory: None,
                awaiting_prompt: false,
                clear_input: ClearInput::default(),
                clear_requested_at: None,
                completed_commands: 0,
                completed_mkdirs: 0,
            }),
            visible: AtomicBool::new(false),
            redraw_pending: AtomicBool::new(false),
            paste_waiting: AtomicBool::new(false),
        }
    }

    pub fn advance(&self, bytes: &[u8]) -> Vec<u8> {
        let mut terminal = self.emulator.lock().unwrap();
        for chunk in bytes.chunks(OUTPUT_CHUNK_BYTES) {
            terminal.advance(chunk);
        }
        terminal.observe_prompt();
        std::mem::take(&mut *terminal.replies.0.lock().unwrap())
    }

    pub fn sync_deadline(&self) -> Option<Instant> {
        self.emulator
            .lock()
            .unwrap()
            .parser
            .sync_timeout()
            .sync_timeout()
    }

    pub fn finish_sync(&self) -> Vec<u8> {
        let mut terminal = self.emulator.lock().unwrap();
        terminal.parse(Processor::stop_sync);
        terminal.observe_prompt();
        std::mem::take(&mut *terminal.replies.0.lock().unwrap())
    }

    pub fn resize(&self, size: Size) {
        let mut terminal = self.emulator.lock().unwrap();
        let Emulator {
            grid,
            history,
            parser,
            selection,
            ..
        } = &mut *terminal;
        let reflow = grid.columns() != size.columns();
        if reflow || grid.screen_lines() != size.screen_lines() {
            selection.reset();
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
        terminal.observe_prompt();
    }

    pub fn scroll(&self, scroll: Scroll) {
        let mut terminal = self.emulator.lock().unwrap();
        if !terminal.grid.mode().contains(TermMode::ALT_SCREEN) {
            let Emulator { grid, history, .. } = &mut *terminal;
            history.scroll(grid.grid(), scroll);
        }
    }

    pub fn seek_scroll(&self, fraction: f32) {
        let mut terminal = self.emulator.lock().unwrap();
        if !terminal.grid.mode().contains(TermMode::ALT_SCREEN) {
            let Emulator { grid, history, .. } = &mut *terminal;
            history.seek_scroll(grid.grid(), fraction);
        }
    }

    pub fn toggle_output(&self, line: i64) {
        let mut terminal = self.emulator.lock().unwrap();
        terminal.history.toggle(line);
        terminal.selection.reset();
    }

    pub fn select(&self, revision: u64, point: SelectionPoint, extend: bool) {
        let mut terminal = self.emulator.lock().unwrap();
        let Emulator {
            grid,
            history,
            selection,
            ..
        } = &mut *terminal;
        if revision == selection.revision {
            let history = (!grid.mode().contains(TermMode::ALT_SCREEN)).then_some(&*history);
            selection.update(point, Rows::new(grid.grid(), history), extend);
        }
    }

    pub fn selected_text(&self) -> Option<String> {
        let terminal = self.emulator.lock().unwrap();
        let history =
            (!terminal.grid.mode().contains(TermMode::ALT_SCREEN)).then_some(&terminal.history);
        terminal
            .selection
            .text(Rows::new(terminal.grid.grid(), history))
    }

    pub fn set_paste_waiting(&self, waiting: bool) {
        self.paste_waiting.store(waiting, Ordering::Release);
        if !waiting {
            self.emulator.lock().unwrap().history.stop_paste_wait();
        }
    }

    pub fn send_input(
        &self,
        input: Input<'_>,
        send: impl FnOnce(Vec<u8>) -> Result<(), &'static str>,
    ) -> Result<bool, &'static str> {
        // Keep input tracking and queueing atomic with respect to incoming output.
        let mut terminal = self.emulator.lock().unwrap();
        let mode = *terminal.grid.mode();
        let alternate = mode.contains(TermMode::ALT_SCREEN);
        let (bytes, command) = match input {
            Input::Bytes(bytes) => (bytes, None),
            Input::Paste(value) => (paste_bytes(value, mode), None),
            Input::Command { text, has_next } => {
                if !terminal.at_prompt() {
                    return Ok(false);
                }
                let mut bytes = paste_bytes(text, mode);
                bytes.push(b'\r');
                (bytes, Some((text, has_next)))
            }
        };
        let submit = command.is_some() || matches!(bytes.as_slice(), b"\r" | b"\n");
        let cancel_clear = matches!(bytes.as_slice(), b"\x03" | b"\x0c");
        let mut clear_input = terminal.clear_input;
        if let Some((text, _)) = command {
            clear_input = ClearInput::default();
            clear_input.advance(text.as_bytes());
        } else if !submit {
            clear_input.advance(&bytes);
        }
        send(bytes)?;
        terminal.selection.reset();
        if alternate {
            terminal.clear_input = ClearInput::default();
            terminal.clear_requested_at = None;
        } else if submit {
            let line = terminal.history.origin + terminal.grid.grid().cursor.point.line.0 as i64;
            terminal.clear_requested_at = clear_input.is_clear().then_some(line);
            terminal.clear_input = ClearInput::default();
            terminal.awaiting_prompt = true;
            let Emulator { grid, history, .. } = &mut *terminal;
            history.submit(grid.grid(), command.is_some_and(|(_, has_next)| has_next));
        } else {
            terminal.clear_input = clear_input;
            if cancel_clear {
                terminal.clear_requested_at = None;
            }
        }
        Ok(true)
    }

    pub fn modes(&self) -> TermMode {
        *self.emulator.lock().unwrap().grid.mode()
    }

    pub fn shell_state(&self) -> ShellState {
        let terminal = self.emulator.lock().unwrap();
        ShellState {
            directory: terminal.directory.as_ref().map(|directory| ShellDirectory {
                path: directory.path.clone(),
                completed_commands: terminal.completed_commands,
            }),
            completed_mkdirs: terminal.completed_mkdirs,
        }
    }

    pub fn set_visible(&self, visible: bool) {
        self.visible.store(visible, Ordering::Relaxed);
    }

    pub fn queue_redraw(&self) -> bool {
        // An inactive tab still wakes the paste queue when a Shell prompt returns.
        let notify = self.visible.load(Ordering::Relaxed)
            || (self.paste_waiting.load(Ordering::Acquire)
                && self.emulator.lock().unwrap().at_prompt());
        notify && !self.redraw_pending.swap(true, Ordering::AcqRel)
    }

    pub fn redraw(&self) {
        self.redraw_pending.store(false, Ordering::Release);
    }

    pub fn screen(&self, appearance: Appearance) -> Screen {
        let terminal = self.emulator.lock().unwrap();
        let content = terminal.grid.renderable_content();
        let grid = terminal.grid.grid();
        let alternate = content.mode.contains(TermMode::ALT_SCREEN);
        let rows = Rows::new(grid, (!alternate).then_some(&terminal.history));
        let selection = terminal.selection.cells(&rows);
        let palette = Palette::new(content.colors, appearance);
        let mut painter = Painter::new(&palette, grid.columns(), grid.screen_lines());
        let mut screen = Screen {
            foreground: palette.foreground,
            background: palette.background,
            cursor_color: palette.cursor,
            rows: Vec::with_capacity(grid.screen_lines()),
            columns: grid.columns(),
            selection_revision: terminal.selection.revision,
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
        let origin = if alternate {
            1
        } else {
            terminal.history.origin
        };
        let end = origin + grid.screen_lines() as i64;
        let mut previous = None;
        let mut padded = Vec::new();
        while line < end && screen.rows.len() < grid.screen_lines() {
            let grid_line = Line((line - origin) as i32);
            if !screen.rows.is_empty() {
                painter.newline();
            }
            let prompt_end = if alternate {
                None
            } else {
                terminal.history.prompt_end(line)
            };
            let selected = selection
                .as_ref()
                .and_then(|selection| selection.columns(line, grid.columns()));
            let cells = rows.cells(line);
            let pad_to = prompt_end
                .unwrap_or_default()
                .max(selected.as_ref().map_or(0, |range| range.end))
                .min(grid.columns());
            let cells = if pad_to > cells.len() {
                padded.clear();
                padded.extend_from_slice(cells);
                padded.resize(pad_to, Cell::default());
                padded.as_slice()
            } else {
                cells
            };
            let has_text = painter.row(
                cells,
                prompt_end,
                !alternate,
                previous == Some(line - 1),
                selected,
            );
            if let Some(cursor) = cursor.filter(|cursor| cursor.line == grid_line) {
                screen.cursor = Some((screen.rows.len(), cursor.column.0));
            }
            screen.rows.push(ScreenRow {
                line,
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
        screen.content = painter.finish();
        screen
    }
}

fn paste_bytes(value: &str, mode: TermMode) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        format!("\x1b[200~{}\x1b[201~", value.replace('\x1b', "")).into_bytes()
    } else if value.contains('\n') {
        value.replace('\n', "\r").into_bytes()
    } else {
        value.as_bytes().to_vec()
    }
}

impl Emulator {
    fn at_prompt(&self) -> bool {
        !self.grid.mode().contains(TermMode::ALT_SCREEN) && self.history.at_prompt(self.grid.grid())
    }

    fn advance(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let mut sequences = TerminalSequences::default();
            let consumed = self
                .sequence_parser
                .advance_until_terminated(&mut sequences, bytes);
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
                ScreenClear::Below | ScreenClear::All => {
                    let cursor = self.grid.grid().cursor.point;
                    let full_screen = matches!(sequences.clear, ScreenClear::All)
                        || (cursor.line.0 == 0 && cursor.column.0 == 0);
                    let clear_scrollback = full_screen
                        && !self.grid.mode().contains(TermMode::ALT_SCREEN)
                        && (self.clear_requested_at.is_some()
                            || (self.awaiting_prompt
                                && self.history.submitted_clear(self.grid.grid())));
                    self.parse(|parser, grid| parser.advance(grid, parsed));
                    if full_screen {
                        self.finish_clear(clear_scrollback);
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
                directory.record(&mut self.directory);
                self.complete_command();
            }
        }
    }

    fn finish_clear(&mut self, clear_scrollback: bool) {
        if !self.grid.mode().contains(TermMode::ALT_SCREEN)
            && self.parser.sync_timeout().sync_timeout().is_none()
        {
            self.history.clear_screen();
            self.selection.reset();
            if clear_scrollback {
                self.clear_requested_at = None;
                self.parse(|_, grid| grid.clear_screen(ClearMode::Saved));
                self.history.restart_numbering();
            }
        }
    }

    fn parse(&mut self, parse: impl FnOnce(&mut Processor, &mut Term<Replies>)) {
        let before = self.grid.grid().history_size();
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
                self.history.advance(self.grid.grid(), before, pinned);
            }
            let synchronized = self.parser.sync_timeout().sync_timeout().is_some();
            self.history.compact(self.grid.grid_mut(), synchronized);
        } else if !alternate {
            self.history.enter_alternate(before);
        }
    }

    fn observe_prompt(&mut self) {
        if self.grid.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        let Some(prompt) = self.history.observe_prompt(self.grid.grid()) else {
            return;
        };
        let line = self.history.origin + self.grid.grid().cursor.point.line.0 as i64;
        if self
            .clear_requested_at
            .is_some_and(|submitted| line > submitted)
        {
            self.clear_requested_at = None;
        }
        if let Some(directory) = prompt.directory {
            directory.record(&mut self.directory);
        }
        if prompt.ran_mkdir {
            self.completed_mkdirs = self.completed_mkdirs.wrapping_add(1);
        }
        self.complete_command();
    }

    fn complete_command(&mut self) {
        if std::mem::take(&mut self.awaiting_prompt) {
            self.completed_commands = self.completed_commands.wrapping_add(1);
        }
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
enum ScreenClear {
    #[default]
    None,
    Below,
    All,
}

#[derive(Default)]
struct TerminalSequences {
    clear: ScreenClear,
    alternate: Option<bool>,
    directory: Option<Directory>,
}

impl Perform for TerminalSequences {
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
    }

    fn terminated(&self) -> bool {
        self.alternate.is_some() || !matches!(self.clear, ScreenClear::None)
    }
}
