use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
#[cfg(windows)]
use std::path::PathBuf;

use alacritty_terminal::grid::Scroll;
use iced::widget::operation;
use iced::{Rectangle, Task, clipboard};

use super::{Session, SessionTarget, Workspace};
use crate::storage::HistoryOrder;
use crate::terminal::{CommandHistoryStore, HistorySource, Input, SavedCommand};
#[cfg(windows)]
use crate::terminal::{HistoryRelocationProgress, HistoryRelocationUpdate};
use crate::{
    COMMAND_HISTORY_CONNECTION_SEARCH, COMMAND_HISTORY_CONNECTION_TREE, COMMAND_HISTORY_LIST,
    COMMAND_HISTORY_SEARCH, Message,
};

#[derive(Clone, Debug)]
pub(crate) enum CommandHistoryAction {
    Open,
    Resize(Rectangle),
    Select(HistorySource),
    ToggleGroup(usize),
    #[cfg(windows)]
    ToggleLocalGroup,
    SearchConnections(String),
    Search(String),
    Sort(HistoryOrder),
    Copy(String),
    Insert(String),
    Toggle {
        source: HistorySource,
        key: String,
    },
    #[cfg(windows)]
    ChooseLocation,
    #[cfg(windows)]
    LocationChosen(Result<Option<PathBuf>, String>),
    #[cfg(windows)]
    LocationUpdated(HistoryRelocationUpdate),
    Confirm,
    Cancel,
}

struct HistoryConnection {
    source: HistorySource,
    label: String,
    endpoint: String,
}

#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum LocationWork {
    Choosing,
    Syncing(HistoryRelocationProgress),
}

#[cfg(windows)]
pub(crate) struct CommandHistoryLocation {
    pub directory: Option<PathBuf>,
    pub error: Option<String>,
    pub synced: bool,
    work: Option<LocationWork>,
}

#[cfg(windows)]
impl CommandHistoryLocation {
    fn load(history: &CommandHistoryStore) -> Self {
        let (directory, error) = match history.location() {
            Ok(directory) => (Some(directory), None),
            Err(error) => (
                None,
                Some(format!("Could not read the current location. {error}")),
            ),
        };
        Self {
            directory,
            error,
            synced: false,
            work: None,
        }
    }

    pub fn busy(&self) -> bool {
        self.work.is_some()
    }

    pub fn progress(&self) -> Option<HistoryRelocationProgress> {
        match self.work {
            Some(LocationWork::Syncing(progress)) => Some(progress),
            _ => None,
        }
    }
}

pub(crate) struct CommandHistoryDialog {
    connections: Vec<HistoryConnection>,
    pub bounds: Option<Rectangle>,
    pub expanded_groups: HashSet<usize>,
    #[cfg(windows)]
    pub local_group_expanded: bool,
    pub connection_query: String,
    pub entries: Vec<SavedCommand>,
    pub order: HistoryOrder,
    pub search: String,
    pub error: Option<String>,
    pub selected: Option<HistorySource>,
    #[cfg(windows)]
    pub location: CommandHistoryLocation,
    marked: HashMap<HistorySource, HashSet<String>>,
}

impl CommandHistoryDialog {
    #[cfg(windows)]
    pub fn location_busy(&self) -> bool {
        self.location.busy()
    }

    pub fn is_marked(&self, key: &str) -> bool {
        self.selected
            .and_then(|source| self.marked.get(&source))
            .is_some_and(|keys| keys.contains(key))
    }

    pub fn marked_count(&self) -> usize {
        self.marked.values().map(HashSet::len).sum()
    }

    fn sort(&mut self) {
        self.entries.sort_by_key(|entry| {
            let count = match self.order {
                HistoryOrder::Frequent => entry.use_count,
                HistoryOrder::Recent => 0,
            };
            Reverse((count, entry.recorded_at))
        });
    }

    fn select(&mut self, source: HistorySource, history: &CommandHistoryStore) {
        let Some(connection) = self
            .connections
            .iter()
            .find(|connection| connection.source == source)
        else {
            return;
        };
        self.selected = Some(source);
        self.error = None;
        self.entries = history
            .flush_profile(source)
            .map_err(|error| format!("Could not save pending command history. {error}"))
            .and_then(|()| {
                history
                    .saved_commands(source, &connection.endpoint)
                    .map_err(|error| format!("Could not read command history. {error}"))
            })
            .unwrap_or_else(|error| {
                self.error = Some(error);
                Vec::new()
            });
        if self.order == HistoryOrder::Recent {
            self.sort();
        }
    }

    fn toggle(&mut self, source: HistorySource, key: String) {
        if self.selected == Some(source) && self.entries.iter().any(|entry| entry.key == key) {
            let marked = self.marked.entry(source).or_default();
            if !marked.remove(&key) {
                marked.insert(key);
            }
        }
    }
}

impl Session {
    pub fn can_insert_history(&self) -> bool {
        self.is_connected() && self.continuation.is_none() && self.remaining_paste_lines() == 0
    }
}

impl Workspace {
    pub(super) fn command_history_source(&self, session: usize) -> Option<HistorySource> {
        match self.sessions.get(&session)?.target {
            SessionTarget::Ssh(profile) => {
                Some(HistorySource::Ssh(self.profiles[profile].connection.id))
            }
            #[cfg(windows)]
            SessionTarget::Local(shell) => Some(HistorySource::Local(shell)),
        }
    }

    pub fn can_manage_command_history(&self) -> bool {
        #[cfg(windows)]
        if self.update_dialog.is_some() {
            return false;
        }
        (cfg!(windows) || !self.profiles.is_empty())
            && self.can_manage_tree()
            && self.tree_menu.is_none()
            && self.terminal_menu.is_none()
            && self.terminal_send_dialog.is_none()
    }

    pub fn manage_command_history(&mut self, action: CommandHistoryAction) -> Task<Message> {
        if matches!(action, CommandHistoryAction::Open) {
            return self.open_command_history();
        }
        let (Some(dialog), Some(history)) =
            (&mut self.command_history_dialog, &self.command_history)
        else {
            return Task::none();
        };
        #[cfg(windows)]
        if dialog.location_busy()
            && !matches!(
                &action,
                CommandHistoryAction::Resize(_)
                    | CommandHistoryAction::LocationChosen(_)
                    | CommandHistoryAction::LocationUpdated(_)
            )
        {
            return Task::none();
        }
        match action {
            CommandHistoryAction::Open => unreachable!(),
            CommandHistoryAction::Resize(bounds) => dialog.bounds = Some(bounds),
            CommandHistoryAction::Select(source) => {
                dialog.select(source, history);
                return Task::batch([
                    scroll_to_start(COMMAND_HISTORY_LIST),
                    operation::focus(COMMAND_HISTORY_SEARCH),
                ]);
            }
            CommandHistoryAction::ToggleGroup(id) => {
                if !dialog.expanded_groups.remove(&id) {
                    dialog.expanded_groups.insert(id);
                }
            }
            #[cfg(windows)]
            CommandHistoryAction::ToggleLocalGroup => {
                dialog.local_group_expanded = !dialog.local_group_expanded;
            }
            CommandHistoryAction::SearchConnections(query) => {
                dialog.connection_query = query;
                return scroll_to_start(COMMAND_HISTORY_CONNECTION_TREE);
            }
            CommandHistoryAction::Search(search) => {
                dialog.search = search;
                return scroll_to_start(COMMAND_HISTORY_LIST);
            }
            CommandHistoryAction::Sort(order) => {
                dialog.order = order;
                dialog.sort();
                if let Err(error) = order.save() {
                    dialog.error = Some(error);
                }
                return scroll_to_start(COMMAND_HISTORY_LIST);
            }
            CommandHistoryAction::Copy(key) => {
                if let Some(entry) = dialog.entries.iter().find(|entry| entry.key == key) {
                    return clipboard::write(entry.command.to_string());
                }
            }
            CommandHistoryAction::Insert(key) => {
                if dialog.marked_count() != 0 || !self.trust.is_empty() {
                    return Task::none();
                }
                let Some(entry) = dialog.entries.iter().find(|entry| entry.key == key) else {
                    return Task::none();
                };
                let Some(session) = self
                    .active
                    .and_then(|id| self.sessions.get_mut(&id))
                    .filter(|session| session.can_insert_history())
                else {
                    dialog.error = Some("No active terminal is ready for input.".into());
                    return Task::none();
                };
                match session.send_terminal(Input::InsertHistory(&entry.command)) {
                    Ok(true) => {
                        session.input_error = None;
                        session.search = None;
                        if let Some(screen) = &session.screen {
                            screen.scroll(Scroll::Bottom);
                        }
                        self.command_history_dialog = None;
                        return self.focus_terminal();
                    }
                    Ok(false) => dialog.error = Some("The terminal is not ready.".into()),
                    Err(error) => dialog.error = Some(error.into()),
                }
            }
            CommandHistoryAction::Toggle { source, key } => dialog.toggle(source, key),
            #[cfg(windows)]
            CommandHistoryAction::ChooseLocation => {
                let location = &mut dialog.location;
                if !location.busy() {
                    location.error = None;
                    location.synced = false;
                    location.work = Some(LocationWork::Choosing);
                    return crate::file_dialog::pick_history_folder();
                }
            }
            #[cfg(windows)]
            CommandHistoryAction::LocationChosen(result) => {
                let location = &mut dialog.location;
                if location.work == Some(LocationWork::Choosing) {
                    location.work = None;
                    match result {
                        Ok(Some(directory)) => {
                            location.work = Some(LocationWork::Syncing(
                                HistoryRelocationProgress::CheckingDirectory,
                            ));
                            return Task::run(history.relocate(directory), |update| {
                                Message::CommandHistory(CommandHistoryAction::LocationUpdated(
                                    update,
                                ))
                            });
                        }
                        Ok(None) => {}
                        Err(error) => location.error = Some(error),
                    }
                }
            }
            #[cfg(windows)]
            CommandHistoryAction::LocationUpdated(update) => {
                let location = &mut dialog.location;
                if location.progress().is_none() {
                    return Task::none();
                }
                match update {
                    HistoryRelocationUpdate::Progress(progress) => {
                        location.work = Some(LocationWork::Syncing(progress));
                    }
                    HistoryRelocationUpdate::Finished(result) => {
                        location.work = None;
                        match result {
                            Ok(directory) => {
                                location.synced = location.directory.as_ref() != Some(&directory);
                                location.directory = Some(directory);
                                if location.synced
                                    && let Some(source) = dialog.selected
                                {
                                    dialog.select(source, history);
                                }
                            }
                            Err(error) => location.error = Some(error),
                        }
                    }
                }
            }
            CommandHistoryAction::Confirm => {
                for connection in &dialog.connections {
                    let Some(keys) = dialog
                        .marked
                        .get(&connection.source)
                        .filter(|keys| !keys.is_empty())
                    else {
                        continue;
                    };
                    if let Err(error) = history.delete(connection.source, keys) {
                        dialog.error = Some(format!(
                            "Could not delete history for {}. {error}",
                            connection.label
                        ));
                        return Task::none();
                    }
                    if dialog.selected == Some(connection.source) {
                        dialog.entries.retain(|entry| !keys.contains(&entry.key));
                    }
                    dialog.marked.remove(&connection.source);
                }
                self.command_history_dialog = None;
                return self.focus_terminal();
            }
            CommandHistoryAction::Cancel => {
                self.command_history_dialog = None;
                return self.focus_terminal();
            }
        }
        Task::none()
    }

    fn open_command_history(&mut self) -> Task<Message> {
        if !self.can_manage_command_history() {
            return Task::none();
        }
        let mut connections: Vec<_> = self
            .profiles
            .iter()
            .map(|profile| {
                let connection = &profile.connection;
                let endpoint = connection.address();
                HistoryConnection {
                    source: HistorySource::Ssh(connection.id),
                    label: format!("{} ({endpoint})", connection.name),
                    endpoint,
                }
            })
            .collect();
        #[cfg(windows)]
        connections.extend(crate::local::Shell::ALL.map(|shell| HistoryConnection {
            source: HistorySource::Local(shell),
            label: shell.name().into(),
            endpoint: shell.name().into(),
        }));
        connections.sort_by(|left, right| left.label.cmp(&right.label));
        let expanded_groups = self
            .groups
            .iter()
            .enumerate()
            .filter_map(|(id, group)| group.expanded.then_some(id))
            .collect();
        let Some(_history) = self.command_history_store() else {
            return Task::none();
        };
        #[cfg(windows)]
        let location = CommandHistoryLocation::load(_history);
        self.terminal_focused = false;
        self.terminal_completion = None;
        self.command_history_dialog = Some(CommandHistoryDialog {
            connections,
            bounds: None,
            expanded_groups,
            #[cfg(windows)]
            local_group_expanded: self.local_group_expanded || self.profiles.is_empty(),
            connection_query: String::new(),
            entries: Vec::new(),
            order: HistoryOrder::load(),
            search: String::new(),
            error: None,
            selected: None,
            #[cfg(windows)]
            location,
            marked: HashMap::new(),
        });
        operation::focus(COMMAND_HISTORY_CONNECTION_SEARCH)
    }
}

fn scroll_to_start(id: &'static str) -> Task<Message> {
    operation::scroll_to(
        id,
        operation::AbsoluteOffset {
            x: None,
            y: Some(0.0),
        },
    )
}
