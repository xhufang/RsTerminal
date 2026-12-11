use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Direction, Line};
use alacritty_terminal::term::cell::Cell;
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::vte::ansi::{CursorShape, NamedPrivateMode, Processor};
use alacritty_terminal::vte::{Params, Parser, Perform};
use iced::Color;
use iced::keyboard::{Key, Modifiers, key::Named};
use iced::widget::text::Span;
use uuid::Uuid;

mod directory;
mod highlight;
mod history;
pub(crate) mod keyboard;
mod paint;
pub(crate) mod paste_setup;
mod recommendation;
mod search;
mod selection;
mod undo;

use directory::Directory;
use history::{EditableInput, History, LogicalRows, is_clear_command};
use paint::{Painter, Palette, content_end};
pub(crate) use recommendation::{
    CommandHistory, CommandHistoryStore, HistorySource, SavedCommand, Suggestion,
};
#[cfg(windows)]
pub(crate) use recommendation::{HistoryRelocationProgress, HistoryRelocationUpdate};
use search::SearchHighlights;
pub(crate) use search::{SearchResult, SearchUpdate, literal_regex};
pub(crate) use selection::{MouseSelection, SelectionPoint};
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
pub(crate) const DELETE_KEY: [u8; 4] = *b"\x1b[3~";

pub(crate) enum Input<'a> {
    Bytes(Vec<u8>),
    Key(Vec<u8>),
    Cut(&'a mut Option<String>),
    Undo,
    Redo,
    FlushCommandHistory,
    SelectCommand(CommandSelectionTarget),
    FinishSelection {
        revision: u64,
    },
    CollapseSelection(Direction),
    Paste {
        text: &'a str,
        selection: Option<CommandSelection>,
    },
    AcceptSuggestion(&'a Suggestion),
    SubmitContinuation {
        origin: &'a ContinuationOrigin,
        text: &'a str,
        windows_shell: Option<WindowsShell>,
    },
    ClearContinuation(&'a ContinuationOrigin),
    RestoreContinuation {
        origin: &'a ContinuationOrigin,
        text: &'a str,
    },
    ProtocolKey {
        key: &'a keyboard::KeyInput,
        report_release: &'a mut bool,
    },
    ReleaseProtocolKey {
        key: &'a keyboard::KeyInput,
        modifiers: Modifiers,
    },
    Command {
        text: &'a str,
        has_next: bool,
        cmd_continuation: bool,
    },
    ExtendSelection {
        revision: u64,
        point: SelectionPoint,
    },
}

pub(crate) enum CommandSelectionTarget {
    Step(Direction),
    Edge(Direction),
    Point(SelectionPoint),
    All,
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

pub(crate) struct Screen {
    pub content: ScreenContent,
    pub foreground: Color,
    pub background: Color,
    pub cursor_color: Color,
    pub rows: Vec<ScreenRow>,
    pub cursor: Option<(usize, usize)>,
    pub completion_position: Option<(usize, usize)>,
    pub continuation_position: Option<(usize, usize)>,
    pub columns: usize,
    pub selection_revision: u64,
    pub scroll_position: Option<ScrollPosition>,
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
            rows: Vec::new(),
            cursor: None,
            completion_position: None,
            continuation_position: None,
            columns: 0,
            selection_revision: 0,
            scroll_position: None,
            searchable: false,
        }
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
    recommendations: Option<recommendation::History>,
    search_revision: u64,
    output_revision: u64,
    selection: Selection,
    undo: undo::History,
    directory: Option<Directory>,
    awaiting_prompt: bool,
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
    emulator: Mutex<Emulator>,
    visible: AtomicBool,
    redraw_pending: AtomicBool,
    paste_waiting: AtomicBool,
}

impl Terminal {
    pub fn new(
        size: Size,
        commands: Option<CommandHistory>,
        local_shell: Option<WindowsShell>,
    ) -> Self {
        let replies = Replies::default();
        let config = Config {
            scrolling_history: GRID_HISTORY_LIMIT,
            kitty_keyboard: true,
            ..Config::default()
        };
        Self {
            emulator: Mutex::new(Emulator {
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
                awaiting_prompt: false,
                prompt_revision: 0,
                paste_setup: None,
                clear_input: ClearInput::default(),
                clear_requested_at: None,
                clear_output: ClearOutput::default(),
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
        if !bytes.is_empty() {
            terminal.output_revision = terminal.output_revision.wrapping_add(1);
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
        terminal.output_revision = terminal.output_revision.wrapping_add(1);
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
        let terminal = self.emulator.lock().unwrap();
        if revision != terminal.selection.revision || self.paste_waiting.load(Ordering::Acquire) {
            return None;
        }
        let input = terminal
            .editable_input()
            .filter(|input| input.contains_line(line))?;
        Some(input.start..=input.end)
    }

    pub fn select_mouse(&self, revision: u64, target: MouseSelection) -> bool {
        let mut terminal = self.emulator.lock().unwrap();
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
        let mut terminal = self.emulator.lock().unwrap();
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
        let terminal = self.emulator.lock().unwrap();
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
            .unwrap()
            .editable_selection()
            .map(|(_, selection)| selection)
    }

    pub fn has_editable_command(&self) -> bool {
        self.emulator.lock().unwrap().editable_input().is_some()
    }

    pub fn continuation_origin(&self) -> Option<ContinuationOrigin> {
        let terminal = self.emulator.lock().unwrap();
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
        self.emulator.lock().unwrap().undo.pending()
    }

    pub fn watch_paste_setup(&self, id: Option<Uuid>) {
        self.emulator.lock().unwrap().paste_setup = id.map(|id| (id, None));
    }

    pub fn paste_setup_reply(&self, id: Uuid) -> Option<paste_setup::Reply> {
        self.emulator
            .lock()
            .unwrap()
            .paste_setup
            .filter(|(current, _)| *current == id)
            .and_then(|(_, reply)| reply)
    }

    pub fn clear_command_undo(&self) {
        self.emulator.lock().unwrap().undo = undo::History::default();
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
        send: impl FnOnce(Vec<u8>, Option<Arc<[u8]>>) -> Result<(), &'static str>,
    ) -> Result<bool, &'static str> {
        // Keep input tracking and queueing atomic with respect to incoming output.
        let mut terminal = self.emulator.lock().unwrap();
        let mode = *terminal.grid.mode();
        let alternate = mode.contains(TermMode::ALT_SCREEN);
        let mut cut = None;
        let mut undo_update = undo::Update::Invalidate;
        let mut grouped_edit = false;
        let mut pasted_command = false;
        let mut submit_key = false;
        let mut record_submission = false;
        let mut continues_cmd = false;
        let mut cmd_start = None;
        let mut release_report = None;
        let mut typed_text = None;
        let filled_suggestion = matches!(&input, Input::AcceptSuggestion(_));
        let was_browsing_history = terminal
            .recommendations
            .as_ref()
            .is_some_and(|history| history.browsing_shell_history);
        // Moving within a recalled command should keep the history keys with the shell.
        let browsing_shell_history = match &input {
            Input::Key(bytes) => match bytes.as_slice() {
                [b'\x1b', b'[' | b'O', b'A' | b'B'] => true,
                [b'\x1b', b'[' | b'O', b'C' | b'D' | b'H' | b'F'] => was_browsing_history,
                _ => false,
            },
            Input::ProtocolKey { key, .. } => match key.key.as_ref() {
                Key::Named(Named::ArrowUp | Named::ArrowDown) => key.modifiers.is_empty(),
                Key::Named(
                    Named::ArrowLeft
                    | Named::ArrowRight
                    | Named::Home
                    | Named::End
                    | Named::Shift
                    | Named::Control
                    | Named::Alt
                    | Named::Super
                    | Named::Hyper
                    | Named::Meta,
                ) => was_browsing_history,
                _ => false,
            },
            _ => false,
        };
        let (bytes, command) = match input {
            Input::Bytes(bytes) => (bytes, None),
            Input::ProtocolKey {
                key,
                report_release,
            } => {
                let Some(bytes) = key.encode(mode) else {
                    return Ok(false);
                };
                submit_key = key.is_unmodified_enter();
                record_submission = submit_key;
                typed_text = key.text_for_edit();
                if !submit_key && terminal.recommendations.is_some() {
                    undo_update = terminal.prepare_protocol_key_edit(key);
                }
                release_report = Some((
                    report_release,
                    key.event == keyboard::KeyEvent::Press && key.reports_release(mode),
                ));
                (bytes, None)
            }
            Input::ReleaseProtocolKey { key, modifiers } => {
                let Some(bytes) = key.encode_release(mode, modifiers) else {
                    return Ok(false);
                };
                send(bytes, None)?;
                return Ok(true);
            }
            Input::Key(bytes) => {
                record_submission = bytes.as_slice() == b"\r";
                let delete = bytes.as_slice() == b"\x7f" || bytes.as_slice() == DELETE_KEY;
                let text = std::str::from_utf8(&bytes)
                    .ok()
                    .filter(|text| text.chars().all(|character| !character.is_control()));
                let bytes = if (delete || text.is_some())
                    && let Some((_, selection)) = terminal.editable_selection()
                {
                    let text = text.unwrap_or_default();
                    undo_update = terminal.prepare_undo_edit(undo::Change::Replace {
                        offset: selection.offset,
                        len: selection.len,
                        text,
                    });
                    grouped_edit = true;
                    replace_command_selection(selection, text.as_bytes(), mode)
                } else {
                    undo_update = match bytes.as_slice() {
                        b"\x7f" => terminal.prepare_undo_edit(undo::Change::Backspace),
                        key if key == DELETE_KEY => {
                            terminal.prepare_undo_edit(undo::Change::Delete)
                        }
                        b"\x1b[D" | b"\x1bOD" => terminal.prepare_undo_motion(undo::Motion::Left),
                        b"\x1b[C" | b"\x1bOC" => terminal.prepare_undo_motion(undo::Motion::Right),
                        b"\x1b[H" | b"\x1bOH" => terminal.prepare_undo_motion(undo::Motion::Start),
                        b"\x1b[F" | b"\x1bOF" => terminal.prepare_undo_motion(undo::Motion::End),
                        _ => text.map_or(undo::Update::Invalidate, |text| {
                            terminal.prepare_undo_edit(undo::Change::Type(text))
                        }),
                    };
                    bytes
                };
                (bytes, None)
            }
            Input::Cut(clipboard) => {
                let Some((input, selection)) = terminal.editable_selection() else {
                    return Ok(false);
                };
                cut = Some((clipboard, input.text(selection.start, selection.end)));
                undo_update = terminal.prepare_undo_edit(undo::Change::Replace {
                    offset: selection.offset,
                    len: selection.len,
                    text: "",
                });
                grouped_edit = true;
                (replace_command_selection(selection, &[], mode), None)
            }
            Input::Undo => {
                return terminal
                    .apply_command_history(Some(undo::Direction::Undo), |bytes| send(bytes, None));
            }
            Input::Redo => {
                return terminal
                    .apply_command_history(Some(undo::Direction::Redo), |bytes| send(bytes, None));
            }
            Input::FlushCommandHistory => {
                return terminal.apply_command_history(None, |bytes| send(bytes, None));
            }
            Input::SelectCommand(target) => {
                return terminal.select_in_command(target, |bytes| send(bytes, None));
            }
            Input::FinishSelection { revision } => {
                if revision != terminal.selection.revision
                    || self.paste_waiting.load(Ordering::Acquire)
                {
                    return Ok(false);
                }
                return terminal.finish_pointer_selection(|bytes| send(bytes, None));
            }
            Input::CollapseSelection(direction) => {
                return terminal.collapse_selection(direction, |bytes| send(bytes, None));
            }
            Input::Paste { text, selection } => {
                pasted_command = !mode.contains(TermMode::BRACKETED_PASTE) && text.contains('\n');
                let bytes = paste_bytes(text, mode);
                let bytes = if let Some(selection) = selection {
                    if !terminal
                        .editable_selection()
                        .is_some_and(|(_, current)| current == selection)
                    {
                        return Err("The command selection changed. Paste again.");
                    }
                    undo_update = terminal.prepare_undo_edit(undo::Change::Replace {
                        offset: selection.offset,
                        len: selection.len,
                        text,
                    });
                    grouped_edit = true;
                    replace_command_selection(selection, &bytes, mode)
                } else {
                    undo_update = terminal.prepare_undo_edit(undo::Change::Paste(text));
                    bytes
                };
                (bytes, None)
            }
            Input::AcceptSuggestion(suggestion) => {
                if self.paste_waiting.load(Ordering::Acquire)
                    || !terminal.suggestion_is_current(suggestion)
                {
                    return Ok(false);
                }
                let suffix = suggestion.suffix();
                undo_update = terminal.prepare_undo_edit(undo::Change::Paste(suffix));
                (paste_bytes(suffix, mode), None)
            }
            Input::ClearContinuation(origin) => {
                let input = terminal.continuation_input(origin)?;
                if input.is_empty() {
                    return Ok(false);
                }
                (erase_command(&input, mode), None)
            }
            Input::RestoreContinuation { origin, text } => {
                let input = terminal.continuation_input(origin)?;
                if input.text(input.start, input.end) == text {
                    return Ok(false);
                }
                if !input.is_empty() || text.chars().any(char::is_control) {
                    return Err("The original command could not be restored.");
                }
                (paste_bytes(text, mode), None)
            }
            Input::SubmitContinuation {
                origin,
                text,
                windows_shell,
            } => {
                if text
                    .chars()
                    .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
                {
                    return Err("The continuation contains a control character.");
                }
                let input = terminal.continuation_input(origin)?;
                if let Some(shell) = windows_shell
                    && terminal.history.windows_shell() != Some(shell)
                {
                    return Err("The terminal input changed. The continuation was kept.");
                }
                if windows_shell == Some(WindowsShell::Cmd) {
                    cmd_start = Some(input.start.line);
                }
                let mut bytes = Vec::new();
                if origin.command != text {
                    if !mode.contains(TermMode::BRACKETED_PASTE) && text.contains(['\n', '\t']) {
                        return Err(paste_setup::REQUIRED);
                    }
                    if !input.is_empty() {
                        bytes = erase_command(&input, mode);
                    }
                    if !text.is_empty() {
                        bytes.extend(paste_bytes(text, mode));
                    }
                    pasted_command = true;
                }
                if mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC) {
                    bytes.extend_from_slice(b"\x1b[13u");
                } else {
                    bytes.push(b'\r');
                }
                submit_key = true;
                (bytes, None)
            }
            Input::ExtendSelection { revision, point } => {
                if revision != terminal.selection.revision
                    || self.paste_waiting.load(Ordering::Acquire)
                {
                    return Ok(false);
                }
                return terminal.select_in_command(CommandSelectionTarget::Point(point), |bytes| {
                    send(bytes, None)
                });
            }
            Input::Command {
                text,
                has_next,
                cmd_continuation,
            } => {
                continues_cmd = cmd_continuation && terminal.at_cmd_continuation();
                let at_prompt = terminal.at_prompt()
                    && (!cmd_continuation
                        || terminal.history.windows_shell() == Some(WindowsShell::Cmd));
                if !at_prompt && !continues_cmd {
                    return Ok(false);
                }
                let mut bytes = paste_bytes(text, mode);
                bytes.push(b'\r');
                (bytes, Some((text, has_next)))
            }
        };
        let submit = submit_key
            || command.is_some()
            || pasted_command
            || matches!(bytes.as_slice(), b"\r" | b"\n");
        let cancel = bytes.as_slice() == b"\x03";
        let cancel_clear = cancel || bytes.as_slice() == b"\x0c";
        let mut clear_input = terminal.clear_input;
        if !submit {
            clear_input.advance(typed_text.map_or(bytes.as_slice(), str::as_bytes));
        }
        let clear_requested = submit
            && !alternate
            && !pasted_command
            && !continues_cmd
            && terminal.is_clear_submission(command.map(|(text, _)| text), clear_input);
        let directory = if submit && !alternate {
            terminal
                .directory
                .as_ref()
                .map(|directory| directory.path.clone())
        } else {
            None
        };
        let recommendation = if record_submission && !self.paste_waiting.load(Ordering::Acquire) {
            terminal.submitted_recommendation()
        } else {
            None
        };
        let record_after_prompt = matches!(
            recommendation,
            Some(recommendation::Submission::AwaitPrompt)
        );
        send(bytes, directory)?;
        let output_revision = terminal.output_revision;
        if let Some(history) = &mut terminal.recommendations {
            history.last_input_at = Some(output_revision);
            history.filled_suggestion = filled_suggestion;
            history.browsing_shell_history = browsing_shell_history;
            if let Some(recommendation::Submission::Ready(entry)) = recommendation {
                history.record(entry);
            }
        }
        if let Some((report_release, value)) = release_report {
            *report_release = value;
        }
        if let Some((clipboard, text)) = cut {
            *clipboard = Some(text);
        }
        if submit || cancel {
            terminal.undo = undo::History::default();
        } else {
            terminal.undo.local_required |= grouped_edit;
            terminal.undo.apply(undo_update);
        }
        terminal.selection.reset();
        if alternate {
            terminal.clear_input = ClearInput::default();
            terminal.clear_requested_at = None;
        } else if submit {
            let line = terminal.history.origin + terminal.grid.grid().cursor.point.line.0 as i64;
            terminal.clear_requested_at = clear_requested.then_some(line);
            terminal.clear_input = ClearInput::default();
            terminal.awaiting_prompt = true;
            let Emulator { grid, history, .. } = &mut *terminal;
            if continues_cmd {
                history.continue_cmd(grid.grid());
            } else {
                history.submit(
                    grid.grid(),
                    command.is_some_and(|(_, has_next)| has_next),
                    cmd_start,
                    record_after_prompt,
                );
            }
        } else {
            terminal.clear_input = clear_input;
            if cancel_clear {
                terminal.clear_requested_at = None;
            }
            if cancel {
                terminal.history.cancel_prompt();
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
            directory: terminal
                .directory
                .as_ref()
                .map(|directory| directory.path.clone()),
            completed_mkdirs: terminal.completed_mkdirs,
        }
    }

    pub fn set_visible(&self, visible: bool) {
        self.visible.store(visible, Ordering::Relaxed);
    }

    pub fn queue_redraw(&self) -> bool {
        // Echo can finish a pending undo or allow the next pasted command in an inactive tab.
        let notify = self.visible.load(Ordering::Relaxed) || {
            let terminal = self.emulator.lock().unwrap();
            terminal.paste_setup.is_some()
                || terminal.undo.pending()
                || (self.paste_waiting.load(Ordering::Acquire)
                    && (terminal.at_prompt() || terminal.at_cmd_continuation()))
        };
        notify && !self.redraw_pending.swap(true, Ordering::AcqRel)
    }

    pub fn redraw(&self) {
        self.redraw_pending.store(false, Ordering::Release);
    }

    pub fn screen(
        &self,
        appearance: Appearance,
        search: Option<(&SearchResult, Option<usize>)>,
        continuation: Option<&ContinuationOrigin>,
        completion: Option<&Suggestion>,
    ) -> Screen {
        let terminal = self.emulator.lock().unwrap();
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
        let mut painter = Painter::new(&palette, grid.columns(), grid.screen_lines());
        let mut screen = Screen {
            foreground: palette.foreground,
            background: palette.background,
            cursor_color: palette.cursor,
            rows: Vec::with_capacity(grid.screen_lines()),
            columns: grid.columns(),
            selection_revision: terminal.selection.revision,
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
                screen.cursor = Some((screen.rows.len(), cursor.column.0));
            }
            screen.rows.push(ScreenRow {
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
        screen.content = painter.finish();
        if let Some(suggestion) = completion
            && !self.paste_waiting.load(Ordering::Acquire)
            && terminal.suggestion_is_current(suggestion)
        {
            screen.completion_position = screen.cursor;
        }
        if let Some(origin) = continuation
            && !alternate
            && !scroll_position.is_some_and(|position| position.offset < position.max_offset)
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

    pub fn command_suggestions(&self, history_only: bool) -> Vec<Suggestion> {
        if self.paste_waiting.load(Ordering::Acquire) {
            return Vec::new();
        }
        let terminal = self.emulator.lock().unwrap();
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
        let builtins = (!history_only && history.source().uses_builtins())
            .then(|| recommendation::builtins(&prefix))
            .into_iter()
            .flatten();
        let mut suggestions = Vec::<Suggestion>::new();
        for command in history
            .matching(&prefix, !history_only)
            .into_iter()
            .chain(builtins.map(Arc::from))
        {
            if !suggestions
                .iter()
                .any(|item| item.command() == command.as_ref())
            {
                suggestions.push(Suggestion::new(command, prefix.clone(), origin));
                if suggestions.len() == recommendation::LIST_LIMIT {
                    break;
                }
            }
        }
        suggestions
    }

    pub fn suggestion_is_current(&self, suggestion: &Suggestion) -> bool {
        !self.paste_waiting.load(Ordering::Acquire)
            && self
                .emulator
                .lock()
                .unwrap()
                .suggestion_is_current(suggestion)
    }
}

pub(crate) fn cursor_key(direction: u8, application_cursor: bool) -> [u8; 3] {
    let prefix = if application_cursor { b'O' } else { b'[' };
    [0x1b, prefix, direction]
}

fn command_position_keys(offset: usize, mode: TermMode) -> Vec<u8> {
    let application_cursor = mode.contains(TermMode::APP_CURSOR);
    // Position relative to the prompt even if a previous cursor move has not echoed yet.
    let mut bytes = cursor_key(b'H', application_cursor).to_vec();
    bytes.extend(std::iter::repeat_n(cursor_key(b'C', application_cursor), offset).flatten());
    bytes
}

fn erase_command(input: &EditableInput<'_>, mode: TermMode) -> Vec<u8> {
    let mut bytes = command_position_keys(0, mode);
    bytes.extend(std::iter::repeat_n(DELETE_KEY, input.offset(input.end)).flatten());
    bytes
}

fn replace_command_selection(
    selection: CommandSelection,
    replacement: &[u8],
    mode: TermMode,
) -> Vec<u8> {
    let mut bytes = command_position_keys(selection.offset, mode);
    bytes.extend(std::iter::repeat_n(DELETE_KEY, selection.len).flatten());
    bytes.extend_from_slice(replacement);
    bytes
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
        recommendation::Entry::from_input(text).map(Submission::Ready)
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
                directory.record(&mut self.directory);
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
                self.history.advance(self.grid.grid(), before, pinned);
            }
            self.history.compact(self.grid.grid_mut(), synchronized);
        } else if !alternate {
            self.history.enter_alternate(before);
        }
        if !synchronized && (self.clear_output.screen || self.clear_output.scrollback) {
            self.finish_clear(now_alternate);
        }
    }

    fn observe_prompt(&mut self) {
        if self.grid.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        let Some(prompt) = self.history.observe_prompt(self.grid.grid()) else {
            return;
        };
        self.prompt_revision = self.prompt_revision.wrapping_add(1);
        self.undo = undo::History::default();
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
        if let Some(history) = &self.recommendations
            && let Some(text) = prompt.submitted_command
            && let Some(entry) = recommendation::Entry::from_input(text.trim_end_matches(' '))
        {
            history.record(entry);
        }
        if prompt.ran_mkdir {
            self.completed_mkdirs = self.completed_mkdirs.wrapping_add(1);
        }
        self.awaiting_prompt = false;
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
    clear: ScreenClear,
    alternate: Option<bool>,
    directory: Option<Directory>,
    paste_setup: Option<(Uuid, paste_setup::Reply)>,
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
        self.alternate.is_some() || !matches!(self.clear, ScreenClear::None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::keyboard::{
        Location,
        key::{NativeCode, Physical},
    };

    #[test]
    fn keeps_continuation_input_available_while_browsing_scrollback() {
        let terminal = Terminal::new(
            Size {
                columns: 40,
                rows: 3,
            },
            None,
            None,
        );
        let _ = terminal.advance(b"one\r\ntwo\r\nthree\r\nuser@host:~$ ");
        let _ = terminal.advance(b"echo one");
        let origin = terminal.continuation_origin().unwrap();
        let submit = |text| Input::SubmitContinuation {
            origin: &origin,
            text,
            windows_shell: None,
        };
        assert_eq!(
            terminal.send_input(submit("echo one\necho two"), |_, _| {
                panic!("multiline input reached the shell without bracketed paste")
            }),
            Err(paste_setup::REQUIRED)
        );

        terminal.scroll(Scroll::Top);
        let screen = terminal.screen(Appearance::Light, None, Some(&origin), None);
        assert!(screen.continuation_position.is_none());
        assert_eq!(terminal.continuation_origin().unwrap().command, "echo one");
        assert!(!terminal.has_editable_command());

        terminal.seek_scroll(1.0);
        let screen = terminal.screen(Appearance::Light, None, Some(&origin), None);
        assert!(screen.continuation_position.is_some());

        terminal.scroll(Scroll::Top);
        assert_eq!(
            terminal.send_input(submit("echo one"), |bytes, _| {
                assert_eq!(bytes, b"\r");
                Ok(())
            }),
            Ok(true)
        );
    }

    #[test]
    fn restarts_numbering_when_synchronized_output_erases_scrollback() {
        let terminal = Terminal::new(
            Size {
                columns: 40,
                rows: 3,
            },
            None,
            None,
        );
        let _ = terminal.advance(b"one\r\ntwo\r\nthree\r\n");
        let _ = terminal.advance(b"\x1b[?2026h\x1b[3J");
        {
            let emulator = terminal.emulator.lock().unwrap();
            let grid = emulator.grid.grid();
            assert!(grid.history_size() > 0);
            assert!(emulator.history.screen_numbers(grid)[0] > 1);
        }

        let _ = terminal.advance(b"\x1b[?2026l");
        let emulator = terminal.emulator.lock().unwrap();
        let grid = emulator.grid.grid();
        assert_eq!(grid.history_size(), 0);
        assert_eq!(emulator.history.screen_numbers(grid)[0], 1);
    }

    #[test]
    fn recognizes_clear_typed_with_enhanced_keys_before_the_shell_echoes_it() {
        let terminal = Terminal::new(
            Size {
                columns: 40,
                rows: 3,
            },
            None,
            None,
        );
        let _ = terminal.advance(b"one\r\ntwo\r\nthree\r\nuser@host:~$ \x1b[>8u");
        for key in "clear"
            .chars()
            .map(|character| Key::Character(character.to_string().into()))
            .chain(std::iter::once(Key::Named(Named::Enter)))
        {
            let key = keyboard::KeyInput {
                modified_key: key.clone(),
                key,
                physical_key: Physical::Unidentified(NativeCode::Unidentified),
                location: Location::Standard,
                modifiers: Modifiers::empty(),
                text: None,
                event: keyboard::KeyEvent::Press,
            };
            let mut report_release = false;
            assert_eq!(
                terminal.send_input(
                    Input::ProtocolKey {
                        key: &key,
                        report_release: &mut report_release
                    },
                    |bytes, _| {
                        assert!(bytes.starts_with(b"\x1b["));
                        Ok(())
                    },
                ),
                Ok(true)
            );
        }
        let _ = terminal.advance(b"\x1b[H\x1b[2Juser@host:~$ ");

        let emulator = terminal.emulator.lock().unwrap();
        let grid = emulator.grid.grid();
        assert_eq!(grid.history_size(), 0);
        assert_eq!(emulator.history.screen_numbers(grid)[0], 1);
    }
}
