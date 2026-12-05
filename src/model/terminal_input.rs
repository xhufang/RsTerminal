use alacritty_terminal::grid::Scroll;
use alacritty_terminal::term::TermMode;
use iced::{Point, Task, clipboard};
use uuid::Uuid;

use super::{Session, Workspace};
use crate::Message;
use crate::ssh::MAX_INPUT_BYTES;
use crate::terminal::{
    CommandSelection, CommandSelectionTarget, Input, MouseSelection, SelectionPoint,
};

#[derive(Clone, Copy, Debug)]
pub(crate) enum PasteAction {
    Cancel,
    Block,
    RunLines,
}

pub(crate) struct PasteDialog {
    session: usize,
    tab: Uuid,
    selection: Option<CommandSelection>,
    pub text: String,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum TerminalMenuAction {
    Copy,
    Cut,
    Paste,
    SelectCommand,
    Find,
}

#[derive(Clone, Copy)]
pub(crate) struct TerminalMenu {
    session: usize,
    tab: Option<Uuid>,
    pub position: Point,
    pub can_copy: bool,
    pub can_cut: bool,
    pub can_paste: bool,
    pub can_select_command: bool,
    pub can_find: bool,
}

impl Workspace {
    pub fn open_terminal_menu(&mut self, id: usize, tab: Option<Uuid>, position: Point) -> bool {
        if !self.terminal_available(id) {
            return false;
        }
        let Some(session) = self
            .sessions
            .get(&id)
            .filter(|session| session.terminal_id() == tab)
        else {
            return false;
        };
        let Some(screen) = &session.screen else {
            return false;
        };
        let can_copy = screen.selected_text().is_some();
        let can_paste = tab.is_some() && session.is_connected();
        let can_find = screen.search_bounds().is_some();
        if !can_copy && !can_paste && !can_find {
            return false;
        }
        self.terminal_menu = Some(TerminalMenu {
            session: id,
            tab,
            position,
            can_copy,
            can_cut: can_paste && screen.command_selection().is_some(),
            can_paste,
            can_select_command: can_paste && screen.has_editable_command(),
            can_find,
        });
        self.terminal_focused = true;
        true
    }

    pub fn run_terminal_menu_action(&mut self, action: TerminalMenuAction) -> Task<Message> {
        let Some(menu) = self.terminal_menu.take() else {
            return Task::none();
        };
        if !self.terminal_available(menu.session) {
            return Task::none();
        }
        let Some(session) = self
            .sessions
            .get_mut(&menu.session)
            .filter(|session| session.terminal_id() == menu.tab)
        else {
            return Task::none();
        };
        let tab = menu.tab.filter(|_| session.is_connected());
        match action {
            TerminalMenuAction::Copy => {
                session.copy_terminal_selection().unwrap_or_else(Task::none)
            }
            TerminalMenuAction::Cut if tab.is_some() => {
                session.cut_terminal_selection().unwrap_or_else(Task::none)
            }
            TerminalMenuAction::Paste => tab.map_or_else(Task::none, |tab| {
                session.paste_from_clipboard(menu.session, tab, false)
            }),
            TerminalMenuAction::SelectCommand if tab.is_some() => {
                session.handle_command_input(Input::SelectCommand(CommandSelectionTarget::All));
                Task::none()
            }
            TerminalMenuAction::Find => self
                .open_terminal_search(menu.session)
                .unwrap_or_else(Task::none),
            _ => Task::none(),
        }
    }

    pub fn check_terminal_menu(&mut self) {
        if self.terminal_menu.is_some_and(|menu| {
            !self.trust.is_empty()
                || self
                    .sessions
                    .get(&menu.session)
                    .is_none_or(|session| session.terminal_id() != menu.tab)
        }) {
            self.terminal_menu = None;
        }
    }

    pub fn terminal_clipboard(
        &mut self,
        id: usize,
        tab: Uuid,
        value: Option<String>,
        fallback: bool,
        selection: Option<CommandSelection>,
    ) {
        if !self.terminal_input_target(id, tab) {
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
                selection,
                text: value,
            });
        } else {
            session.send_user_input(Input::Paste {
                text: &value,
                selection,
            });
        }
    }

    pub fn terminal_paste_action(&mut self, action: PasteAction) {
        let Some(dialog) = self.paste_dialog.take() else {
            return;
        };
        if matches!(action, PasteAction::Cancel)
            || !self.terminal_input_target(dialog.session, dialog.tab)
        {
            return;
        }
        let Some(session) = self.sessions.get_mut(&dialog.session) else {
            return;
        };
        match action {
            PasteAction::Cancel => {}
            PasteAction::Block => session.send_user_input(Input::Paste {
                text: &dialog.text,
                selection: dialog.selection,
            }),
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

    pub fn extend_terminal_selection(
        &mut self,
        id: usize,
        tab: Uuid,
        revision: u64,
        point: SelectionPoint,
    ) {
        self.pointer_terminal_input(id, tab, Input::ExtendSelection { revision, point });
    }

    pub fn finish_terminal_selection(
        &mut self,
        id: usize,
        tab: Option<Uuid>,
        revision: u64,
        selection: Option<MouseSelection>,
    ) {
        if !self.terminal_available(id) {
            return;
        }
        let Some(session) = self
            .sessions
            .get(&id)
            .filter(|session| session.terminal_id() == tab)
        else {
            return;
        };
        if let Some(selection) = selection
            && !session
                .screen
                .as_ref()
                .is_some_and(|screen| screen.select_mouse(revision, selection))
        {
            return;
        }
        if let Some(tab) = tab {
            self.pointer_terminal_input(id, tab, Input::FinishSelection { revision });
        }
    }

    fn pointer_terminal_input(&mut self, id: usize, tab: Uuid, input: Input<'_>) {
        if !self.terminal_input_target(id, tab) {
            return;
        }
        if let Some(session) = self.sessions.get_mut(&id) {
            match session.send_terminal(input) {
                Ok(true) => session.input_error = None,
                Ok(false) => {}
                Err(error) => session.input_error = Some(error),
            }
        }
    }

    fn terminal_input_target(&self, id: usize, tab: Uuid) -> bool {
        self.terminal_focused
            && self.terminal_available(id)
            && self
                .sessions
                .get(&id)
                .is_some_and(|session| session.is_connected() && session.terminal_id() == Some(tab))
    }

    pub(super) fn terminal_available(&self, id: usize) -> bool {
        #[cfg(windows)]
        if self.update_dialog.is_some() {
            return false;
        }
        self.active == Some(id)
            && self.paste_dialog.is_none()
            && self.terminal_menu.is_none()
            && self.trust.is_empty()
            && self.group_draft.is_none()
            && self.editor.is_none()
            && self.management.is_none()
            && self.tree_menu.is_none()
            && self.tab_menu.is_none()
            && self.file_menu.is_none()
            && self.directory_draft.is_none()
            && self.file_task.is_none()
            && self.remote_editor.is_none()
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
    pub fn copy_terminal_selection(&self) -> Option<Task<Message>> {
        self.screen.as_ref()?.selected_text().map(clipboard::write)
    }

    pub fn cut_terminal_selection(&mut self) -> Option<Task<Message>> {
        let mut cut = None;
        self.handle_command_input(Input::Cut(&mut cut))
            .then(|| cut.map_or_else(Task::none, clipboard::write))
    }

    pub fn paste_from_clipboard(&mut self, id: usize, tab: Uuid, fallback: bool) -> Task<Message> {
        let selection = self
            .screen
            .as_ref()
            .and_then(|screen| screen.command_selection());
        self.cancel_terminal_paste();
        clipboard::read().map(move |value| Message::PasteTerminal {
            session: id,
            tab,
            value,
            fallback,
            selection,
        })
    }

    pub(super) fn advance_command_history(&mut self) {
        if self
            .screen
            .as_ref()
            .is_some_and(|screen| screen.command_history_pending())
            && let Err(error) = self.send_terminal(Input::FlushCommandHistory)
        {
            self.input_error = Some(error);
        }
    }

    pub(super) fn clear_terminal_undo(&self) {
        if let Some(screen) = &self.screen {
            screen.clear_command_undo();
        }
    }

    pub fn handle_command_input(&mut self, input: Input<'_>) -> bool {
        let result = self.send_terminal(input);
        if result == Ok(false) {
            return false;
        }
        if result.is_ok() {
            self.cancel_terminal_paste();
        }
        self.input_error = result.err();
        true
    }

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
