use iced::Task;
#[cfg(windows)]
use iced::window;

use super::{Session, Workspace};
use crate::i18n::{tr, tr_format};
#[cfg(windows)]
use crate::window_state::{TrayAction, hide_to_tray};
use crate::{Message, storage, window_state};

pub(crate) enum CloseTarget {
    Tabs(Vec<usize>),
    Window,
}

pub(crate) struct ClosePrompt {
    pub target: CloseTarget,
    pub warnings: Vec<String>,
}

impl Session {
    fn running(&self) -> bool {
        self.is_connected()
            && (self.remaining_paste_lines() != 0
                || self
                    .screen
                    .as_ref()
                    .is_some_and(|screen| screen.has_running_command()))
    }
}

impl Workspace {
    pub(super) fn session_warnings(&self, ids: &[usize]) -> Vec<String> {
        let mut warnings = Vec::new();
        for &id in ids {
            let Some(session) = self.sessions.get(&id) else {
                continue;
            };
            let mut reasons = Vec::new();
            if self.confirmations.running_command && session.running() {
                reasons.push(tr("a command may still be running"));
            }
            if session
                .continuation
                .as_ref()
                .is_some_and(|draft| !draft.content.text().is_empty())
            {
                reasons.push(tr("unsent multiline input"));
            }
            if let Some(tab) = session.terminal_id() {
                if self.confirmations.transfers && self.transfers.has_tasks(tab) {
                    reasons.push(tr("pending or running file transfers"));
                }
                if session.files.changing() {
                    reasons.push(tr("remote file operation in progress"));
                }
            }
            if let Some(editor) = &self.remote_editor
                && editor.session == id
            {
                if editor.saving() {
                    reasons.push(tr("saving a remote file"));
                } else if editor.confirm_close(self.confirmations.unsaved_file) {
                    reasons.push(tr("unsaved or unconfirmed remote edits"));
                } else if editor.loading() {
                    reasons.push(tr("opening a remote file"));
                }
            }
            if !reasons.is_empty() {
                let separator = if crate::i18n::is_chinese() {
                    "，"
                } else {
                    ", "
                };
                warnings.push(format!(
                    "{} — {}",
                    self.pane_label(id),
                    reasons.join(separator)
                ));
            }
        }
        warnings
    }

    fn close_warnings(&self, target: &CloseTarget) -> Vec<String> {
        match target {
            CloseTarget::Tabs(ids) => self.session_warnings(ids),
            CloseTarget::Window => {
                let mut warnings = self.session_warnings(
                    &self
                        .tab_groups
                        .iter()
                        .flat_map(|g| g.tabs.iter().map(|tab| tab.id))
                        .collect::<Vec<_>>(),
                );
                let tunnels = self.tunnels.active_count();
                if tunnels == 1 {
                    warnings.push(tr("Closing RsTerminal stops the active SSH tunnel.").into());
                } else if tunnels > 1 {
                    warnings.push(tr_format!(
                        "Closing RsTerminal stops {tunnels} SSH tunnels.",
                        "关闭 RsTerminal 会停止 {tunnels} 个 SSH 隧道。"
                    ));
                }
                if self
                    .terminal_send_dialog
                    .as_ref()
                    .is_some_and(|dialog| !dialog.content.text().is_empty())
                {
                    warnings.push(tr("Unsent text in the Send Text dialog").into());
                }
                warnings
            }
        }
    }

    // Only the window close button and Alt+F4 may hide the application. Tray Exit
    // and the installer always go through the normal exit confirmation.
    pub(crate) fn close_window(&mut self) -> Task<Message> {
        if self
            .settings_dialog
            .as_ref()
            .is_some_and(|dialog| dialog.busy())
        {
            return Task::none();
        }
        #[cfg(windows)]
        if self.general_settings.close_to_tray && !self.tray_unavailable {
            if self.in_tray || self.close_prompt.is_some() {
                return Task::none();
            }
            // A user can sign out of Windows without explicitly exiting from the tray.
            if let Err(error) = self.save_workspace() {
                eprintln!("{error}");
            }
            self.in_tray = true;
            self.sidebar_group_hover = None;
            return window::oldest().and_then(hide_to_tray);
        }
        self.request_close(CloseTarget::Window)
    }

    #[cfg(windows)]
    pub(crate) fn tray_action(&mut self, action: TrayAction) -> Task<Message> {
        self.in_tray = false;
        match action {
            TrayAction::Exit => self.request_close(CloseTarget::Window),
            TrayAction::Restore => {
                window::oldest().and_then(|id| Task::done(Message::RefreshWindowState(id)))
            }
            TrayAction::Unavailable => {
                self.tray_unavailable = true;
                Task::none()
            }
        }
    }

    pub fn request_close(&mut self, target: CloseTarget) -> Task<Message> {
        if self.close_prompt.is_some()
            || self
                .settings_dialog
                .as_ref()
                .is_some_and(|dialog| dialog.busy())
        {
            return Task::none();
        }
        let warnings = self.close_warnings(&target);
        if warnings.is_empty() {
            return self.finish_close(target);
        }
        self.dismiss_terminal_completion();
        self.close_prompt = Some(ClosePrompt { target, warnings });
        Task::none()
    }

    pub fn refresh_close_prompt(&mut self) {
        if let Some(mut prompt) = self.close_prompt.take() {
            prompt.warnings = self.close_warnings(&prompt.target);
            self.close_prompt = Some(prompt);
        }
    }

    pub fn confirm_close(&mut self, accept: bool) -> Task<Message> {
        if accept
            && self
                .remote_editor
                .as_ref()
                .is_some_and(|editor| editor.saving())
        {
            return Task::none();
        }
        let Some(prompt) = self.close_prompt.take() else {
            return Task::none();
        };
        if accept {
            self.finish_close(prompt.target)
        } else {
            Task::none()
        }
    }

    fn finish_close(&mut self, target: CloseTarget) -> Task<Message> {
        let sessions = match target {
            CloseTarget::Tabs(ids) => Some(ids),
            CloseTarget::Window => None,
        };
        if let Some(ids) = sessions {
            if self
                .remote_editor
                .as_ref()
                .is_some_and(|editor| ids.contains(&editor.session))
            {
                self.remote_editor = None;
            }
            self.close_sessions(ids);
            return self.focus_selected_tab();
        }
        self.close_command_history();
        if let Err(error) = self.save_workspace() {
            eprintln!("{error}");
        }
        if let Err(error) = self.save_group_expansion() {
            eprintln!("Could not save collapsed groups: {error}");
        }
        if let Err(error) = storage::SidebarState::save(
            &self.preferences,
            self.sidebar_expanded,
            self.preferred_sidebar_width,
        ) {
            eprintln!("{error}");
        }
        let panel = storage::FilePanelState {
            expanded: self.files_expanded,
            height: self.files_height.preferred(),
        };
        if let Err(error) = self.preferences.save(storage::FILE_PANEL, &panel) {
            eprintln!("{error}");
        }
        let font_size = self.terminal_metrics.font_size as u8;
        if font_size != self.appearance_settings.font_size {
            // Only persist the zoom. Another window may have changed the other settings.
            let mut settings = self.preferences.load_appearance();
            settings.font_size = font_size;
            if let Err(error) = self.preferences.save(storage::APPEARANCE, &settings) {
                eprintln!("{error}");
            }
        }
        window_state::save_and_close(&self.preferences)
    }
}
