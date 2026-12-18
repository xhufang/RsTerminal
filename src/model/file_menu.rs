#[cfg(not(windows))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use alacritty_terminal::term::TermMode;
use iced::{
    Point, Task, clipboard,
    widget::{operation, text_editor},
};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::{FileAction, Session, Workspace};
use crate::files::{self, DownloadDestination, FileItem, FileOperation, TransferProgress};
use crate::terminal::Input;
use crate::{DIRECTORY_NAME, FILE_TASK_VALUE, Message, TERMINAL_FOCUS};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileCommand {
    Delete,
    Rename,
    Move,
    Download,
    Upload,
}

impl FileCommand {
    pub fn is_transfer(self) -> bool {
        matches!(self, Self::Download | Self::Upload)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum FileMenuAction {
    Open,
    Refresh,
    NewDirectory,
    Run(FileCommand),
    Copy { path: bool, terminal: bool },
}

pub(crate) struct FileMenu {
    pub position: Point,
    target: FileTarget,
}

impl FileMenu {
    pub fn is_background(&self) -> bool {
        self.target.items.is_empty()
    }

    pub fn is_multiple(&self) -> bool {
        self.target.items.len() > 1
    }

    pub fn can_upload(&self) -> bool {
        self.target.can_upload()
    }

    pub fn can_open(&self) -> bool {
        self.target.can_open()
    }

    pub fn is_current_directory(&self, session: Option<&Session>) -> bool {
        session.is_some_and(|session| {
            session.is_connected()
                && session
                    .tab
                    .as_ref()
                    .is_some_and(|tab| tab.id == self.target.tab)
                && session.files.current_path() == self.target.parent.as_slice()
        })
    }

    pub fn can_refresh(&self, session: Option<&Session>) -> bool {
        self.is_current_directory(session) && session.is_some_and(Session::can_refresh_files)
    }
}

#[derive(Clone)]
pub(crate) struct FileTarget {
    pub(super) tab: Uuid,
    pub(super) parent: Vec<u8>,
    pub items: Vec<FileItem>,
}

impl FileTarget {
    pub(super) fn can_open(&self) -> bool {
        matches!(self.items.as_slice(), [item] if item.kind == files::Kind::File)
    }

    fn can_upload(&self) -> bool {
        cfg!(windows)
            && (self.items.is_empty()
                || matches!(self.items.as_slice(), [item] if item.kind == files::Kind::Directory))
    }

    pub fn label(&self) -> String {
        match self.items.as_slice() {
            [] => files::path_label(&self.parent),
            [item] => files::path_label(&files::join(&self.parent, &item.name)),
            items => format!(
                "{} items in {}",
                items.len(),
                files::path_label(&self.parent)
            ),
        }
    }
}

pub(crate) struct FileTask {
    pub minimized: bool,
    pub host: String,
    pub target: FileTarget,
    pub command: FileCommand,
    pub value: String,
    pub error: Option<String>,
    pub transfer_progress: TransferProgress,
    pub transfer_complete: Option<String>,
    pending: Option<(Uuid, Option<oneshot::Sender<()>>)>,
    upload_sources: Vec<PathBuf>,
    #[cfg(windows)]
    picker: Option<Uuid>,
    #[cfg(windows)]
    destination: Option<DownloadDestination>,
}

impl FileTask {
    fn new(target: FileTarget, command: FileCommand, value: String, host: String) -> Self {
        Self {
            minimized: false,
            host,
            target,
            command,
            value,
            error: None,
            transfer_progress: TransferProgress::default(),
            transfer_complete: None,
            pending: None,
            upload_sources: Vec::new(),
            #[cfg(windows)]
            picker: None,
            #[cfg(windows)]
            destination: None,
        }
    }

    pub fn running(&self) -> bool {
        self.pending.is_some()
    }

    pub fn can_close(&self) -> bool {
        !self.choosing_destination() && (!self.running() || self.command.is_transfer())
    }

    pub fn uses_native_picker(&self) -> bool {
        cfg!(windows) && self.command.is_transfer()
    }

    pub fn cancelling(&self) -> bool {
        matches!(self.pending, Some((_, None)))
    }

    pub fn show_transfer_progress(&self) -> bool {
        self.command.is_transfer()
            && (self.running()
                || self.transfer_complete.is_some()
                || !self.upload_sources.is_empty())
    }

    pub fn choosing_destination(&self) -> bool {
        #[cfg(windows)]
        {
            self.picker.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    pub fn validation(&self) -> Option<&'static str> {
        match self.command {
            FileCommand::Delete | FileCommand::Upload => None,
            FileCommand::Rename => {
                let [item] = self.target.items.as_slice() else {
                    return Some("Choose a single item to rename");
                };
                if self.value.trim().is_empty()
                    || matches!(self.value.as_str(), "." | "..")
                    || self
                        .value
                        .chars()
                        .any(|ch| ch.is_control() || matches!(ch, '/' | '\\'))
                {
                    return Some("Enter a single file or folder name");
                }
                (self.value.as_bytes() == item.name.as_slice()).then_some("Enter a different name")
            }
            FileCommand::Move => {
                if !self.value.starts_with('/') || self.value.chars().any(char::is_control) {
                    return Some("Enter an absolute remote directory path");
                }
                let directory = self.value.trim_end_matches('/');
                let current = self
                    .target
                    .parent
                    .as_slice()
                    .strip_suffix(b"/")
                    .unwrap_or(&self.target.parent);
                (directory.as_bytes() == current).then_some("Choose a different directory")
            }
            FileCommand::Download => {
                #[cfg(windows)]
                {
                    None
                }
                #[cfg(not(windows))]
                {
                    (!Path::new(&self.value).is_absolute())
                        .then_some("Enter an absolute local directory path")
                }
            }
        }
    }

    fn operation(&self) -> Option<FileOperation> {
        Some(match self.command {
            FileCommand::Delete => FileOperation::Delete,
            FileCommand::Rename => FileOperation::Rename(self.value.as_bytes().to_vec()),
            FileCommand::Move => FileOperation::Move(self.value.as_bytes().to_vec()),
            FileCommand::Upload => {
                if self.upload_sources.is_empty() {
                    return None;
                }
                FileOperation::Upload(self.upload_sources.clone())
            }
            FileCommand::Download => {
                #[cfg(windows)]
                let destination = self.destination.clone()?;
                #[cfg(not(windows))]
                let destination = DownloadDestination::IntoDirectory(PathBuf::from(&self.value));
                FileOperation::Download(destination)
            }
        })
    }
}

impl Workspace {
    pub fn file_modal(&self) -> bool {
        self.file_task.as_ref().is_some_and(|task| !task.minimized)
    }

    fn transfer_host(&self, target: &FileTarget) -> String {
        self.sessions
            .iter()
            .find(|(_, session)| session.terminal_id() == Some(target.tab))
            .map(|(&id, _)| self.pane_label(id))
            .unwrap_or_default()
    }

    pub fn open_file_menu(&mut self, listing: Uuid, entry: Option<usize>) -> bool {
        if !self.files_expanded || !self.can_manage_tree() || self.tree_menu.is_some() {
            return false;
        }
        let Some(session) = self.active.and_then(|id| self.sessions.get_mut(&id)) else {
            return false;
        };
        let Some(tab) = session.tab.as_ref().filter(|_| session.is_connected()) else {
            return false;
        };
        let Some(directory) = session
            .files
            .listing
            .as_ref()
            .filter(|(id, _)| *id == listing)
            .map(|(_, directory)| directory.clone())
        else {
            return false;
        };
        let items = if let Some(entry) = entry {
            if entry >= directory.entries.len() {
                return false;
            }
            session
                .files
                .select_for_menu(entry)
                .map(|index| {
                    let entry = &directory.entries[index];
                    FileItem {
                        name: entry.name.clone(),
                        kind: entry.kind,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        session.files.cancel_link();
        self.file_menu = Some(FileMenu {
            position: self.tree_click,
            target: FileTarget {
                tab: tab.id,
                parent: directory.path.clone(),
                items,
            },
        });
        self.terminal_focused = false;
        true
    }

    pub fn close_file_menu(&mut self) {
        if self.file_menu.take().is_some() {
            self.terminal_focused = self.active.is_some();
        }
    }

    pub fn run_file_menu_action(&mut self, action: FileMenuAction) -> Task<Message> {
        if !self.trust.is_empty() {
            return Task::none();
        }
        let Some(menu) = self.file_menu.take() else {
            return Task::none();
        };
        let target = &menu.target;
        let session = self.active.and_then(|id| self.sessions.get(&id));
        if Self::directory_tab(&self.sessions, target.tab).is_none()
            || (menu.is_background() && !menu.is_current_directory(session))
        {
            return self.focus_terminal();
        }
        match action {
            FileMenuAction::Open => {
                self.open_remote_editor(menu.target, None);
                Task::none()
            }
            FileMenuAction::Refresh => {
                if menu.can_refresh(session) {
                    self.file_action(FileAction::Refresh);
                }
                self.focus_terminal()
            }
            FileMenuAction::NewDirectory => {
                if menu.is_background() && self.open_directory_editor() {
                    operation::focus(DIRECTORY_NAME)
                } else {
                    self.focus_terminal()
                }
            }
            FileMenuAction::Run(command) => {
                let valid = if command == FileCommand::Upload {
                    target.can_upload()
                } else {
                    !menu.is_background()
                };
                if !valid {
                    return self.focus_terminal();
                }
                self.start_file_task(menu.target, command)
            }
            FileMenuAction::Copy { path, terminal } => {
                let format = |value: Vec<u8>| {
                    if terminal {
                        quote_for_terminal(&value)
                    } else {
                        value
                    }
                };
                let text = if menu.is_background() {
                    format(target.parent.clone())
                } else {
                    let separator = if terminal { b' ' } else { b'\n' };
                    target
                        .items
                        .iter()
                        .map(|item| {
                            format(if path {
                                files::join(&target.parent, &item.name)
                            } else {
                                item.name.clone()
                            })
                        })
                        .collect::<Vec<_>>()
                        .join(&separator)
                };
                self.terminal_focused = self.active.is_some();
                let focus = operation::focus(TERMINAL_FOCUS);
                if !terminal {
                    return Task::batch([
                        focus,
                        clipboard::write(String::from_utf8_lossy(&text).into_owned()),
                    ]);
                }
                if let Some(session) = self.live_session(target.tab)
                    && let Some(tab) = &session.tab
                {
                    if let Some(continuation) = &mut session.continuation {
                        match String::from_utf8(text) {
                            Ok(text) => continuation.content.perform(text_editor::Action::Edit(
                                text_editor::Edit::Paste(Arc::new(text)),
                            )),
                            Err(_) => {
                                session.input_error =
                                    Some("The path cannot be inserted as continuation text.")
                            }
                        }
                        return focus;
                    }
                    let bytes = if tab.screen.modes().contains(TermMode::BRACKETED_PASTE) {
                        [b"\x1b[200~".as_slice(), &text, b"\x1b[201~"].concat()
                    } else {
                        text
                    };
                    session.input_error = session.send_terminal(Input::Bytes(bytes)).err();
                    session.cancel_terminal_paste();
                }
                focus
            }
        }
    }

    pub(super) fn start_file_task(
        &mut self,
        target: FileTarget,
        command: FileCommand,
    ) -> Task<Message> {
        let value = match command {
            FileCommand::Delete | FileCommand::Upload => String::new(),
            FileCommand::Rename => String::from_utf8_lossy(&target.items[0].name).into_owned(),
            FileCommand::Move => String::from_utf8_lossy(&target.parent).into_owned(),
            #[cfg(windows)]
            FileCommand::Download => String::new(),
            #[cfg(not(windows))]
            FileCommand::Download => default_download_directory(),
        };
        if self.file_task.is_some() {
            return Task::none();
        }
        let host = self.transfer_host(&target);
        self.file_task = Some(FileTask::new(target, command, value, host));
        #[cfg(windows)]
        if command == FileCommand::Download {
            return self.choose_download_destination();
        }
        #[cfg(windows)]
        if command == FileCommand::Upload {
            return self.choose_upload_sources();
        }
        if command == FileCommand::Delete {
            Task::none()
        } else {
            operation::focus(FILE_TASK_VALUE)
        }
    }

    pub fn can_run_file_task(&self, task: &FileTask) -> bool {
        !task.running()
            && !task.choosing_destination()
            && task.transfer_complete.is_none()
            && task.validation().is_none()
            && self.trust.is_empty()
            && Self::directory_tab(&self.sessions, task.target.tab).is_some()
    }

    pub fn run_file_task(&mut self) {
        let Some(task) = self
            .file_task
            .as_ref()
            .filter(|task| self.can_run_file_task(task))
        else {
            return;
        };
        let Some(tab) = Self::directory_tab(&self.sessions, task.target.tab) else {
            return;
        };
        let Some(operation) = task.operation() else {
            return;
        };
        let id = Uuid::new_v4();
        let result = tab.operate_on_files(
            id,
            task.target.parent.clone(),
            task.target.items.clone(),
            operation,
        );
        if let Some(task) = &mut self.file_task {
            match result {
                Ok(cancel) => {
                    task.pending = Some((id, Some(cancel)));
                    task.error = None;
                    task.transfer_progress = TransferProgress::default();
                }
                Err(error) => task.error = Some(error),
            }
        }
    }

    #[cfg(windows)]
    pub fn choose_download_destination(&mut self) -> Task<Message> {
        let Some(task) = self
            .file_task
            .as_ref()
            .filter(|task| task.command == FileCommand::Download && self.can_run_file_task(task))
        else {
            return Task::none();
        };
        let request = Uuid::new_v4();
        let single_file = match task.target.items.as_slice() {
            [item] if item.kind != files::Kind::Directory => Some(item.name.clone()),
            _ => None,
        };
        let picker = crate::file_dialog::pick_download(request, single_file);
        if let Some(task) = &mut self.file_task {
            task.picker = Some(request);
            task.destination = None;
            task.error = None;
        }
        picker
    }

    #[cfg(windows)]
    pub fn download_destination_chosen(
        &mut self,
        request: Uuid,
        result: Result<Option<DownloadDestination>, String>,
    ) -> bool {
        let Some(task) = self
            .file_task
            .as_mut()
            .filter(|task| task.picker == Some(request))
        else {
            return false;
        };
        task.picker = None;
        match result {
            Ok(Some(destination)) => {
                task.destination = Some(destination);
                self.run_file_task();
            }
            Ok(None) => return self.close_file_task(),
            Err(error) => task.error = Some(error),
        }
        false
    }

    #[cfg(windows)]
    pub fn file_drop_target(&self) -> Option<(Uuid, &Arc<files::Listing>)> {
        self.directory_target()
            .map(|(tab, directory)| (tab.id, directory))
    }

    #[cfg(windows)]
    pub fn start_dropped_upload(&mut self, tab: Uuid, directory: Vec<u8>, sources: Vec<PathBuf>) {
        let Some((active, _)) = self.directory_target() else {
            return;
        };
        if tab != active.id || sources.is_empty() {
            return;
        }
        let target = FileTarget {
            tab,
            parent: directory,
            items: Vec::new(),
        };
        let host = self.transfer_host(&target);
        let mut task = FileTask::new(target, FileCommand::Upload, String::new(), host);
        task.upload_sources = sources;
        self.file_task = Some(task);
        self.terminal_focused = false;
        self.run_file_task();
    }

    #[cfg(windows)]
    pub fn choose_upload_sources(&mut self) -> Task<Message> {
        if !self
            .file_task
            .as_ref()
            .is_some_and(|task| task.command == FileCommand::Upload && self.can_run_file_task(task))
        {
            return Task::none();
        }
        let request = Uuid::new_v4();
        let picker = crate::file_dialog::pick_upload(request);
        if let Some(task) = &mut self.file_task {
            task.picker = Some(request);
            task.upload_sources.clear();
            task.transfer_progress = TransferProgress::default();
            task.error = None;
        }
        picker
    }

    #[cfg(windows)]
    pub fn upload_sources_chosen(
        &mut self,
        request: Uuid,
        result: Result<Option<Vec<PathBuf>>, String>,
    ) -> bool {
        let Some(task) = self
            .file_task
            .as_mut()
            .filter(|task| task.picker == Some(request))
        else {
            return false;
        };
        task.picker = None;
        match result {
            Ok(Some(sources)) if !sources.is_empty() => {
                task.upload_sources = sources;
                self.run_file_task();
            }
            Ok(_) => return self.close_file_task(),
            Err(error) => task.error = Some(error),
        }
        false
    }

    pub fn close_file_task(&mut self) -> bool {
        if let Some(task) = &mut self.file_task
            // Only uploads acknowledge cancellation after staged files are removed.
            && task.command == FileCommand::Upload
            && let Some((_, cancel)) = &mut task.pending
        {
            if let Some(cancel) = cancel.take() {
                let _ = cancel.send(());
            }
            return false;
        }
        if self.file_task.as_ref().is_some_and(FileTask::can_close) {
            self.file_task = None;
            self.terminal_focused = self.active.is_some() && self.remote_editor.is_none();
            return true;
        }
        false
    }

    fn pending_file_task(&mut self, tab_id: Uuid, id: Uuid) -> Option<&mut FileTask> {
        self.file_task.as_mut().filter(|task| {
            task.target.tab == tab_id
                && task
                    .pending
                    .as_ref()
                    .is_some_and(|(pending, _)| *pending == id)
        })
    }

    pub(super) fn update_transfer_progress(
        &mut self,
        tab_id: Uuid,
        id: Uuid,
        progress: TransferProgress,
    ) {
        if let Some(task) = self.pending_file_task(tab_id, id) {
            task.transfer_progress = progress;
        }
    }

    pub(super) fn finish_file_operation(
        &mut self,
        tab_id: Uuid,
        id: Uuid,
        result: Result<String, String>,
    ) -> Task<Message> {
        let Some(task) = self.pending_file_task(tab_id, id) else {
            return Task::none();
        };
        task.pending = None;
        let parent = task.target.parent.clone();
        let destination = (task.command == FileCommand::Move)
            .then(|| task.value.trim_end_matches('/').as_bytes().to_vec());
        let upload_directory = if task.command == FileCommand::Upload {
            task.target
                .items
                .first()
                .map(|item| files::join(&parent, &item.name))
        } else {
            None
        };
        let refresh = task.command != FileCommand::Download;
        let mut focus = Task::none();
        let notice = match result {
            Ok(notice) => {
                if task.command == FileCommand::Download {
                    task.transfer_complete = Some(notice.clone());
                } else if task.minimized {
                    // A background upload must not take focus from the current input.
                    self.file_task = None;
                } else {
                    let uploaded = task.command == FileCommand::Upload;
                    if self.close_file_task() && uploaded {
                        focus = self.focus_after_file_dialog();
                    }
                }
                Some(notice)
            }
            Err(error) => {
                task.error = Some(error);
                None
            }
        };
        if let Some(session) = self.live_session(tab_id)
            && let Some(tab) = &session.tab
        {
            session.files.notice = notice;
            if refresh {
                session.files.refresh_directory(tab, &parent);
                if let Some(upload_directory) = upload_directory {
                    session.files.refresh_directory(tab, &upload_directory);
                }
                if let Some(destination) = destination {
                    let destination = if destination.is_empty() {
                        files::ROOT
                    } else {
                        destination.as_slice()
                    };
                    session.files.refresh_directory(tab, destination);
                }
            }
        }
        focus
    }

    pub(super) fn check_file_connection(&mut self) {
        self.check_remote_editor_connection();
        if self
            .file_menu
            .as_ref()
            .is_some_and(|menu| Self::directory_tab(&self.sessions, menu.target.tab).is_none())
        {
            self.close_file_menu();
        }
        if let Some(task) = &mut self.file_task
            && task.transfer_complete.is_none()
            && Self::directory_tab(&self.sessions, task.target.tab).is_none()
        {
            task.pending = None;
            task.error = Some("SSH session closed".into());
        }
    }
}

#[cfg(not(windows))]
fn default_download_directory() -> String {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join("Downloads").to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn quote_for_terminal(value: &[u8]) -> Vec<u8> {
    if !value.is_empty()
        && value
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_./+-".contains(byte))
    {
        return value.to_vec();
    }
    let valid_utf8 = std::str::from_utf8(value).is_ok();
    let escaped = |byte: u8| byte.is_ascii_control() || (!valid_utf8 && !byte.is_ascii());
    let ansi = value.iter().copied().any(escaped);
    let mut result = Vec::with_capacity(value.len() + 3);
    if ansi {
        result.push(b'$');
    }
    result.push(b'\'');
    for &byte in value {
        match byte {
            b'\'' if !ansi => result.extend_from_slice(b"'\\''"),
            b'\'' | b'\\' if ansi => result.extend_from_slice(&[b'\\', byte]),
            byte if escaped(byte) => result.extend_from_slice(format!("\\x{byte:02x}").as_bytes()),
            byte => result.push(byte),
        }
    }
    result.push(b'\'');
    result
}
