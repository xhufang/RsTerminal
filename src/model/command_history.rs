use std::collections::{HashMap, HashSet};

use iced::widget::operation;
use iced::{Rectangle, Task};

use super::{SessionTarget, Workspace};
use crate::terminal::{CommandHistoryStore, HistorySource, SavedCommand};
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
    Toggle {
        source: HistorySource,
        key: String,
    },
    Confirm,
    Cancel,
}

struct HistoryConnection {
    source: HistorySource,
    label: String,
    endpoint: String,
}

pub(crate) struct CommandHistoryDialog {
    connections: Vec<HistoryConnection>,
    pub bounds: Option<Rectangle>,
    pub expanded_groups: HashSet<usize>,
    #[cfg(windows)]
    pub local_group_expanded: bool,
    pub connection_query: String,
    pub entries: Vec<SavedCommand>,
    pub search: String,
    pub error: Option<String>,
    pub selected: Option<HistorySource>,
    marked: HashMap<HistorySource, HashSet<String>>,
}

impl CommandHistoryDialog {
    pub fn is_marked(&self, key: &str) -> bool {
        self.selected
            .and_then(|source| self.marked.get(&source))
            .is_some_and(|keys| keys.contains(key))
    }

    pub fn marked_count(&self) -> usize {
        self.marked.values().map(HashSet::len).sum()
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
            CommandHistoryAction::Toggle { source, key } => dialog.toggle(source, key),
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
        if self.command_history_store().is_none() {
            return Task::none();
        }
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
            search: String::new(),
            error: None,
            selected: None,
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
