use iced::{Task, window};

use super::{Session, Workspace};
use crate::{Message, WindowAction, storage};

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
            if session.running() {
                reasons.push("a command may still be running");
            }
            if session
                .continuation
                .as_ref()
                .is_some_and(|draft| !draft.content.text().is_empty())
            {
                reasons.push("unsent multiline input");
            }
            if let Some(tab) = session.terminal_id() {
                if let Some(task) = &self.file_task
                    && task.target.tab == tab
                    && task.running()
                {
                    reasons.push(if task.command.is_transfer() {
                        "file transfer in progress"
                    } else {
                        "remote file operation in progress"
                    });
                }
                if self
                    .directory_draft
                    .as_ref()
                    .is_some_and(|draft| draft.tab == tab && draft.saving())
                {
                    reasons.push("creating a remote folder");
                }
            }
            if let Some(editor) = &self.remote_editor
                && editor.session == id
            {
                if editor.saving() {
                    reasons.push("saving a remote file");
                } else if editor.unsaved() {
                    reasons.push("unsaved or unconfirmed remote edits");
                } else if editor.loading() {
                    reasons.push("opening a remote file");
                }
            }
            if !reasons.is_empty() {
                warnings.push(format!("{} — {}", self.pane_label(id), reasons.join(", ")));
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
                if self
                    .terminal_send_dialog
                    .as_ref()
                    .is_some_and(|dialog| !dialog.content.text().is_empty())
                {
                    warnings.push("Unsent text in the Send Text dialog".into());
                }
                warnings
            }
        }
    }

    pub fn request_close(&mut self, target: CloseTarget) -> Task<Message> {
        if self.close_prompt.is_some() {
            return Task::none();
        }
        #[cfg(windows)]
        if self
            .command_history_dialog
            .as_ref()
            .is_some_and(|dialog| dialog.location_busy())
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
        if let Err(error) = self.save_group_expansion() {
            eprintln!("Could not save collapsed groups: {error}");
        }
        if let Err(error) =
            storage::SidebarState::save(self.sidebar_expanded, self.preferred_sidebar_width)
        {
            eprintln!("{error}");
        }
        if let Err(error) =
            storage::save_file_panel_state(self.files_expanded, self.files_height.preferred())
        {
            eprintln!("{error}");
        }
        if let Err(error) = storage::save_terminal_font_size(self.terminal_metrics.font_size) {
            eprintln!("{error}");
        }
        window::oldest().and_then(|id| WindowAction::Close.perform(id))
    }
}
