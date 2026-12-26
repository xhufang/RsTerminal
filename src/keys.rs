use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::Direction;
use alacritty_terminal::term::TermMode;
use iced::Task;
use iced::keyboard::{self, Key, key::Named};
use iced::widget::operation;

use crate::model::settings;
use crate::model::{
    AuthChoice, RemoteEditorAction, SearchAction, TerminalContinuationAction, TerminalSendAction,
    Workspace,
};
use crate::terminal::keyboard::{ENHANCED_KEYS, KeyEvent, KeyInput, encode_legacy};
use crate::{
    CONNECTION_HOST, CONNECTION_KEY_PATH, CONNECTION_NAME, CONNECTION_PASSWORD, CONNECTION_PORT,
    CONNECTION_USER, DIRECTORY_NAME, DIRECTORY_PERMISSIONS, GROUP_NAME, Message, TERMINAL_FOCUS,
    TERMINAL_SEARCH, terminal, view,
};

fn focus_connection_field(previous: bool, key_path: bool) -> Task<Message> {
    let mut fields = vec![
        CONNECTION_NAME,
        CONNECTION_HOST,
        CONNECTION_USER,
        CONNECTION_PORT,
    ];
    if key_path {
        fields.push(CONNECTION_KEY_PATH);
    }
    fields.push(CONNECTION_PASSWORD);
    focus_field(fields, previous)
}

fn focus_field(fields: Vec<&'static str>, previous: bool) -> Task<Message> {
    Task::batch(
        fields.iter().enumerate().map(|(index, &id)| {
            operation::is_focused(id).map(move |focused| focused.then_some(index))
        }),
    )
    .collect()
    .then(move |focused| {
        let count = fields.len();
        let next = match (focused.into_iter().flatten().next(), previous) {
            (Some(index), true) => (index + count - 1) % count,
            (Some(index), false) => (index + 1) % count,
            (None, true) => count - 1,
            (None, false) => 0,
        };
        operation::focus(fields[next])
    })
}

impl Workspace {
    pub(super) fn key_pressed(&mut self, input: &KeyInput) -> Task<Message> {
        if self.consumed_enter == Some(input.physical_key) {
            if input.event == KeyEvent::Repeat {
                return Task::none();
            }
            self.consumed_enter = None;
        }
        let key = input.key.as_ref();
        let modifiers = input.modifiers;
        let text = input.text.as_deref();
        if self.close_prompt.is_some() {
            return if key == Key::Named(Named::Escape) {
                self.confirm_close(false)
            } else {
                Task::none()
            };
        }
        if let Some(prompt) = self.trust.front() {
            return if key == Key::Named(Named::Escape) {
                Task::done(Message::TrustHost {
                    id: prompt.id,
                    accept: false,
                })
            } else {
                Task::none()
            };
        }
        #[cfg(windows)]
        if let Some(state) = &self.update_dialog {
            return if key == Key::Named(Named::Escape) && modifiers.is_empty() && !state.busy() {
                Task::done(Message::CloseUpdate)
            } else {
                Task::none()
            };
        }
        if self.settings_dialog.is_some() {
            return if key == Key::Named(Named::Escape) && modifiers.is_empty() {
                Task::done(Message::Settings(settings::Action::Close))
            } else if modifiers == keyboard::Modifiers::CTRL
                && matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("f"))
            {
                operation::focus(settings::SEARCH)
            } else {
                Task::none()
            };
        }
        if let Some(dialog) = &self.tunnels.dialog {
            use crate::model::tunnels::{Action, Field};
            if key == Key::Named(Named::Escape) && modifiers.is_empty() {
                return Task::done(Message::Tunnel(Action::Cancel));
            }
            if key == Key::Named(Named::Tab) && (modifiers - keyboard::Modifiers::SHIFT).is_empty()
            {
                if dialog.socks_test().is_some() {
                    return focus_field(
                        vec![Field::Host.id(), Field::Port.id()],
                        modifiers.shift(),
                    );
                }
                let Some(draft) = &dialog.draft else {
                    return Task::none();
                };
                let mut fields = vec![Field::Name.id(), Field::Listen.id()];
                if draft.kind != crate::storage::TunnelKind::Dynamic {
                    fields.extend([Field::Host.id(), Field::Port.id()]);
                }
                return focus_field(fields, modifiers.shift());
            }
            return Task::none();
        }
        if self.tab_rename.is_some() {
            return if key == Key::Named(Named::Escape) {
                self.finish_tab_rename(false)
            } else {
                Task::none()
            };
        }
        if self.terminal_send_dialog.is_some() {
            return if key == Key::Named(Named::Escape) && modifiers.is_empty() {
                Task::done(Message::TerminalSend(TerminalSendAction::Cancel))
            } else {
                Task::none()
            };
        }
        if self.tab_menu.is_some() {
            return if key == Key::Named(Named::Escape) && modifiers.is_empty() {
                Task::done(Message::CloseTabMenu)
            } else {
                Task::none()
            };
        }
        if self.terminal_menu.is_some() {
            return if key == Key::Named(Named::Escape) && modifiers.is_empty() {
                Task::done(Message::CloseTerminalMenu)
            } else {
                Task::none()
            };
        }
        if self.directory_draft.is_some() {
            return match key {
                Key::Named(Named::Escape) if modifiers.is_empty() => {
                    Task::done(Message::CloseDirectoryEditor)
                }
                Key::Named(Named::Tab) if (modifiers - keyboard::Modifiers::SHIFT).is_empty() => {
                    operation::is_focused(DIRECTORY_NAME).then(|focused| {
                        operation::focus(if focused {
                            DIRECTORY_PERMISSIONS
                        } else {
                            DIRECTORY_NAME
                        })
                    })
                }
                _ => Task::none(),
            };
        }
        if let Some(menu) = self.pane_chooser {
            return if key == Key::Named(Named::Escape) && modifiers.is_empty() {
                Task::done(Message::Pane(menu.group, crate::model::PaneAction::Cancel))
            } else {
                Task::none()
            };
        }
        if self.file_menu.is_some() || self.file_modal() {
            return if key == Key::Named(Named::Escape) && modifiers.is_empty() {
                if self.transfers.open {
                    Task::done(Message::Transfer(
                        crate::model::transfers::TransferAction::Close,
                    ))
                } else if self.file_menu.is_some() {
                    Task::done(Message::CloseFileMenu)
                } else {
                    Task::done(Message::CloseFileForm)
                }
            } else {
                Task::none()
            };
        }
        if let Some(editor) = &self.remote_editor {
            let action = if key == Key::Named(Named::Escape) && modifiers.is_empty() {
                if editor.confirmation.is_some() {
                    Some(RemoteEditorAction::Cancel)
                } else if let Some(search) = &editor.search {
                    let action = if search.input.position_input.is_some() {
                        SearchAction::CancelPosition
                    } else {
                        SearchAction::Close
                    };
                    Some(RemoteEditorAction::Search(action))
                } else {
                    Some(RemoteEditorAction::Close)
                }
            } else if modifiers == keyboard::Modifiers::CTRL {
                match key {
                    Key::Character(value) if value.eq_ignore_ascii_case("s") => {
                        Some(RemoteEditorAction::Save)
                    }
                    Key::Character(value) if value.eq_ignore_ascii_case("f") => {
                        Some(RemoteEditorAction::OpenSearch {
                            use_selection: false,
                        })
                    }
                    _ => None,
                }
            } else {
                None
            };
            return action.map_or_else(Task::none, |action| {
                Task::done(Message::RemoteEditor(action))
            });
        }
        if self.tree_menu.is_some() || self.management.is_some() {
            return if key == Key::Named(Named::Escape) {
                Task::done(if self.management.is_some() {
                    Message::CloseManagement
                } else {
                    Message::CloseTreeMenu
                })
            } else {
                Task::none()
            };
        }
        if self.editor.is_some() || self.group_draft.is_some() {
            return match key {
                Key::Named(Named::Escape) if modifiers.is_empty() => {
                    Task::done(Message::CloseEditor)
                }
                Key::Named(Named::Tab) if (modifiers - keyboard::Modifiers::SHIFT).is_empty() => {
                    if let Some(draft) = &self.editor {
                        focus_connection_field(
                            modifiers.shift(),
                            draft.auth == AuthChoice::PrivateKey,
                        )
                    } else {
                        operation::focus(GROUP_NAME)
                    }
                }
                _ => Task::none(),
            };
        }
        if key == Key::Named(Named::Escape) && modifiers.is_empty() {
            if self.drag_tab.take().is_some() {
                return Task::none();
            }
            if self.file_path_input.is_some() {
                return self.focus_terminal();
            }
        }
        if let Some(id) = self.active {
            let session = self.sessions.get(&id);
            if self.terminal_focused
                && let Some(tab) = session
                    .filter(|session| session.continuation.is_some())
                    .and_then(|session| session.terminal_id())
            {
                if key == Key::Named(Named::Escape) && modifiers.is_empty() {
                    return self.terminal_continuation_action(
                        id,
                        tab,
                        TerminalContinuationAction::Cancel,
                    );
                }
                return operation::focus(TERMINAL_FOCUS);
            }
            let searching = session.is_some_and(|session| session.search.is_some());
            if searching && key == Key::Named(Named::Escape) && modifiers.is_empty() {
                return self
                    .cancel_terminal_search_position(id)
                    .unwrap_or_else(|| self.close_terminal_search(id));
            }
            if modifiers == keyboard::Modifiers::CTRL
                && matches!(key, Key::Character(value) if value.eq_ignore_ascii_case("f"))
            {
                if self.terminal_focused
                    && let Some(task) = self.open_terminal_search(id)
                {
                    return task;
                }
                if searching && !self.terminal_focused {
                    return operation::is_focused(TERMINAL_SEARCH).then(move |focused| {
                        if focused {
                            Task::done(Message::OpenTerminalSearch(id))
                        } else {
                            Task::none()
                        }
                    });
                }
            }
        }
        let Some(id) = self.active.filter(|_| self.terminal_focused) else {
            return if key == Key::Named(Named::Tab) && modifiers.shift() {
                operation::focus_previous()
            } else if key == Key::Named(Named::Tab) {
                operation::focus_next()
            } else {
                Task::none()
            };
        };
        if input.is_unmodified_enter()
            && self.file_path_input.is_none()
            && self
                .sessions
                .get(&id)
                .is_some_and(|session| session.can_reconnect())
        {
            if input.event == KeyEvent::Press {
                // Consume repeats as well, even if the new shell is already ready.
                self.consumed_enter = Some(input.physical_key);
                return self.retry_session(id);
            }
            return Task::none();
        }
        if modifiers.is_empty()
            && let Some(completion) = self
                .terminal_completion
                .as_mut()
                .filter(|menu| !menu.dismissed)
        {
            match key {
                Key::Named(Named::Escape) => {
                    self.dismiss_terminal_completion();
                    return Task::none();
                }
                Key::Named(Named::ArrowDown) => {
                    let index = completion
                        .selected
                        .map_or(0, |index| (index + 1) % completion.suggestions.len());
                    completion.selected = Some(index);
                    return view::reveal_terminal_completion(
                        completion.scroll_id(),
                        index,
                        self.terminal_metrics,
                    );
                }
                Key::Named(Named::ArrowUp) => {
                    let index = completion
                        .selected
                        .and_then(|index| index.checked_sub(1))
                        .unwrap_or(completion.suggestions.len() - 1);
                    completion.selected = Some(index);
                    return view::reveal_terminal_completion(
                        completion.scroll_id(),
                        index,
                        self.terminal_metrics,
                    );
                }
                Key::Named(Named::Enter) => {
                    if let Some(index) = completion.selected {
                        if input.event == KeyEvent::Press {
                            let (session, tab) = (completion.session, completion.tab);
                            let suggestion = completion.suggestions[index].clone();
                            self.consumed_enter = Some(input.physical_key);
                            self.accept_terminal_suggestion(session, tab, &suggestion);
                        }
                        return Task::none();
                    }
                }
                _ => {}
            }
        }
        let continuation_shortcut =
            key == Key::Named(Named::Enter) && modifiers == keyboard::Modifiers::SHIFT;
        if continuation_shortcut && let Some(task) = self.start_terminal_continuation(id) {
            return task;
        }
        let Some(session) = self.sessions.get_mut(&id) else {
            return Task::none();
        };
        if key == Key::Named(Named::Escape)
            && modifiers.is_empty()
            && session
                .screen
                .as_ref()
                .is_some_and(|screen| screen.clear_selection())
        {
            return Task::none();
        }
        let clipboard_shortcut = modifiers.control() && !modifiers.alt() && !modifiers.logo();
        if clipboard_shortcut
            && matches!(key, Key::Character(value) if value.eq_ignore_ascii_case("c"))
            && let Some(copy) = session.copy_terminal_selection()
        {
            return copy;
        }
        let Some(tab) = session.terminal_id().filter(|_| session.is_connected()) else {
            return Task::none();
        };
        if session
            .screen
            .as_ref()
            .is_some_and(|screen| screen.modes().intersects(ENHANCED_KEYS))
        {
            if clipboard_shortcut
                && matches!(key, Key::Character(value) if value.eq_ignore_ascii_case("v"))
            {
                return session.paste_from_clipboard(id, tab, !modifiers.shift());
            }
            self.send_protocol_key(id, tab, input);
            return Task::none();
        }
        if continuation_shortcut {
            session.input_error = Some("Multiline editing is unavailable at the current prompt.");
            return Task::none();
        }
        if clipboard_shortcut
            && matches!(key, Key::Character(value) if value.eq_ignore_ascii_case("z"))
        {
            let redo = modifiers.shift();
            let handled = session.handle_command_input(if redo {
                terminal::Input::Redo
            } else {
                terminal::Input::Undo
            });
            if handled || redo {
                return Task::none();
            }
        }
        if clipboard_shortcut
            && !modifiers.shift()
            && matches!(key, Key::Character(value) if value.eq_ignore_ascii_case("x"))
            && let Some(cut) = session.cut_terminal_selection()
        {
            return cut;
        }
        if clipboard_shortcut
            && modifiers.shift()
            && matches!(key, Key::Character(value) if value.eq_ignore_ascii_case("a"))
            && session.handle_command_input(terminal::Input::SelectCommand(
                terminal::CommandSelectionTarget::All,
            ))
        {
            return Task::none();
        }
        let selection_input = match (&key, modifiers) {
            (Key::Named(key @ (Named::ArrowLeft | Named::ArrowRight)), modifiers) => {
                let direction = if *key == Named::ArrowLeft {
                    Direction::Left
                } else {
                    Direction::Right
                };
                if modifiers.is_empty() {
                    Some(terminal::Input::CollapseSelection(direction))
                } else if modifiers == keyboard::Modifiers::SHIFT {
                    Some(terminal::Input::SelectCommand(
                        terminal::CommandSelectionTarget::Step(direction),
                    ))
                } else {
                    None
                }
            }
            (Key::Named(key @ (Named::Home | Named::End)), modifiers)
                if modifiers == keyboard::Modifiers::SHIFT =>
            {
                let direction = if *key == Named::Home {
                    Direction::Left
                } else {
                    Direction::Right
                };
                Some(terminal::Input::SelectCommand(
                    terminal::CommandSelectionTarget::Edge(direction),
                ))
            }
            _ => None,
        };
        if let Some(input) = selection_input
            && session.handle_command_input(input)
        {
            return Task::none();
        }
        let Some(screen) = &session.screen else {
            return Task::none();
        };
        if clipboard_shortcut
            && matches!(key, Key::Character(value) if value.eq_ignore_ascii_case("v"))
        {
            return session.paste_from_clipboard(id, tab, !modifiers.shift());
        }
        if modifiers.shift() {
            match key {
                Key::Named(Named::PageUp) => {
                    screen.scroll(Scroll::PageUp);
                    return Task::none();
                }
                Key::Named(Named::PageDown) => {
                    screen.scroll(Scroll::PageDown);
                    return Task::none();
                }
                _ => {}
            }
        }
        let application_cursor = screen.modes().contains(TermMode::APP_CURSOR);
        if let Some(bytes) = encode_legacy(key, modifiers, text, application_cursor) {
            session.send_user_input(terminal::Input::Key(bytes));
        }
        Task::none()
    }
}
