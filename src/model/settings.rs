#[cfg(windows)]
pub(crate) mod about;
pub(crate) mod security;

use std::path::PathBuf;

use iced::advanced::widget;
use iced::widget::operation;
use iced::{Rectangle, Task, theme};
use serde::{Deserialize, Serialize};

#[cfg(windows)]
use super::{CommandHistoryAction, CommandHistoryLocation};
use super::{HistoryBrowser, Workspace};
#[cfg(windows)]
use crate::file_dialog::SettingsFolder;
use crate::files::{ConflictChoice, FileSort};
use crate::i18n::tr;
use crate::storage::{CommandSettings, RemoteEditorSettings, SftpSettings, SshSettings};
use crate::style::{Appearance, AppearanceSettings, ThemeChoice};
use crate::terminal::{HistoryMaintenance, HistorySource};
#[cfg(windows)]
use crate::terminal::{HistoryRelocationProgress, HistoryRelocationUpdate};
use crate::{Message, storage};

pub(crate) const SEARCH: &str = "settings-search";
pub(crate) const CONTENT: &str = "settings-content";
const GENERAL: &str = "general.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct GeneralSettings {
    pub check_updates: bool,
    pub restore_workspace: bool,
    pub close_to_tray: bool,
    // Windows owns the sign-in entry. Never recreate it from a stale settings file.
    #[serde(skip)]
    pub start_on_login: bool,
}

impl Default for GeneralSettings {
    fn default() -> Self {
        Self {
            check_updates: true,
            restore_workspace: false,
            close_to_tray: false,
            start_on_login: false,
        }
    }
}

impl GeneralSettings {
    pub fn load(preferences: &mut storage::Preferences) -> Self {
        let mut settings: Self = preferences.load(GENERAL).unwrap_or_default();
        if preferences.failed(GENERAL) {
            settings.check_updates = false;
        }
        settings
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Page {
    General,
    Appearance,
    CommandHistory,
    Ssh,
    Sftp,
    RemoteEditor,
    Security,
    About,
}

#[derive(Debug, Clone)]
pub(crate) enum Action {
    Open,
    Resize(Rectangle),
    Search(String),
    Select(Page),
    EditGeneral(GeneralSettings),
    EditAppearance(AppearanceSettings),
    EditCommands(CommandSettings),
    EditSsh(SshSettings),
    EditRemoteEditor(RemoteEditorSettings),
    EditSftp(SftpEdit),
    EditConfirmations(security::Confirmations),
    Manage(security::Kind),
    HostsLoaded(Result<Vec<crate::ssh::KnownHost>, String>),
    #[cfg(windows)]
    CredentialsRemoved(Result<storage::Store, String>),
    FilterEntries(String),
    SelectEntry(usize, bool),
    SelectVisible(bool),
    RemoveSelected,
    ConfirmRemoval,
    License,
    #[cfg(windows)]
    About(about::Action),
    #[cfg(windows)]
    AboutFinished(Result<Option<&'static str>, String>),
    ClearHistory,
    ConfirmClear,
    DeletionProgress {
        processed: usize,
        saving: bool,
    },
    DeletionFinished(Result<(), String>),
    MaintenanceProgress(usize, usize),
    MaintenanceFinished(Result<(), String>),
    #[cfg(windows)]
    ChooseFolder(SettingsFolder),
    #[cfg(windows)]
    FolderChosen(Result<Option<PathBuf>, String>),
    #[cfg(windows)]
    Relocation(HistoryRelocationUpdate),
    Apply {
        close: bool,
    },
    Close,
}

#[derive(Debug, Clone)]
pub(crate) enum SftpEdit {
    DownloadFolder(Option<PathBuf>),
    FollowDirectory(bool),
    ShowHidden(bool),
    FoldersFirst(bool),
    SortBy(FileSort),
    MaxConcurrent(u8),
    Conflict(Option<ConflictChoice>),
    ConfirmDelete(bool),
    DirectoryPermissions(String),
}

#[derive(Clone)]
pub(crate) struct Draft {
    pub general: GeneralSettings,
    pub appearance: AppearanceSettings,
    pub commands: CommandSettings,
    pub ssh: SshSettings,
    pub editor: RemoteEditorSettings,
    pub sftp: SftpSettings,
    pub confirmations: security::Confirmations,
}

impl Draft {
    pub fn changed(&self, state: &Workspace) -> bool {
        self.general != state.general_settings
            || self.appearance != state.current_appearance_settings()
            || self.commands != state.command_settings
            || self.ssh != state.ssh_settings
            || self.editor != state.editor_settings
            || self.sftp != state.sftp_settings
            || self.confirmations != state.confirmations
    }

    fn general_file(&self, state: &Workspace) -> GeneralSettings {
        GeneralSettings {
            start_on_login: state.general_settings.start_on_login,
            ..self.general
        }
    }

    fn validate(&self, state: &Workspace) -> Result<(), (Page, String)> {
        self.commands
            .validate()
            .map_err(|error| (Page::CommandHistory, error))?;
        self.sftp.validate().map_err(|error| (Page::Sftp, error))?;
        self.ssh.validate().map_err(|error| (Page::Ssh, error))?;
        self.editor
            .validate()
            .map_err(|error| (Page::RemoteEditor, error))?;

        // Reject a protected destination before moving history or applying any other changes.
        let check = |name: &'static str, page| {
            state
                .preferences
                .writable(name)
                .map_err(|error| (page, error))
        };
        if self.general_file(state) != state.general_settings {
            check(GENERAL, Page::General)?;
        }
        if self.appearance != state.current_appearance_settings() {
            check(storage::APPEARANCE, Page::Appearance)?;
        }
        if self.confirmations != state.confirmations {
            check(security::FILE, Page::Security)?;
        }
        if self.sftp != state.sftp_settings {
            check(storage::SFTP_SETTINGS, Page::Sftp)?;
        }
        if self.ssh != state.ssh_settings {
            check(storage::SSH_SETTINGS, Page::Ssh)?;
        }
        if self.editor != state.editor_settings {
            check(storage::EDITOR_SETTINGS, Page::RemoteEditor)?;
        }
        if self.commands.order != state.command_settings.order {
            check(storage::HISTORY_ORDER, Page::CommandHistory)?;
        }
        let commands = CommandSettings {
            order: state.command_settings.order,
            ..self.commands
        };
        if commands != state.command_settings {
            check(storage::HISTORY_SETTINGS, Page::CommandHistory)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(crate) enum SettingsTask {
    ConfirmClear,
    ConfirmRemoval(security::Kind, usize),
    Hosts,
    #[cfg(windows)]
    Credentials,
    #[cfg(windows)]
    About(&'static str),
    Maintaining {
        operation: HistoryMaintenance,
        progress: Option<(usize, usize)>,
        close: bool,
    },
    Deleting {
        source: HistorySource,
        processed: usize,
        saving: bool,
        total: usize,
        close: bool,
    },
    #[cfg(windows)]
    Choosing(SettingsFolder),
    #[cfg(windows)]
    Relocating {
        progress: HistoryRelocationProgress,
        close: bool,
    },
}

pub(crate) enum Detail {
    Manager(security::Manager),
    License,
    #[cfg(windows)]
    Diagnostics(String),
}

pub(crate) struct Dialog {
    pub bounds: Option<Rectangle>,
    pub page: Page,
    pub query: String,
    pub draft: Draft,
    pub error: Option<String>,
    pub detail: Option<Detail>,
    #[cfg(windows)]
    pub notice: Option<&'static str>,
    pub history: HistoryBrowser,
    pub settings_task: Option<SettingsTask>,
    pub history_cleared: bool,
    pub retry_trim: bool,
    #[cfg(windows)]
    pub location: Option<CommandHistoryLocation>,
    #[cfg(windows)]
    pub location_request: Option<uuid::Uuid>,
    #[cfg(windows)]
    pub pending_folder: Option<PathBuf>,
}

impl Dialog {
    pub fn busy(&self) -> bool {
        !matches!(
            self.settings_task,
            None | Some(SettingsTask::ConfirmClear | SettingsTask::ConfirmRemoval(..))
        )
    }

    pub fn folder_changed(&self) -> bool {
        #[cfg(windows)]
        return self.pending_folder.is_some();
        #[cfg(not(windows))]
        false
    }
}

fn scroll_to_top() -> Task<Message> {
    operation::scroll_to(
        CONTENT,
        operation::AbsoluteOffset {
            x: None,
            y: Some(0.0),
        },
    )
}

impl Workspace {
    pub fn system_theme_changed(&mut self, mode: theme::Mode) {
        self.system_appearance = match mode {
            theme::Mode::Dark => Appearance::Dark,
            theme::Mode::Light | theme::Mode::None => Appearance::Light,
        };
        self.appearance = self
            .appearance_settings
            .theme
            .resolve(self.system_appearance);
    }

    pub fn settings_action(&mut self, action: Action) -> Task<Message> {
        // Finish file operations even if an SSH host verification prompt appeared.
        if self
            .settings_dialog
            .as_ref()
            .is_some_and(|dialog| dialog.settings_task.is_some())
        {
            return self.settings_task_action(action);
        }
        if self.close_prompt.is_some() || !self.trust.is_empty() {
            return Task::none();
        }
        #[cfg(windows)]
        if self.update_dialog.is_some() {
            return Task::none();
        }
        if matches!(action, Action::Open) && self.settings_dialog.is_none() {
            return self.open_settings();
        }
        let Some(dialog) = &mut self.settings_dialog else {
            return Task::none();
        };
        #[cfg(windows)]
        if !matches!(action, Action::Resize(_)) {
            dialog.notice = None;
        }
        match action {
            Action::Open => {}
            Action::Resize(bounds) => dialog.bounds = Some(bounds),
            Action::Search(query) => {
                dialog.query = query;
                dialog.history.visible = false;
                return scroll_to_top();
            }
            Action::Select(page) => {
                dialog.page = page;
                return scroll_to_top();
            }
            Action::EditGeneral(settings) => {
                dialog.draft.general = settings;
                dialog.error = None;
            }
            Action::EditConfirmations(settings) => {
                dialog.draft.confirmations = settings;
                dialog.error = None;
            }
            Action::Manage(kind) => return self.open_security_manager(kind),
            Action::FilterEntries(query) => {
                if let Some(Detail::Manager(manager)) = &mut dialog.detail {
                    manager.query = query;
                    for entry in &mut manager.entries {
                        entry.selected = false;
                    }
                    return scroll_to_top();
                }
            }
            Action::SelectEntry(index, selected) => {
                if let Some(Detail::Manager(manager)) = &mut dialog.detail
                    && let Some(entry) = manager.entries.get_mut(index)
                {
                    entry.selected = selected;
                }
            }
            Action::SelectVisible(selected) => {
                if let Some(Detail::Manager(manager)) = &mut dialog.detail {
                    let visible: Vec<_> = manager.visible().map(|(index, _)| index).collect();
                    for index in visible {
                        manager.entries[index].selected = selected;
                    }
                }
            }
            Action::RemoveSelected => {
                if let Some(Detail::Manager(manager)) = &dialog.detail {
                    let count = manager.selected();
                    if count > 0 {
                        dialog.error = None;
                        dialog.settings_task =
                            Some(SettingsTask::ConfirmRemoval(manager.kind, count));
                        return widget::operate(widget::operation::focusable::unfocus());
                    }
                }
            }
            Action::HostsLoaded(_) | Action::ConfirmRemoval => {}
            #[cfg(windows)]
            Action::CredentialsRemoved(_) => {}
            Action::License => {
                dialog.error = None;
                dialog.detail = Some(Detail::License);
                return scroll_to_top();
            }
            #[cfg(windows)]
            Action::About(action) => return self.about_action(action),
            #[cfg(windows)]
            Action::AboutFinished(_) => {}
            Action::EditCommands(settings) => {
                dialog.draft.commands = settings;
                dialog.error = None;
            }
            Action::EditSsh(settings) => {
                dialog.draft.ssh = settings;
                dialog.error = None;
            }
            Action::EditRemoteEditor(settings) => {
                dialog.draft.editor = settings;
                dialog.error = None;
            }
            Action::EditSftp(edit) => {
                let settings = &mut dialog.draft.sftp;
                match edit {
                    SftpEdit::DownloadFolder(folder) => settings.download_folder = folder,
                    SftpEdit::FollowDirectory(enabled) => {
                        settings.follow_terminal_directory = enabled
                    }
                    SftpEdit::ShowHidden(enabled) => settings.listing.show_hidden = enabled,
                    SftpEdit::FoldersFirst(enabled) => settings.listing.folders_first = enabled,
                    SftpEdit::SortBy(sort) => settings.listing.sort_by = sort,
                    SftpEdit::MaxConcurrent(limit) => settings.max_concurrent = limit,
                    SftpEdit::Conflict(choice) => settings.conflict = choice,
                    SftpEdit::ConfirmDelete(enabled) => settings.confirm_delete = enabled,
                    SftpEdit::DirectoryPermissions(mode) => settings.directory_permissions = mode,
                }
                dialog.error = None;
            }
            Action::ClearHistory => {
                dialog.settings_task = Some(SettingsTask::ConfirmClear);
                dialog.history_cleared = false;
                dialog.error = None;
                return widget::operate(widget::operation::focusable::unfocus());
            }
            #[cfg(windows)]
            Action::ChooseFolder(folder) => {
                dialog.settings_task = Some(SettingsTask::Choosing(folder));
                dialog.error = None;
                return crate::file_dialog::pick_settings_folder(folder, |result| {
                    Message::Settings(Action::FolderChosen(result))
                });
            }
            Action::ConfirmClear
            | Action::MaintenanceProgress(..)
            | Action::MaintenanceFinished(_)
            | Action::DeletionFinished(_)
            | Action::DeletionProgress { .. } => {}
            #[cfg(windows)]
            Action::FolderChosen(_) | Action::Relocation(_) => {}
            Action::EditAppearance(settings) => {
                dialog.draft.appearance = settings.normalized();
                dialog.error = None;
            }
            Action::Apply { close } => return self.apply_settings(close),
            Action::Close if dialog.detail.is_some() => {
                dialog.detail = None;
                dialog.error = None;
                return scroll_to_top();
            }
            Action::Close => return self.close_settings(),
        }
        Task::none()
    }

    fn settings_task_action(&mut self, action: Action) -> Task<Message> {
        let Some(dialog) = &mut self.settings_dialog else {
            return Task::none();
        };
        match (dialog.settings_task, action) {
            (
                Some(SettingsTask::ConfirmClear | SettingsTask::ConfirmRemoval(..)),
                Action::Close,
            ) => {
                dialog.settings_task = None;
            }
            (Some(SettingsTask::ConfirmRemoval(..)), Action::ConfirmRemoval) => {
                return self.remove_selected();
            }
            #[cfg(windows)]
            (Some(SettingsTask::Credentials), Action::CredentialsRemoved(result)) => {
                self.finish_credential_removal(result);
            }
            (Some(SettingsTask::Hosts), Action::HostsLoaded(result)) => {
                dialog.settings_task = None;
                match result {
                    Ok(hosts) => {
                        let mut refreshed = security::Manager::hosts(hosts);
                        if let Some(Detail::Manager(manager)) = dialog.detail.take() {
                            if let Some(runtime) = &mut self.ssh {
                                let removed = manager
                                    .selected_hosts()
                                    .map(|host| host.host.as_str())
                                    .collect();
                                runtime.forget_hosts(&removed);
                            }
                            refreshed.query = manager.query;
                        }
                        dialog.detail = Some(Detail::Manager(refreshed));
                        return Task::batch([operation::focus(SEARCH), scroll_to_top()]);
                    }
                    Err(error) => dialog.error = Some(error),
                }
            }
            #[cfg(windows)]
            (Some(SettingsTask::About(_)), Action::AboutFinished(result)) => {
                dialog.settings_task = None;
                match result {
                    Ok(notice) => dialog.notice = notice,
                    Err(error) => dialog.error = Some(error),
                }
            }
            (Some(SettingsTask::ConfirmClear), Action::ConfirmClear) => {
                return self.maintain_history(HistoryMaintenance::Clear, false);
            }
            (
                Some(SettingsTask::Deleting {
                    source,
                    total,
                    close,
                    ..
                }),
                Action::DeletionProgress { processed, saving },
            ) => {
                dialog.settings_task = Some(SettingsTask::Deleting {
                    source,
                    total,
                    close,
                    processed,
                    saving,
                });
            }
            (
                Some(SettingsTask::Deleting {
                    source,
                    total,
                    close,
                    ..
                }),
                Action::DeletionFinished(result),
            ) => {
                dialog.settings_task = None;
                self.terminal_completion = None;
                if let Err(error) = result {
                    // Keep the failed source and all unprocessed marks available for retry.
                    dialog.error = Some(error);
                    return self.reload_history_browser();
                }
                dialog.history.deleted(source);
                return self.continue_apply(close, total);
            }
            (
                Some(SettingsTask::Maintaining {
                    operation, close, ..
                }),
                Action::MaintenanceProgress(processed, total),
            ) => {
                dialog.settings_task = Some(SettingsTask::Maintaining {
                    operation,
                    close,
                    progress: Some((processed, total)),
                });
            }
            (
                Some(SettingsTask::Maintaining {
                    operation, close, ..
                }),
                Action::MaintenanceFinished(result),
            ) => {
                dialog.settings_task = None;
                self.terminal_completion = None;
                if matches!(operation, HistoryMaintenance::Trim(_)) || result.is_ok() {
                    dialog.retry_trim = result.is_err();
                }
                match result {
                    Err(error) => dialog.error = Some(error),
                    Ok(()) if close => return self.close_settings(),
                    Ok(()) if operation == HistoryMaintenance::Clear => {
                        dialog.history.clear();
                        dialog.history_cleared = true;
                        return Task::none();
                    }
                    Ok(()) => dialog.history_cleared = false,
                }
                return self.reload_history_browser();
            }
            #[cfg(windows)]
            (Some(SettingsTask::Choosing(purpose)), Action::FolderChosen(result)) => {
                dialog.settings_task = None;
                match result {
                    Ok(Some(folder)) if matches!(purpose, SettingsFolder::Downloads) => {
                        dialog.draft.sftp.download_folder = Some(folder);
                    }
                    Ok(Some(folder)) => {
                        dialog.pending_folder = Some(folder);
                        if let Some(location) = &mut dialog.location {
                            location.synced = false;
                            location.error = None;
                        }
                    }
                    Ok(None) => {}
                    Err(error) => dialog.error = Some(error),
                }
            }
            #[cfg(windows)]
            (Some(SettingsTask::Relocating { close, .. }), Action::Relocation(update)) => {
                match update {
                    HistoryRelocationUpdate::Progress(progress) => {
                        dialog.settings_task = Some(SettingsTask::Relocating { progress, close });
                    }
                    HistoryRelocationUpdate::Finished(result) => {
                        dialog.settings_task = None;
                        match result {
                            Ok(directory) => {
                                dialog.pending_folder = None;
                                if let Some(location) = &mut dialog.location {
                                    location.synced =
                                        location.directory.as_ref() != Some(&directory);
                                    location.directory = Some(directory);
                                }
                                return self.apply_settings(close);
                            }
                            Err(error) => dialog.error = Some(error),
                        }
                    }
                }
            }
            _ => {}
        }
        Task::none()
    }

    fn maintain_history(&mut self, operation: HistoryMaintenance, close: bool) -> Task<Message> {
        let (progress, updates) = iced::futures::channel::mpsc::unbounded();
        let work = self
            .command_history_store()
            .map(|history| history.maintain(operation, progress));
        let Some(dialog) = &mut self.settings_dialog else {
            return Task::none();
        };
        let Some(work) = work else {
            dialog.settings_task = None;
            dialog.error = Some(tr("Command history is unavailable.").into());
            return Task::none();
        };
        dialog.settings_task = Some(SettingsTask::Maintaining {
            operation,
            close,
            progress: None,
        });
        Task::run(updates, |(processed, total)| {
            Message::Settings(Action::MaintenanceProgress(processed, total))
        })
        .chain(Task::perform(work, |result| {
            Message::Settings(Action::MaintenanceFinished(result))
        }))
    }

    fn reload_history_browser(&mut self) -> Task<Message> {
        if let Some(dialog) = &mut self.settings_dialog
            && dialog.history.visible
            && let Some(history) = &self.command_history
        {
            return dialog.history.reload(&self.profiles, history);
        }
        Task::none()
    }

    fn open_settings(&mut self) -> Task<Message> {
        #[cfg(windows)]
        let error = match crate::startup::enabled() {
            Ok(enabled) => {
                self.general_settings.start_on_login = enabled;
                None
            }
            Err(error) => Some(error),
        };
        #[cfg(not(windows))]
        let error = None;
        if let Some(order) = self.preferences.load(storage::HISTORY_ORDER) {
            self.command_settings.order = order;
        } else if !self.preferences.failed(storage::HISTORY_ORDER) {
            self.command_settings.order = Default::default();
        }
        #[cfg(windows)]
        let location_request = self.store.as_ref().map(|_| uuid::Uuid::new_v4());
        self.settings_dialog = Some(Dialog {
            bounds: None,
            page: Page::General,
            query: String::new(),
            draft: self.current_settings(),
            error: error.or_else(|| self.preferences.warning()),
            detail: None,
            #[cfg(windows)]
            notice: None,
            history: HistoryBrowser::new(self),
            settings_task: None,
            history_cleared: false,
            retry_trim: false,
            #[cfg(windows)]
            location: None,
            #[cfg(windows)]
            location_request,
            #[cfg(windows)]
            pending_folder: None,
        });
        self.sidebar_group_hover = None;
        self.filter_menu_open = false;
        self.terminal_zoom_panel = None;
        self.terminal_focused = false;
        let unfocus = widget::operate(widget::operation::focusable::unfocus());
        #[cfg(windows)]
        if let (Some(request), Some(store)) = (location_request, &self.store) {
            let root = store.root().to_owned();
            let location = Task::perform(
                async move { CommandHistoryLocation::load(&root) },
                move |location| {
                    Message::CommandHistory(CommandHistoryAction::LocationLoaded(request, location))
                },
            );
            return Task::batch([unfocus, location]);
        }
        unfocus
    }

    fn current_settings(&self) -> Draft {
        Draft {
            general: self.general_settings,
            appearance: self.current_appearance_settings(),
            commands: self.command_settings,
            ssh: self.ssh_settings,
            editor: self.editor_settings,
            sftp: self.sftp_settings.clone(),
            confirmations: self.confirmations,
        }
    }

    fn current_appearance_settings(&self) -> AppearanceSettings {
        // Ctrl+wheel changes the live font size without writing a file on each step.
        AppearanceSettings {
            font_size: self.terminal_metrics.font_size as u8,
            ..self.appearance_settings
        }
    }

    pub fn toggle_appearance(&mut self) {
        if self.preferences.failed(storage::APPEARANCE) {
            self.preferences.dismissed = false;
            return;
        }
        let theme = match self.appearance {
            Appearance::Light => ThemeChoice::Dark,
            Appearance::Dark => ThemeChoice::Light,
        };
        let settings = AppearanceSettings {
            theme,
            ..self.current_appearance_settings()
        };
        self.appearance_error = self.save_appearance(settings).err();
    }

    fn apply_settings(&mut self, close: bool) -> Task<Message> {
        let Some(dialog) = &self.settings_dialog else {
            return Task::none();
        };
        let draft = dialog.draft.clone();
        let validation = draft.validate(self);
        let dialog = self.settings_dialog.as_mut().unwrap();
        if let Err((page, error)) = validation {
            dialog.error = Some(error);
            dialog.page = page;
            dialog.history.visible = false;
            dialog.query.clear();
            return scroll_to_top();
        }
        #[cfg(windows)]
        if let Some(folder) = dialog.pending_folder.clone() {
            dialog.settings_task = Some(SettingsTask::Relocating {
                progress: HistoryRelocationProgress::CheckingDirectory,
                close,
            });
            let Some(history) = self.command_history_store() else {
                return Task::done(Message::Settings(Action::Relocation(
                    HistoryRelocationUpdate::Finished(Err(
                        tr("Command history is unavailable.").into()
                    )),
                )));
            };
            return Task::run(history.relocate(folder), |update| {
                Message::Settings(Action::Relocation(update))
            });
        }
        let trim =
            dialog.retry_trim || draft.commands.history_limit < self.command_settings.history_limit;
        let total = dialog.history.marked_count();
        if let Err(error) = self.save_settings(&draft) {
            if let Some(dialog) = &mut self.settings_dialog {
                dialog.error = Some(error);
            }
            return Task::none();
        }
        if let Some(dialog) = &mut self.settings_dialog {
            dialog.retry_trim = trim;
        }
        self.continue_apply(close, total)
    }

    fn continue_apply(&mut self, close: bool, total: usize) -> Task<Message> {
        let Some(dialog) = &mut self.settings_dialog else {
            return Task::none();
        };
        if let Some((source, keys)) = dialog.history.next_deletion() {
            let Some(history) = &self.command_history else {
                dialog.error = Some(tr("Command history is unavailable.").into());
                return Task::none();
            };
            let completed = total - dialog.history.marked_count();
            let count = keys.len();
            dialog.settings_task = Some(SettingsTask::Deleting {
                source,
                processed: completed,
                saving: false,
                total,
                close,
            });
            let (progress, updates) = iced::futures::channel::mpsc::unbounded();
            let result = history.delete(source, keys, progress);
            // Drain progress before acknowledging this file and starting the next one.
            return Task::run(updates, move |processed| {
                Message::Settings(Action::DeletionProgress {
                    processed: completed + processed,
                    saving: processed == count,
                })
            })
            .chain(Task::perform(result, |result| {
                Message::Settings(Action::DeletionFinished(result))
            }));
        }
        if dialog.retry_trim {
            return self.maintain_history(
                HistoryMaintenance::Trim(self.command_settings.history_limit),
                close,
            );
        }
        if close {
            return self.close_settings();
        }
        if total > 0 {
            return self.reload_history_browser();
        }
        Task::none()
    }

    fn save_settings(&mut self, draft: &Draft) -> Result<(), String> {
        if draft.confirmations != self.confirmations {
            self.preferences
                .save(security::FILE, &draft.confirmations)?;
            self.confirmations = draft.confirmations;
        }
        if draft.appearance != self.current_appearance_settings()
            || (draft.appearance != self.appearance_settings
                && !self.preferences.failed(storage::APPEARANCE))
        {
            self.save_appearance(draft.appearance)?;
        }
        let general = draft.general_file(self);
        if general != self.general_settings {
            if self.general_settings.restore_workspace
                && !general.restore_workspace
                && let Ok(snapshot) = self.preferences.writable(super::workspace::FILE)
            {
                snapshot.remove()?;
            }
            self.preferences.save(GENERAL, &general)?;
            self.general_settings = general;
            if !general.close_to_tray {
                self.tray_unavailable = false;
            }
            #[cfg(windows)]
            if !general.check_updates {
                self.pending_update = None;
            }
        }
        #[cfg(windows)]
        if draft.general.start_on_login != self.general_settings.start_on_login {
            crate::startup::set_enabled(draft.general.start_on_login)?;
            self.general_settings.start_on_login = draft.general.start_on_login;
        }
        if draft.ssh != self.ssh_settings {
            self.preferences.save(storage::SSH_SETTINGS, &draft.ssh)?;
            self.apply_ssh_settings(draft.ssh);
        }
        if draft.editor != self.editor_settings {
            self.preferences
                .save(storage::EDITOR_SETTINGS, &draft.editor)?;
            self.editor_settings = draft.editor;
        }
        if draft.sftp != self.sftp_settings {
            self.preferences.save(storage::SFTP_SETTINGS, &draft.sftp)?;
            if draft.sftp.listing != self.sftp_settings.listing {
                for session in self.sessions.values_mut() {
                    session.files.configure(draft.sftp.listing);
                }
            }
            if draft.sftp.max_concurrent != self.sftp_settings.max_concurrent {
                self.transfers
                    .set_limit(draft.sftp.max_concurrent, &self.sessions);
            }
            self.sftp_settings = draft.sftp.clone();
        }
        if draft.commands != self.command_settings {
            if draft.commands.order != self.command_settings.order {
                self.preferences
                    .save(storage::HISTORY_ORDER, &draft.commands.order)?;
                self.command_settings.order = draft.commands.order;
            }
            if draft.commands != self.command_settings {
                self.preferences
                    .save(storage::HISTORY_SETTINGS, &draft.commands)?;
                self.command_settings = draft.commands;
                if let Some(history) = &self.command_history {
                    history.configure(self.command_settings);
                }
            }
            self.terminal_completion = None;
        }
        if let Some(dialog) = &mut self.settings_dialog {
            dialog.error = None;
        }
        Ok(())
    }

    fn save_appearance(&mut self, settings: AppearanceSettings) -> Result<(), String> {
        self.preferences.save(storage::APPEARANCE, &settings)?;
        settings.language.apply();
        if self.appearance_settings.show_fold_buttons && !settings.show_fold_buttons {
            for session in self.sessions.values() {
                if let Some(screen) = &session.screen {
                    screen.expand_all_outputs();
                }
            }
        }
        self.appearance = settings.theme.resolve(self.system_appearance);
        self.terminal_metrics = (&settings).into();
        self.appearance_settings = settings;
        self.terminal_zoom_remainder = 0.0;
        self.appearance_error = None;
        if let Some(dialog) = &mut self.settings_dialog {
            dialog.error = None;
        }
        Ok(())
    }

    fn close_settings(&mut self) -> Task<Message> {
        if self.settings_dialog.take().is_some() {
            self.focus_terminal()
        } else {
            Task::none()
        }
    }
}
