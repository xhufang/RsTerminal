use std::collections::{HashMap, HashSet};
use std::fmt;

use iced::Task;
use iced::widget::operation;
use uuid::Uuid;

use super::Workspace;
use crate::terminal::{CommandHistoryStore, SavedCommand};
use crate::{COMMAND_HISTORY_LIST, COMMAND_HISTORY_SEARCH, Message};

#[derive(Clone, Debug)]
pub(crate) enum CommandHistoryAction {
    Open,
    Select(Uuid),
    Search(String),
    Toggle { profile: Uuid, key: String },
    Confirm,
    Cancel,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct HistoryConnection {
    pub id: Uuid,
    label: String,
    endpoint: String,
}

impl fmt::Display for HistoryConnection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.label)
    }
}

pub(crate) struct CommandHistoryDialog {
    pub connections: Vec<HistoryConnection>,
    pub entries: Vec<SavedCommand>,
    pub search: String,
    pub error: Option<String>,
    pub selected: Uuid,
    marked: HashMap<Uuid, HashSet<String>>,
}

impl CommandHistoryDialog {
    pub fn selection(&self) -> Option<&HistoryConnection> {
        self.connections
            .iter()
            .find(|connection| connection.id == self.selected)
    }

    pub fn is_marked(&self, key: &str) -> bool {
        self.marked
            .get(&self.selected)
            .is_some_and(|keys| keys.contains(key))
    }

    pub fn marked_count(&self) -> usize {
        self.marked.values().map(HashSet::len).sum()
    }

    fn select(&mut self, id: Uuid, history: &CommandHistoryStore) {
        let Some(connection) = self
            .connections
            .iter()
            .find(|connection| connection.id == id)
        else {
            return;
        };
        self.selected = id;
        self.error = None;
        self.entries = history
            .saved_commands(id, &connection.endpoint)
            .unwrap_or_else(|error| {
                self.error = Some(format!("Could not read command history. {error}"));
                Vec::new()
            });
    }

    fn toggle(&mut self, profile: Uuid, key: String) {
        if self.selected == profile && self.entries.iter().any(|entry| entry.key == key) {
            let marked = self.marked.entry(profile).or_default();
            if !marked.remove(&key) {
                marked.insert(key);
            }
        }
    }
}

impl Workspace {
    pub fn can_manage_command_history(&self) -> bool {
        #[cfg(windows)]
        if self.update_dialog.is_some() {
            return false;
        }
        !self.profiles.is_empty()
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
            CommandHistoryAction::Select(id) => {
                dialog.select(id, history);
                return scroll_to_start();
            }
            CommandHistoryAction::Search(search) => {
                dialog.search = search;
                return scroll_to_start();
            }
            CommandHistoryAction::Toggle { profile, key } => dialog.toggle(profile, key),
            CommandHistoryAction::Confirm => {
                for connection in &dialog.connections {
                    let Some(keys) = dialog
                        .marked
                        .get(&connection.id)
                        .filter(|keys| !keys.is_empty())
                    else {
                        continue;
                    };
                    if let Err(error) = history.delete(connection.id, keys) {
                        dialog.error = Some(format!(
                            "Could not delete history for {connection}. {error}"
                        ));
                        return Task::none();
                    }
                    if connection.id == dialog.selected {
                        dialog.entries.retain(|entry| !keys.contains(&entry.key));
                    }
                    dialog.marked.remove(&connection.id);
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
        let active = self
            .active_profile()
            .map(|profile| self.profiles[profile].connection.id);
        let mut connections: Vec<_> = self
            .profiles
            .iter()
            .map(|profile| {
                let connection = &profile.connection;
                let endpoint = connection.address();
                HistoryConnection {
                    id: connection.id,
                    label: format!("{} ({endpoint})", connection.name),
                    endpoint,
                }
            })
            .collect();
        connections.sort_by(|left, right| left.label.cmp(&right.label));
        let selected = active.unwrap_or(connections[0].id);
        let Some(history) = self.command_history_store() else {
            return Task::none();
        };
        let mut dialog = CommandHistoryDialog {
            connections,
            entries: Vec::new(),
            search: String::new(),
            error: None,
            selected,
            marked: HashMap::new(),
        };
        match active
            .map(|profile| history.flush_profile(profile))
            .transpose()
        {
            Ok(_) => dialog.select(selected, history),
            Err(error) => {
                dialog.error = Some(format!("Could not save pending command history. {error}"))
            }
        }
        self.terminal_focused = false;
        self.terminal_completion = None;
        self.command_history_dialog = Some(dialog);
        operation::focus(COMMAND_HISTORY_SEARCH)
    }
}

fn scroll_to_start() -> Task<Message> {
    operation::scroll_to(
        COMMAND_HISTORY_LIST,
        operation::AbsoluteOffset {
            x: None,
            y: Some(0.0),
        },
    )
}
