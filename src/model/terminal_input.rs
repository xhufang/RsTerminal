use alacritty_terminal::grid::Scroll;
use alacritty_terminal::term::TermMode;
use iced::keyboard::{Modifiers, key::Physical};
use iced::mouse::ScrollDelta;
use iced::time::{Duration, Instant};
use iced::widget::{Id, operation, text_editor};
use iced::{Point, Task, clipboard};
use uuid::Uuid;

use super::{Session, Workspace};
use crate::editor_caret::{EditorContent, perform_editor_action};
use crate::files::{LinkOperation, LinkResolution};
use crate::ssh::MAX_INPUT_BYTES;
use crate::storage::CommandSettings;
use crate::style::TERMINAL_FONT_SIZE;
use crate::terminal::keyboard::KeyInput;
use crate::terminal::paste_setup::{self, Reply};
use crate::terminal::{
    CommandSelection, CommandSelectionTarget, ContinuationOrigin, HistorySource, Input, LinkTarget,
    MouseSelection, SelectionPoint, Suggestion, Terminal, TerminalMetrics,
};
use crate::{Message, TERMINAL_FOCUS, TERMINAL_SEND_TEXT};
#[cfg(windows)]
use crate::{storage, terminal::WindowsShell};

const ZOOM_HIDE_DELAY: Duration = Duration::from_millis(1500);
const LOCAL_MULTILINE_REQUIRED: &str = "Enable multiline input for this local shell.";
const PASTE_SETUP_WAITING_PROMPT: &str =
    "Bracketed paste setup timed out. Waiting for the shell prompt.";
const CONTINUATION_RESTORE_FAILED: &str =
    "The original command could not be restored. Press Esc again to discard the draft.";

#[derive(Clone, Copy)]
pub(crate) struct TerminalZoomPanel {
    pub session: usize,
    pub deadline: Instant,
    hovered: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum TerminalZoomAction {
    Adjust(i8),
    Reset,
    Hover(bool),
    Hide(Instant),
}

#[derive(Clone, Debug)]
pub(crate) enum TerminalSendAction {
    Edit(text_editor::Action),
    Cancel,
    Block,
    RunLines,
}

pub(crate) struct TerminalSendDialog {
    session: usize,
    tab: Uuid,
    selection: Option<CommandSelection>,
    pub content: EditorContent,
    pub error: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub(crate) enum TerminalContinuationAction {
    Edit(text_editor::Action),
    EnableMultiline { permanent: bool },
    Submit,
    Cancel,
}

pub(crate) struct TerminalContinuation {
    pub origin: ContinuationOrigin,
    pub content: EditorContent,
    setup: Option<PasteSetup>,
    original_command: Option<String>,
}

impl TerminalContinuation {
    pub fn setting_up_paste(&self) -> bool {
        self.setup.is_some_and(|setup| !setup.timed_out)
    }
}

#[derive(Clone, Copy)]
struct PasteSetup {
    id: Uuid,
    permanent: bool,
    phase: PasteSetupPhase,
    timed_out: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PasteSetupPhase {
    Clearing,
    Probing,
    Applying,
}

pub(super) struct PressedTerminalKey {
    pub session: usize,
    pub tab: Uuid,
    key: KeyInput,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum TerminalMenuAction {
    OpenLink,
    CopyLink,
    CopyOriginal,
    CopyName,
    RevealLink,
    DownloadLink,
    Copy,
    Cut,
    Paste,
    SendText,
    SelectCommand,
    History,
    Find,
}

pub(crate) struct TerminalMenu {
    pub session: usize,
    tab: Option<Uuid>,
    pub position: Point,
    pub link: Option<LinkTarget>,
    pub can_copy: bool,
    pub can_cut: bool,
    pub can_paste: bool,
    pub can_select_command: bool,
    pub can_show_history: bool,
    pub can_find: bool,
}

pub(crate) struct TerminalCompletion {
    pub id: Uuid,
    pub session: usize,
    pub tab: Uuid,
    pub suggestions: Vec<Suggestion>,
    pub selected: Option<usize>,
    pub dismissed: bool,
    history_only: bool,
}

impl TerminalCompletion {
    fn new(
        session: usize,
        tab: Uuid,
        screen: &Terminal,
        history_only: bool,
        settings: CommandSettings,
    ) -> Option<Self> {
        let suggestions = screen.command_suggestions(history_only, settings);
        (!suggestions.is_empty()).then(|| Self {
            id: Uuid::new_v4(),
            session,
            tab,
            suggestions,
            selected: None,
            dismissed: false,
            history_only,
        })
    }

    pub fn scroll_id(&self) -> Id {
        Id::from(self.id.to_string())
    }
}

impl Workspace {
    pub fn retry_session(&mut self, id: usize) -> Task<Message> {
        if !self.pane_visible(id) || !self.sessions.get(&id).is_some_and(Session::can_retry) {
            return Task::none();
        }
        self.focus_pane(id);
        if !self.terminal_available(id) {
            return Task::none();
        }
        if let Some(profile) = self.try_start_session(id) {
            self.open_editor(Some(profile), None);
            if let Some(draft) = &mut self.editor {
                draft.remember = false;
                draft.has_cached_secret = false;
            }
            return operation::focus(crate::CONNECTION_PASSWORD);
        }
        self.focus_terminal()
    }

    pub fn set_keyboard_modifiers(&mut self, modifiers: Modifiers) {
        self.keyboard_modifiers = modifiers;
        if !modifiers.control() {
            self.terminal_zoom_remainder = 0.0;
        }
    }

    pub fn terminal_wheel(&mut self, id: usize, delta: ScrollDelta) {
        if self.settings_dialog.is_some() || !self.pane_visible(id) {
            return;
        }
        if self.keyboard_modifiers.control() {
            // Accumulate precision wheel events without resizing the PTY for each fraction.
            let steps = match delta {
                ScrollDelta::Lines { y, .. } => y,
                ScrollDelta::Pixels { y, .. } => y / 40.0,
            };
            if steps * self.terminal_zoom_remainder < 0.0 {
                self.terminal_zoom_remainder = 0.0;
            }
            self.terminal_zoom_remainder += steps;
            let whole = self.terminal_zoom_remainder.trunc();
            if whole != 0.0 {
                self.terminal_zoom_remainder -= whole;
                self.set_terminal_zoom(id, self.terminal_metrics.font_size + whole);
            }
        } else if let Some(screen) = self.sessions.get(&id).and_then(|s| s.screen.as_ref()) {
            let lines = match delta {
                ScrollDelta::Lines { y, .. } => y * 3.0,
                ScrollDelta::Pixels { y, .. } => y / self.terminal_metrics.cell_height,
            };
            screen.scroll(Scroll::Delta(lines.round() as i32));
        }
    }

    fn set_terminal_zoom(&mut self, id: usize, font_size: f32) {
        self.terminal_metrics =
            TerminalMetrics::new(font_size, self.appearance_settings.line_spacing);
        self.terminal_zoom_panel = Some(TerminalZoomPanel {
            session: id,
            deadline: Instant::now() + ZOOM_HIDE_DELAY,
            hovered: self
                .terminal_zoom_panel
                .is_some_and(|panel| panel.session == id && panel.hovered),
        });
    }

    pub fn terminal_zoom_action(&mut self, id: usize, action: TerminalZoomAction) {
        let Some(panel) = self
            .terminal_zoom_panel
            .as_mut()
            .filter(|p| p.session == id)
        else {
            return;
        };
        let font_size = match action {
            TerminalZoomAction::Adjust(step) => self.terminal_metrics.font_size + f32::from(step),
            TerminalZoomAction::Reset => TERMINAL_FONT_SIZE,
            TerminalZoomAction::Hover(hovered) => {
                panel.hovered = hovered;
                if !hovered {
                    panel.deadline = Instant::now() + ZOOM_HIDE_DELAY;
                }
                return;
            }
            TerminalZoomAction::Hide(deadline) => {
                if !panel.hovered && panel.deadline == deadline {
                    self.terminal_zoom_panel = None;
                }
                return;
            }
        };
        self.terminal_zoom_remainder = 0.0;
        self.set_terminal_zoom(id, font_size);
    }

    fn terminal_recommendations(&self, id: usize) -> Option<(Uuid, &Terminal)> {
        if !self.terminal_focused || !self.terminal_available(id) {
            return None;
        }
        let session = self.sessions.get(&id).filter(|session| {
            session.is_connected()
                && session.search.is_none()
                && session.continuation.is_none()
                && session.remaining_paste_lines() == 0
        })?;
        Some((session.terminal_id()?, session.screen.as_deref()?))
    }

    fn open_terminal_history(&mut self, id: usize) {
        if let Some((tab, screen)) = self.terminal_recommendations(id)
            && let Some(completion) =
                TerminalCompletion::new(id, tab, screen, true, self.command_settings)
        {
            self.terminal_completion = Some(completion);
        }
    }

    pub fn refresh_terminal_completion(&mut self) {
        let Some((id, tab, screen)) = self.active.and_then(|id| {
            self.terminal_recommendations(id)
                .map(|(tab, screen)| (id, tab, screen))
        }) else {
            self.terminal_completion = None;
            return;
        };
        if self.terminal_completion.as_ref().is_some_and(|completion| {
            completion.session == id
                && completion.tab == tab
                && screen.suggestion_is_current(&completion.suggestions[0])
        }) {
            return;
        }
        self.terminal_completion =
            TerminalCompletion::new(id, tab, screen, false, self.command_settings);
    }

    pub fn dismiss_terminal_completion(&mut self) {
        if let Some(completion) = &mut self.terminal_completion {
            completion.dismissed = true;
            completion.selected = None;
        }
    }

    pub(super) fn refresh_command_history_completion(&mut self, source: HistorySource) {
        let Some(id) = self
            .active
            .filter(|&id| self.command_history_source(id) == Some(source))
        else {
            return;
        };
        let Some(completion) = self
            .terminal_completion
            .as_mut()
            .filter(|menu| !menu.dismissed && menu.session == id)
        else {
            return;
        };
        let Some(screen) = self
            .sessions
            .get(&id)
            .filter(|session| session.terminal_id() == Some(completion.tab))
            .and_then(|session| session.screen.as_deref())
        else {
            return;
        };
        if !screen.suggestion_is_current(&completion.suggestions[0]) {
            return;
        }
        let suggestions =
            screen.command_suggestions(completion.history_only, self.command_settings);
        if suggestions.is_empty() {
            self.terminal_completion = None;
            return;
        }
        completion.selected = completion.selected.and_then(|index| {
            suggestions
                .iter()
                .position(|suggestion| suggestion == &completion.suggestions[index])
        });
        completion.suggestions = suggestions;
    }

    pub fn accept_terminal_suggestion(&mut self, id: usize, tab: Uuid, suggestion: &Suggestion) {
        if self
            .terminal_recommendations(id)
            .is_none_or(|(current, _)| current != tab)
        {
            return;
        }
        let Some(menu) = self
            .terminal_completion
            .as_ref()
            .filter(|menu| !menu.dismissed && menu.session == id && menu.tab == tab)
        else {
            return;
        };
        let Some(source) = self.command_history_source(id) else {
            return;
        };
        if menu.history_only
            || !self.command_settings.suggest_builtins
            || !source.uses_builtins()
            || !suggestion.is_builtin()
        {
            let Some(history) = &self.command_history else {
                return;
            };
            if let Err(error) = history.sync_profile(source) {
                self.dismiss_terminal_completion();
                eprintln!("Could not refresh command history for {source}: {error}");
                return;
            }
            self.refresh_command_history_completion(source);
        }
        if !self
            .terminal_completion
            .as_ref()
            .is_some_and(|menu| menu.suggestions.contains(suggestion))
        {
            return;
        }
        self.dismiss_terminal_completion();
        self.pointer_terminal_input(id, tab, Input::AcceptSuggestion(suggestion));
    }

    pub fn open_terminal_link(
        &mut self,
        id: usize,
        tab: Uuid,
        target: LinkTarget,
    ) -> Task<Message> {
        if !self.pane_visible(id)
            || self
                .sessions
                .get(&id)
                .is_none_or(|session| !session.is_connected() || session.terminal_id() != Some(tab))
        {
            return Task::none();
        }
        self.focus_pane(id);
        if !self.terminal_available(id) {
            return Task::none();
        }
        let focus = self.focus_terminal();
        let session = self.sessions.get_mut(&id).unwrap();
        if session.multiline_enable_prompt().is_none() {
            session.input_error = None;
        }
        session.files.cancel_link();
        let task = match target {
            LinkTarget::Web { url, .. } => {
                #[cfg(windows)]
                let open = crate::file_dialog::open_url(url);
                #[cfg(not(windows))]
                let open = async move {
                    let program = if cfg!(target_os = "macos") {
                        "open"
                    } else {
                        "xdg-open"
                    };
                    std::process::Command::new(program)
                        .arg(url)
                        .status()
                        .is_ok_and(|status| status.success())
                };
                Task::perform(open, move |ok| {
                    Message::ExternalLinkFinished(
                        tab,
                        (!ok).then_some("Could not open the URL in the default browser."),
                    )
                })
            }
            #[cfg(windows)]
            LinkTarget::Local(path) if session.ssh_profile().is_none() => {
                Task::perform(crate::file_dialog::reveal_path(path), move |ok| {
                    Message::ExternalLinkFinished(
                        tab,
                        (!ok).then_some("Could not locate the path in File Explorer."),
                    )
                })
            }
            #[cfg(windows)]
            LinkTarget::Local(_) => return focus,
            LinkTarget::Remote {
                path,
                resolution,
                location,
                ..
            } => {
                self.open_terminal_path(id, path, resolution, LinkOperation::Open, location);
                return focus;
            }
            LinkTarget::MissingDirectory => {
                session.input_error.get_or_insert(
                    "The working directory for this line is unknown. Use an absolute path.",
                );
                return focus;
            }
        };
        Task::batch([focus, task])
    }

    pub fn open_terminal_menu(
        &mut self,
        id: usize,
        tab: Option<Uuid>,
        position: Point,
        link: Option<LinkTarget>,
    ) -> bool {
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
            link: link.filter(|_| can_paste),
            can_copy,
            can_cut: can_paste && screen.command_selection().is_some(),
            can_paste,
            can_select_command: can_paste && screen.has_editable_command(),
            can_show_history: can_paste
                && session.search.is_none()
                && session.continuation.is_none()
                && !screen
                    .command_suggestions(true, self.command_settings)
                    .is_empty(),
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
            TerminalMenuAction::OpenLink => match (tab, menu.link) {
                (Some(tab), Some(link)) => self.open_terminal_link(menu.session, tab, link),
                _ => Task::none(),
            },
            TerminalMenuAction::CopyLink
            | TerminalMenuAction::CopyOriginal
            | TerminalMenuAction::CopyName
            | TerminalMenuAction::RevealLink
            | TerminalMenuAction::DownloadLink
                if tab.is_some() =>
            {
                session.files.cancel_link();
                use TerminalMenuAction::*;
                let text = match (action, menu.link) {
                    (CopyLink, Some(LinkTarget::Web { url, .. })) => url,
                    (CopyOriginal, Some(LinkTarget::Web { original, .. })) => original,
                    #[cfg(windows)]
                    (CopyLink, Some(LinkTarget::Local(path))) => {
                        path.to_string_lossy().into_owned()
                    }
                    #[cfg(windows)]
                    (CopyName, Some(LinkTarget::Local(path))) => {
                        let Some(name) = path.file_name() else {
                            return Task::none();
                        };
                        name.to_string_lossy().into_owned()
                    }
                    (CopyName, Some(LinkTarget::Remote { path, .. })) => {
                        let Some(name) = path.rsplit(|&b| b == b'/').find(|name| !name.is_empty())
                        else {
                            return Task::none();
                        };
                        String::from_utf8_lossy(name).into_owned()
                    }
                    (
                        action,
                        Some(LinkTarget::Remote {
                            path, resolution, ..
                        }),
                    ) => {
                        let operation = match action {
                            CopyLink
                                if resolution == LinkResolution::Exact
                                    && path.starts_with(b"/")
                                    && !path
                                        .split(|&b| b == b'/')
                                        .any(|part| matches!(part, b"." | b"..")) =>
                            {
                                return clipboard::write(
                                    String::from_utf8_lossy(&path).into_owned(),
                                );
                            }
                            CopyLink => LinkOperation::CopyPath,
                            RevealLink => LinkOperation::Reveal,
                            DownloadLink => LinkOperation::Download,
                            _ => return Task::none(),
                        };
                        self.open_terminal_path(menu.session, path, resolution, operation, None);
                        return Task::none();
                    }
                    _ => return Task::none(),
                };
                clipboard::write(text)
            }
            TerminalMenuAction::Copy => {
                session.copy_terminal_selection().unwrap_or_else(Task::none)
            }
            TerminalMenuAction::Cut if tab.is_some() => {
                session.cut_terminal_selection().unwrap_or_else(Task::none)
            }
            TerminalMenuAction::Paste => tab.map_or_else(Task::none, |tab| {
                session.paste_from_clipboard(menu.session, tab, false)
            }),
            TerminalMenuAction::SendText => tab.map_or_else(Task::none, |tab| {
                self.open_terminal_send_dialog(menu.session, tab)
            }),
            TerminalMenuAction::SelectCommand if tab.is_some() => {
                session.handle_command_input(Input::SelectCommand(CommandSelectionTarget::All));
                Task::none()
            }
            TerminalMenuAction::History => {
                self.open_terminal_history(menu.session);
                Task::none()
            }
            TerminalMenuAction::Find => self
                .open_terminal_search(menu.session)
                .unwrap_or_else(Task::none),
            _ => Task::none(),
        }
    }

    pub fn check_terminal_menu(&mut self) {
        if self.terminal_menu.as_ref().is_some_and(|menu| {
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
    ) -> Task<Message> {
        if !self.terminal_input_target(id, tab) {
            return Task::none();
        }
        let Some(session) = self.sessions.get_mut(&id) else {
            return Task::none();
        };
        let Some(value) = value.filter(|value| !value.is_empty()) else {
            if fallback {
                session.send_user_input(Input::Bytes(vec![0x16]));
            }
            return Task::none();
        };
        let value = value.replace("\r\n", "\n").replace('\r', "\n");
        if value.len() > MAX_INPUT_BYTES {
            session.input_error = Some("Paste is too large (64 KiB maximum)");
        } else if value.contains('\n') {
            return self.show_terminal_send_dialog(id, tab, selection, &value);
        } else {
            session.send_user_input(Input::Paste {
                text: &value,
                selection,
            });
        }
        Task::none()
    }

    pub fn open_terminal_send_dialog(&mut self, id: usize, tab: Uuid) -> Task<Message> {
        if !self.terminal_input_target(id, tab) {
            return Task::none();
        }
        let selection = self
            .sessions
            .get(&id)
            .and_then(|session| session.screen.as_ref())
            .and_then(|screen| screen.command_selection());
        self.show_terminal_send_dialog(id, tab, selection, "")
    }

    fn show_terminal_send_dialog(
        &mut self,
        id: usize,
        tab: Uuid,
        selection: Option<CommandSelection>,
        text: &str,
    ) -> Task<Message> {
        self.terminal_send_dialog = Some(TerminalSendDialog {
            session: id,
            tab,
            selection,
            content: EditorContent::with_text(text),
            error: None,
        });
        operation::focus(TERMINAL_SEND_TEXT)
    }

    pub fn terminal_send_action(&mut self, action: TerminalSendAction) -> Task<Message> {
        let run_lines = match action {
            TerminalSendAction::Edit(action) => {
                if let Some(dialog) = &mut self.terminal_send_dialog {
                    if action.is_edit() {
                        dialog.error = None;
                    }
                    perform_editor_action(&mut dialog.content, action);
                }
                return Task::none();
            }
            TerminalSendAction::Cancel => {
                self.terminal_send_dialog = None;
                return operation::focus(TERMINAL_FOCUS);
            }
            TerminalSendAction::Block => false,
            TerminalSendAction::RunLines => true,
        };
        let Some(mut dialog) = self.terminal_send_dialog.take() else {
            return Task::none();
        };
        if !self.terminal_input_target(dialog.session, dialog.tab) {
            return operation::focus(TERMINAL_FOCUS);
        }
        let text = dialog
            .content
            .text()
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        if text.is_empty() || (run_lines && !text.lines().any(|line| !line.trim().is_empty())) {
            self.terminal_send_dialog = Some(dialog);
            return Task::none();
        }
        if text.len() > MAX_INPUT_BYTES {
            dialog.error = Some("Text is too large (64 KiB maximum).");
            self.terminal_send_dialog = Some(dialog);
            return operation::focus(TERMINAL_SEND_TEXT);
        }
        let Some(session) = self.sessions.get_mut(&dialog.session) else {
            return operation::focus(TERMINAL_FOCUS);
        };
        if run_lines {
            session.cancel_terminal_paste();
            session.paste_lines = text
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(str::to_owned)
                .collect();
            session.input_error = None;
            if let Some(screen) = &session.screen {
                screen.set_paste_waiting(true);
                screen.scroll(Scroll::Bottom);
            }
            session.advance_terminal_paste();
        } else {
            session.send_user_input(Input::Paste {
                text: &text,
                selection: dialog.selection,
            });
        }
        if let Some(error) = session.input_error.take() {
            dialog.error = Some(error);
            self.terminal_send_dialog = Some(dialog);
            return operation::focus(TERMINAL_SEND_TEXT);
        }
        operation::focus(TERMINAL_FOCUS)
    }

    pub fn start_terminal_continuation(&mut self, id: usize) -> Option<Task<Message>> {
        let tab = self.sessions.get(&id)?.terminal_id()?;
        if !self.terminal_input_target(id, tab) {
            return None;
        }
        let session = self.sessions.get_mut(&id)?;
        let screen = session.screen.as_ref()?;
        let origin = screen.continuation_origin()?;
        screen.scroll(Scroll::Bottom);
        session.cancel_terminal_paste();
        let mut content = EditorContent::with_text(&origin.command);
        let position = |column| text_editor::Position { line: 0, column };
        content.move_to(text_editor::Cursor {
            position: position(origin.cursor),
            selection: origin.selection.map(position),
        });
        perform_editor_action(
            &mut content,
            text_editor::Action::Edit(text_editor::Edit::Enter),
        );
        session.input_error = None;
        session.continuation = Some(TerminalContinuation {
            origin,
            content,
            setup: None,
            original_command: None,
        });
        Some(operation::focus(TERMINAL_FOCUS))
    }

    pub fn terminal_continuation_action(
        &mut self,
        id: usize,
        tab: Uuid,
        action: TerminalContinuationAction,
    ) -> Task<Message> {
        if !self.terminal_available(id) {
            return Task::none();
        }
        let Some(session) = self.sessions.get_mut(&id).filter(|session| {
            session.is_connected()
                && session.terminal_id() == Some(tab)
                && session.continuation.is_some()
        }) else {
            return Task::none();
        };
        if !matches!(
            &action,
            TerminalContinuationAction::Edit(text_editor::Action::Scroll { .. })
        ) && let Some(screen) = &session.screen
        {
            screen.scroll(Scroll::Bottom);
        }
        if !matches!(&action, TerminalContinuationAction::Edit(_)) {
            if session
                .continuation
                .as_ref()
                .is_some_and(TerminalContinuation::setting_up_paste)
            {
                return operation::focus(TERMINAL_FOCUS);
            }
            session.advance_paste_setup(None);
        }
        match action {
            TerminalContinuationAction::Edit(action) => {
                if let Some(continuation) = &mut session.continuation {
                    if action.is_edit() {
                        session.input_error = None;
                    }
                    perform_editor_action(&mut continuation.content, action);
                }
                self.terminal_focused = true;
                return Task::none();
            }
            TerminalContinuationAction::EnableMultiline { permanent } => {
                #[cfg(windows)]
                if session.input_error == Some(LOCAL_MULTILINE_REQUIRED)
                    && let Some(shell) = session.local_continuation_shell()
                {
                    if permanent && self.preferences.enable_local_multiline(shell).is_err() {
                        session.input_error = Some("Could not save the local multiline setting.");
                    } else {
                        session.local_multiline.insert(shell);
                        session.input_error = None;
                    }
                    return operation::focus(TERMINAL_FOCUS);
                }
                if let Some(ssh) = &self.ssh
                    && session.tab.is_some()
                    && session.input_error == Some(paste_setup::REQUIRED)
                    && let Some(request) = session.start_paste_setup(permanent)
                {
                    ssh.watch_paste_setup(tab, request, &self.events);
                    session.advance_paste_setup(None);
                }
                return operation::focus(TERMINAL_FOCUS);
            }
            TerminalContinuationAction::Submit => {
                session.input_error = session
                    .submit_continuation(
                        #[cfg(windows)]
                        &mut self.preferences,
                    )
                    .err();
                if session.input_error.is_some() {
                    return operation::focus(TERMINAL_FOCUS);
                }
            }
            TerminalContinuationAction::Cancel => {
                if let Some(draft) = &session.continuation
                    && let Some(text) = &draft.original_command
                    && (draft.setup.is_some()
                        || Session::send_to_terminal(
                            session.tab.as_ref(),
                            #[cfg(windows)]
                            session.local_tab.as_ref(),
                            &mut session.files,
                            Input::RestoreContinuation {
                                origin: &draft.origin,
                                text,
                            },
                        )
                        .is_err())
                    && session.input_error != Some(CONTINUATION_RESTORE_FAILED)
                {
                    session.input_error = Some(CONTINUATION_RESTORE_FAILED);
                    return operation::focus(TERMINAL_FOCUS);
                }
            }
        }
        session.clear_terminal_continuation();
        self.terminal_focused = true;
        operation::focus(TERMINAL_FOCUS)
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
            && self.sessions.get(&id).is_some_and(|session| {
                session.is_connected()
                    && session.terminal_id() == Some(tab)
                    && session.continuation.is_none()
            })
    }

    pub(crate) fn send_protocol_key(&mut self, id: usize, tab: Uuid, key: &KeyInput) {
        if let Some(session) = self.sessions.get_mut(&id) {
            let mut report_release = false;
            session.send_user_input(Input::ProtocolKey {
                key,
                report_release: &mut report_release,
            });
            if report_release {
                self.pressed_terminal_keys.insert(
                    key.physical_key,
                    PressedTerminalKey {
                        session: id,
                        tab,
                        key: key.clone(),
                    },
                );
            }
        }
    }

    pub(crate) fn release_terminal_key(&mut self, physical_key: Physical, modifiers: Modifiers) {
        if let Some(pressed) = self.pressed_terminal_keys.remove(&physical_key) {
            self.send_terminal_key_release(pressed, modifiers);
        }
    }

    pub(crate) fn release_all_terminal_keys(&mut self) {
        for (_, pressed) in std::mem::take(&mut self.pressed_terminal_keys) {
            self.send_terminal_key_release(pressed, Modifiers::empty());
        }
    }

    fn send_terminal_key_release(&mut self, pressed: PressedTerminalKey, modifiers: Modifiers) {
        if let Some(session) = self.sessions.get_mut(&pressed.session)
            && session.is_connected()
            && session.terminal_id() == Some(pressed.tab)
            && let Err(error) = session.send_terminal(Input::ReleaseProtocolKey {
                key: &pressed.key,
                modifiers,
            })
        {
            session.input_error = Some(error);
        }
    }

    pub(super) fn terminal_available(&self, id: usize) -> bool {
        #[cfg(windows)]
        if self.update_dialog.is_some() {
            return false;
        }
        self.active == Some(id)
            && self.settings_dialog.is_none()
            && self.tunnels.dialog.is_none()
            && self.terminal_send_dialog.is_none()
            && self.terminal_menu.is_none()
            && self.trust.is_empty()
            && self.group_draft.is_none()
            && self.editor.is_none()
            && self.management.is_none()
            && self.tree_menu.is_none()
            && self.tab_menu.is_none()
            && self.tab_rename.is_none()
            && self.close_prompt.is_none()
            && self.file_menu.is_none()
            && self.directory_draft.is_none()
            && !self.file_modal()
            && self.pane_chooser.is_none()
            && self.remote_editor.is_none()
    }

    pub fn check_terminal_send_dialog(&mut self) {
        if self.terminal_send_dialog.as_ref().is_some_and(|dialog| {
            self.sessions.get(&dialog.session).is_none_or(|session| {
                !session.is_connected() || session.terminal_id() != Some(dialog.tab)
            })
        }) {
            self.terminal_send_dialog = None;
        }
    }
}

impl Session {
    pub fn multiline_enable_prompt(&self) -> Option<(&'static str, Uuid)> {
        self.continuation.as_ref()?;
        let error = self.input_error?;
        let tab = match error {
            LOCAL_MULTILINE_REQUIRED => self.terminal_id()?,
            paste_setup::REQUIRED => self.tab.as_ref()?.id,
            _ => return None,
        };
        Some((error, tab))
    }

    fn submit_continuation(
        &mut self,
        #[cfg(windows)] preferences: &mut storage::Preferences,
    ) -> Result<bool, &'static str> {
        let Some(draft) = &self.continuation else {
            return Ok(false);
        };
        if draft.setup.is_some() {
            return Err(PASTE_SETUP_WAITING_PROMPT);
        }
        let text = draft
            .content
            .text()
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        #[cfg(windows)]
        if text.contains(['\n', '\t'])
            && !self.supports_bracketed_paste()
            && let Some(shell) = self.local_continuation_shell()
        {
            if !self.local_multiline.contains(&shell) && !preferences.local_multiline_enabled(shell)
            {
                return Err(LOCAL_MULTILINE_REQUIRED);
            }
            return self.submit_local_continuation(shell, &text);
        }
        Self::send_to_terminal(
            self.tab.as_ref(),
            #[cfg(windows)]
            self.local_tab.as_ref(),
            &mut self.files,
            Input::SubmitContinuation {
                origin: &draft.origin,
                text: &text,
                windows_shell: None,
            },
        )
    }

    #[cfg(windows)]
    fn local_continuation_shell(&self) -> Option<WindowsShell> {
        self.local_tab.as_ref()?;
        self.continuation.as_ref()?.origin.windows_shell
    }

    #[cfg(windows)]
    fn submit_local_continuation(
        &mut self,
        shell: WindowsShell,
        text: &str,
    ) -> Result<bool, &'static str> {
        let Some(draft) = &self.continuation else {
            return Ok(false);
        };
        if text.len() > MAX_INPUT_BYTES {
            return Err("Text is too large (64 KiB maximum).");
        }
        if text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
        {
            return Err("The continuation contains a control character.");
        }
        let tab = self.local_tab.as_ref().ok_or("Terminal closed")?;
        match shell {
            WindowsShell::PowerShell => tab.send(Input::SubmitContinuation {
                origin: &draft.origin,
                text: &powershell_continuation(text),
                windows_shell: Some(shell),
            }),
            WindowsShell::Cmd => {
                if text.contains('\t') {
                    return Err("Use spaces in place of tabs in Command Prompt input.");
                }
                let mut lines = text.split_terminator('\n');
                if lines.clone().any(|line| line.encode_utf16().count() > 8191) {
                    return Err("A Command Prompt line exceeds 8191 characters.");
                }
                let first = lines.next().unwrap_or_default();
                if !tab.send(Input::SubmitContinuation {
                    origin: &draft.origin,
                    text: first,
                    windows_shell: Some(shell),
                })? {
                    return Ok(false);
                }
                self.paste_lines = lines.map(str::to_owned).collect();
                self.paste_cmd_continuation = !self.paste_lines.is_empty();
                if let Some(screen) = &self.screen {
                    screen.set_paste_waiting(self.paste_cmd_continuation);
                }
                Ok(true)
            }
        }
    }

    fn start_paste_setup(&mut self, permanent: bool) -> Option<Uuid> {
        let draft = self.continuation.as_ref()?;
        let screen = self.screen.as_ref()?;
        let id = Uuid::new_v4();
        screen.watch_paste_setup(Some(id));
        if let Err(error) = Self::send_to_terminal(
            self.tab.as_ref(),
            #[cfg(windows)]
            self.local_tab.as_ref(),
            &mut self.files,
            Input::ClearContinuation(&draft.origin),
        ) {
            screen.watch_paste_setup(None);
            self.input_error = Some(error);
            return None;
        }
        let draft = self.continuation.as_mut()?;
        if draft.original_command.is_none() && !draft.origin.command.is_empty() {
            draft.original_command = Some(draft.origin.command.clone());
        }
        draft.setup = Some(PasteSetup {
            id,
            permanent,
            phase: PasteSetupPhase::Clearing,
            timed_out: false,
        });
        self.input_error = None;
        Some(id)
    }

    pub(super) fn advance_paste_setup(&mut self, timeout: Option<Uuid>) {
        let Some(draft) = &mut self.continuation else {
            return;
        };
        let Some(setup) = &mut draft.setup else {
            return;
        };
        if timeout.is_some_and(|id| setup.id != id) {
            return;
        }
        let Some(screen) = &self.screen else {
            return;
        };
        setup.timed_out |= timeout.is_some();
        let setup = *setup;
        let revision = draft.origin.prompt_revision;
        let expected_revision = match setup.phase {
            PasteSetupPhase::Clearing => revision,
            PasteSetupPhase::Probing | PasteSetupPhase::Applying => revision.wrapping_add(1),
        };
        let origin = screen.continuation_origin().filter(|origin| {
            origin.command.is_empty() && origin.prompt_revision == expected_revision
        });
        let Some(origin) = origin else {
            // The command already sent can return a prompt after the deadline.
            if timeout.is_some() {
                self.input_error = Some(PASTE_SETUP_WAITING_PROMPT);
            }
            return;
        };
        let reply = screen.paste_setup_reply(setup.id);
        let (phase, command) = match (setup.phase, reply) {
            (PasteSetupPhase::Clearing, _) => {
                (PasteSetupPhase::Probing, paste_setup::probe(setup.id))
            }
            (PasteSetupPhase::Probing, Some(Reply::Detected(shell))) => (
                PasteSetupPhase::Applying,
                paste_setup::enable(setup.id, shell, setup.permanent),
            ),
            (PasteSetupPhase::Probing, Some(Reply::Unsupported)) => {
                self.finish_paste_setup(
                    Some(origin),
                    Some("Automatic setup is available for Bash and Zsh."),
                );
                return;
            }
            (PasteSetupPhase::Probing, _) => {
                if setup.timed_out {
                    self.finish_paste_setup(
                        Some(origin),
                        Some("The shell could not be identified for automatic setup."),
                    );
                }
                return;
            }
            (PasteSetupPhase::Applying, Some(Reply::SaveFailed)) => {
                self.finish_paste_setup(
                    Some(origin),
                    Some("Could not save bracketed paste to the remote user configuration."),
                );
                return;
            }
            (PasteSetupPhase::Applying, Some(Reply::Enabled))
                if self.supports_bracketed_paste() =>
            {
                self.finish_paste_setup(Some(origin), None);
                return;
            }
            (PasteSetupPhase::Applying, Some(Reply::Enabled)) if setup.timed_out => {
                let error = if setup.permanent {
                    "The setting was saved, but the shell did not confirm bracketed paste."
                } else {
                    "The shell did not confirm bracketed paste."
                };
                self.finish_paste_setup(Some(origin), Some(error));
                return;
            }
            (PasteSetupPhase::Applying, Some(Reply::Unsupported)) => {
                self.finish_paste_setup(
                    Some(origin),
                    Some("This shell version could not enable bracketed paste."),
                );
                return;
            }
            (PasteSetupPhase::Applying, _) => {
                if setup.timed_out {
                    self.finish_paste_setup(
                        Some(origin),
                        Some("The shell did not confirm bracketed paste."),
                    );
                }
                return;
            }
        };
        if setup.timed_out {
            self.finish_paste_setup(Some(origin), Some("Bracketed paste setup timed out."));
            return;
        }
        let result = self.send_terminal(Input::SubmitContinuation {
            origin: &origin,
            text: &command,
            windows_shell: None,
        });
        if let Err(error) = result {
            self.finish_paste_setup(Some(origin), Some(error));
        } else if let Some(draft) = &mut self.continuation {
            draft.origin = origin;
            draft.setup = Some(PasteSetup { phase, ..setup });
        }
    }

    fn finish_paste_setup(
        &mut self,
        origin: Option<ContinuationOrigin>,
        error: Option<&'static str>,
    ) {
        if let Some(draft) = &mut self.continuation {
            if draft.setup.take().is_some()
                && let Some(screen) = &self.screen
            {
                screen.watch_paste_setup(None);
            }
            if let Some(origin) = origin {
                draft.origin = origin;
            }
        }
        self.input_error = error;
    }

    pub(super) fn clear_terminal_continuation(&mut self) {
        if self.continuation.is_some() {
            self.finish_paste_setup(None, None);
            self.continuation = None;
        }
    }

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
        self.paste_cmd_continuation = false;
    }

    pub(super) fn advance_terminal_paste(&mut self) {
        let Some(line) = self.paste_lines.front() else {
            return;
        };
        match Self::send_to_terminal(
            self.tab.as_ref(),
            #[cfg(windows)]
            self.local_tab.as_ref(),
            &mut self.files,
            Input::Command {
                text: line,
                has_next: self.paste_lines.len() > 1,
                cmd_continuation: self.paste_cmd_continuation,
            },
        ) {
            Ok(true) => {
                if self.paste_cmd_continuation {
                    self.input_error = None;
                }
                self.paste_lines.pop_front();
                if self.paste_lines.is_empty() {
                    self.paste_cmd_continuation = false;
                    if let Some(screen) = &self.screen {
                        screen.set_paste_waiting(false);
                    }
                }
            }
            Ok(false) => {}
            Err(error) => {
                if !self.paste_cmd_continuation {
                    self.cancel_terminal_paste();
                }
                self.input_error = Some(error);
            }
        }
    }
}

#[cfg(windows)]
fn powershell_continuation(text: &str) -> String {
    use std::fmt::Write as _;

    // Pass the entire draft to the parser and run it in the current shell scope.
    let mut command = String::from(". ([scriptblock]::Create('");
    for character in text.chars() {
        match character {
            '\'' => command.push_str("''"),
            '\n' | '\t' | '\u{2018}'..='\u{201b}' | '\u{2028}' | '\u{2029}' => {
                let _ = write!(command, "'+[char]{}+'", character as u32);
            }
            _ => command.push(character),
        }
    }
    command.push_str("'))");
    command
}
