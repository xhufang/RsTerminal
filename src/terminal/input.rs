use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use alacritty_terminal::index::Direction;
use alacritty_terminal::term::TermMode;
use iced::keyboard::{Key, Modifiers, key::Named};

use super::{
    ClearInput, CommandSelection, ContinuationOrigin, EditableInput, Emulator, SelectionPoint,
    Suggestion, Terminal, WindowsShell, keyboard, paste_setup, recommendation, undo,
};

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
    InsertHistory(&'a str),
    RestoreDirectory(&'a str),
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

impl Input<'_> {
    fn browsing_history(&self, emulator: &Emulator) -> bool {
        let was_browsing_history = emulator
            .recommendations
            .as_ref()
            .is_some_and(|history| history.browsing_shell_history);
        // Moving within a recalled command should keep the history keys with the shell.
        match self {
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
        }
    }
}

impl Terminal {
    pub fn send_input(
        &self,
        input: Input<'_>,
        send: impl FnOnce(Vec<u8>, Option<Arc<[u8]>>) -> Result<(), &'static str>,
    ) -> Result<bool, &'static str> {
        // Keep input tracking and queueing atomic with respect to incoming output.
        let mut terminal = self.mutate();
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
        let filled_suggestion =
            matches!(&input, Input::AcceptSuggestion(_) | Input::InsertHistory(_));
        let browsing_shell_history = input.browsing_history(&terminal);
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
            Input::RestoreDirectory(path) => {
                // A false result waits for more output. All other outcomes
                // consume this attempt, including a prompt already at the target.
                if !terminal.restore_pending {
                    return Ok(true);
                }
                if terminal.prompt_revision == 0
                    || terminal.parser.sync_timeout().sync_timeout().is_some()
                {
                    return Ok(false);
                }
                terminal.restore_pending = false;
                if terminal.prompt_revision != 1
                    || !terminal
                        .history
                        .shell_prompt_for_restore(terminal.directory.is_some())
                    || !terminal.at_prompt()
                    || terminal
                        .live_command_input()
                        .is_none_or(|input| !input.is_empty())
                    || self.paste_waiting.load(Ordering::Acquire)
                    || terminal.undo.pending()
                    || terminal.paste_setup.is_some()
                    || terminal
                        .directory
                        .as_ref()
                        .is_some_and(|dir| dir.path.as_ref() == path.as_bytes())
                {
                    return Ok(true);
                }
                let Some(command) = super::Directory::restore_command(path) else {
                    return Ok(true);
                };
                let mut bytes = paste_bytes(&command, mode);
                bytes.push(b'\r');
                submit_key = true;
                (bytes, None)
            }
            Input::InsertHistory(text) => {
                // Validate the destination under the same lock as the write. A dialog can
                // stay open while the shell starts a program or enters a password prompt.
                if self.paste_waiting.load(Ordering::Acquire)
                    || terminal.live_command_input().is_none()
                    || terminal.undo.pending()
                    || terminal.paste_setup.is_some()
                    || text.is_empty()
                    || text.chars().any(char::is_control)
                {
                    return Err("Wait for an editable shell prompt or copy the command instead.");
                }
                undo_update = terminal.prepare_undo_edit(undo::Change::Paste(text));
                (paste_bytes(text, mode), None)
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
        // Never append an automatic command to input that has not echoed yet.
        terminal.restore_pending = false;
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
            // Keep the current path for command output, but require a new report at the next prompt.
            terminal.directory_reported = false;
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
            // Keep this independent of the scrollback, which can evict a long command's prompt.
            if !terminal.awaiting_prompt {
                terminal.command_started = terminal.history.has_prompt().then(Instant::now);
            }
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
}

pub(crate) fn cursor_key(direction: u8, application_cursor: bool) -> [u8; 3] {
    let prefix = if application_cursor { b'O' } else { b'[' };
    [0x1b, prefix, direction]
}

pub(super) fn command_position_keys(offset: usize, mode: TermMode) -> Vec<u8> {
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

pub(super) fn paste_bytes(value: &str, mode: TermMode) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        format!("\x1b[200~{}\x1b[201~", value.replace('\x1b', "")).into_bytes()
    } else if value.contains('\n') {
        value.replace('\n', "\r").into_bytes()
    } else {
        value.as_bytes().to_vec()
    }
}
