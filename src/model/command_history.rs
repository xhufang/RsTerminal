use std::collections::{HashMap, HashSet};

use iced::widget::operation;
use iced::{Rectangle, Task};
use uuid::Uuid;

use super::Workspace;
use crate::terminal::{CommandHistoryStore, SavedCommand};
use crate::{COMMAND_HISTORY_LIST, COMMAND_HISTORY_SEARCH, Message};

#[derive(Clone, Debug)]
pub(crate) enum CommandHistoryAction {
    Open,
    Resize(Rectangle),
    Select(Uuid),
    ToggleGroup(usize),
    Search(String),
    Toggle { profile: Uuid, key: String },
    Confirm,
    Cancel,
}

struct HistoryConnection {
    id: Uuid,
    label: String,
    endpoint: String,
}

pub(crate) struct CommandHistoryDialog {
    connections: Vec<HistoryConnection>,
    pub bounds: Option<Rectangle>,
    pub expanded_groups: HashSet<usize>,
    pub entries: Vec<SavedCommand>,
    pub search: String,
    pub error: Option<String>,
    pub selected: Option<Uuid>,
    marked: HashMap<Uuid, HashSet<String>>,
}

impl CommandHistoryDialog {
    pub fn is_marked(&self, key: &str) -> bool {
        self.selected
            .and_then(|profile| self.marked.get(&profile))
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
        self.selected = Some(id);
        self.error = None;
        self.entries = history
            .flush_profile(id)
            .map_err(|error| format!("Could not save pending command history. {error}"))
            .and_then(|()| {
                history
                    .saved_commands(id, &connection.endpoint)
                    .map_err(|error| format!("Could not read command history. {error}"))
            })
            .unwrap_or_else(|error| {
                self.error = Some(error);
                Vec::new()
            });
    }

    fn toggle(&mut self, profile: Uuid, key: String) {
        if self.selected == Some(profile) && self.entries.iter().any(|entry| entry.key == key) {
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
            CommandHistoryAction::Resize(bounds) => dialog.bounds = Some(bounds),
            CommandHistoryAction::Select(id) => {
                dialog.select(id, history);
                return Task::batch([scroll_to_start(), operation::focus(COMMAND_HISTORY_SEARCH)]);
            }
            CommandHistoryAction::ToggleGroup(id) => {
                if !dialog.expanded_groups.remove(&id) {
                    dialog.expanded_groups.insert(id);
                }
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
                            "Could not delete history for {}. {error}",
                            connection.label
                        ));
                        return Task::none();
                    }
                    if dialog.selected == Some(connection.id) {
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
            entries: Vec::new(),
            search: String::new(),
            error: None,
            selected: None,
            marked: HashMap::new(),
        });
        Task::none()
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
