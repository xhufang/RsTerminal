use alacritty_terminal::grid::Scroll;
use alacritty_terminal::term::TermMode;
use uuid::Uuid;

use super::{Session, Workspace};
use crate::ssh::MAX_INPUT_BYTES;
use crate::terminal::Input;

#[derive(Clone, Copy, Debug)]
pub(crate) enum PasteAction {
    Cancel,
    Block,
    RunLines,
}

pub(crate) struct PasteDialog {
    session: usize,
    tab: Uuid,
    pub text: String,
}

impl Workspace {
    pub fn terminal_clipboard(
        &mut self,
        id: usize,
        tab: Uuid,
        value: Option<String>,
        fallback: bool,
    ) {
        if self.paste_dialog.is_some() || !self.paste_target(id, tab) {
            return;
        }
        let Some(session) = self.sessions.get_mut(&id) else {
            return;
        };
        let Some(value) = value.filter(|value| !value.is_empty()) else {
            if fallback {
                session.send_user_input(Input::Bytes(vec![0x16]));
            }
            return;
        };
        let value = value.replace("\r\n", "\n").replace('\r', "\n");
        if value.len() > MAX_INPUT_BYTES {
            session.input_error = Some("Paste is too large (64 KiB maximum)");
        } else if value.contains('\n') {
            self.paste_dialog = Some(PasteDialog {
                session: id,
                tab,
                text: value,
            });
        } else {
            session.send_user_input(Input::Paste(&value));
        }
    }

    pub fn terminal_paste_action(&mut self, action: PasteAction) {
        let Some(dialog) = self.paste_dialog.take() else {
            return;
        };
        if matches!(action, PasteAction::Cancel) || !self.paste_target(dialog.session, dialog.tab) {
            return;
        }
        let Some(session) = self.sessions.get_mut(&dialog.session) else {
            return;
        };
        match action {
            PasteAction::Cancel => {}
            PasteAction::Block => session.send_user_input(Input::Paste(&dialog.text)),
            PasteAction::RunLines => {
                session.paste_lines = dialog
                    .text
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    .map(str::to_owned)
                    .collect();
                session.input_error = None;
                if let Some(screen) = &session.screen {
                    screen.set_paste_waiting(!session.paste_lines.is_empty());
                    screen.scroll(Scroll::Bottom);
                }
                session.advance_terminal_paste();
            }
        }
    }

    fn paste_target(&self, id: usize, tab: Uuid) -> bool {
        self.terminal_focused
            && self.active == Some(id)
            && self.trust.is_empty()
            && self.group_draft.is_none()
            && self.editor.is_none()
            && self.management.is_none()
            && self.tree_menu.is_none()
            && self.tab_menu.is_none()
            && self.file_menu.is_none()
            && self.directory_draft.is_none()
            && self.file_task.is_none()
            && self
                .sessions
                .get(&id)
                .is_some_and(|session| session.is_connected() && session.terminal_id() == Some(tab))
    }

    pub fn check_terminal_paste(&mut self) {
        if self.paste_dialog.as_ref().is_some_and(|dialog| {
            self.sessions.get(&dialog.session).is_none_or(|session| {
                !session.is_connected() || session.terminal_id() != Some(dialog.tab)
            })
        }) {
            self.paste_dialog = None;
        }
    }
}

impl Session {
    pub fn send_user_input(&mut self, input: Input<'_>) {
        self.cancel_terminal_paste();
        self.input_error = self.send_terminal(input).err();
        if let Some(screen) = &self.screen {
            screen.scroll(Scroll::Bottom);
        }
    }

    pub fn supports_bracketed_paste(&self) -> bool {
        self.screen
            .as_ref()
            .is_some_and(|screen| screen.modes().contains(TermMode::BRACKETED_PASTE))
    }

    pub fn remaining_paste_lines(&self) -> usize {
        self.paste_lines.len()
    }

    pub fn cancel_terminal_paste(&mut self) {
        if !self.paste_lines.is_empty()
            && let Some(screen) = &self.screen
        {
            screen.set_paste_waiting(false);
        }
        self.paste_lines.clear();
    }

    pub(super) fn advance_terminal_paste(&mut self) {
        let Some(line) = self.paste_lines.front() else {
            return;
        };
        match self.send_terminal(Input::Command {
            text: line,
            has_next: self.paste_lines.len() > 1,
        }) {
            Ok(true) => {
                self.paste_lines.pop_front();
                if self.paste_lines.is_empty()
                    && let Some(screen) = &self.screen
                {
                    screen.set_paste_waiting(false);
                }
            }
            Ok(false) => {}
            Err(error) => {
                self.cancel_terminal_paste();
                self.input_error = Some(error);
            }
        }
    }
}
