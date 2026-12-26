use std::collections::{HashMap, HashSet};
#[cfg(windows)]
use std::path::PathBuf;
use std::sync::Arc;

use iced::widget::operation;
use iced::{Task, clipboard};
use uuid::Uuid;

use super::{Profile, SessionTarget, Workspace, settings::Page};
#[cfg(windows)]
use crate::i18n::tr_format;
use crate::storage::HistoryOrder;
use crate::terminal::{CommandHistoryStore, HistorySource, SavedCommands};
use crate::{
    COMMAND_HISTORY_CONNECTION_SEARCH, COMMAND_HISTORY_CONNECTION_TREE, COMMAND_HISTORY_LIST,
    COMMAND_HISTORY_SEARCH, Message,
};

#[derive(Clone, Debug)]
pub(crate) enum CommandHistoryAction {
    Browse(bool),
    Connections,
    Select(HistorySource),
    ToggleGroup(usize),
    #[cfg(windows)]
    ToggleLocalGroup,
    SearchConnections(String),
    Search(String),
    Sort(HistoryOrder),
    #[cfg(windows)]
    LocationLoaded(Uuid, CommandHistoryLocation),
    Loaded {
        request: Uuid,
        result: Result<Arc<SavedCommands>, String>,
    },
    Viewport {
        list: Uuid,
        first_row: Option<usize>,
        height: f32,
    },
    Copy {
        list: Uuid,
        index: usize,
    },
    Toggle {
        list: Uuid,
        index: usize,
    },
    UndoAll,
}

#[cfg(windows)]
#[derive(Clone, Debug)]
pub(crate) struct CommandHistoryLocation {
    pub directory: Option<PathBuf>,
    pub error: Option<String>,
    pub synced: bool,
}

#[cfg(windows)]
impl CommandHistoryLocation {
    pub(super) fn load(config_dir: &std::path::Path) -> Self {
        let (directory, error) = match CommandHistoryStore::location(config_dir) {
            Ok(directory) => (Some(directory), None),
            Err(error) => (
                None,
                Some(tr_format!(
                    "Could not read the current location. {error}",
                    "无法读取当前位置。{error}"
                )),
            ),
        };
        Self {
            directory,
            error,
            synced: false,
        }
    }
}

#[derive(Default)]
pub(crate) struct HistoryBrowser {
    pub visible: bool,
    pub expanded_groups: HashSet<usize>,
    #[cfg(windows)]
    pub local_group_expanded: bool,
    pub connection_query: String,
    pub commands: Arc<SavedCommands>,
    pub matches: Vec<usize>,
    pub list_id: Uuid,
    pub first_row: usize,
    pub height: f32,
    loading: Option<(Uuid, iced::task::Handle)>,
    pub search: String,
    query: String,
    pub error: Option<String>,
    pub selected: Option<HistorySource>,
    marked: HashMap<HistorySource, Arc<HashSet<String>>>,
    marked_count: usize,
}

impl HistoryBrowser {
    pub(super) fn new(state: &Workspace) -> Self {
        let selected = state.active.and_then(|id| state.command_history_source(id));
        let mut expanded_groups: HashSet<_> = state
            .groups
            .iter()
            .enumerate()
            .filter_map(|(id, group)| group.expanded.then_some(id))
            .collect();
        let mut parent = state
            .active_profile()
            .and_then(|id| state.profiles[id].group);
        #[cfg(windows)]
        let local_group_expanded = state.local_group_expanded
            || state.profiles.is_empty()
            || matches!(selected, Some(HistorySource::Local(_)));
        #[cfg(windows)]
        if local_group_expanded && let Some(local) = super::Group::local_index(&state.groups) {
            expanded_groups.insert(local);
        }
        while let Some(id) = parent {
            expanded_groups.insert(id);
            parent = state.groups[id].parent;
        }
        Self {
            selected,
            expanded_groups,
            #[cfg(windows)]
            local_group_expanded,
            ..Self::default()
        }
    }

    pub fn is_marked(&self, key: &str) -> bool {
        self.selected
            .and_then(|source| self.marked.get(&source))
            .is_some_and(|keys| keys.contains(key))
    }

    pub fn marked_count(&self) -> usize {
        self.marked_count
    }

    pub fn loading(&self) -> bool {
        self.loading.is_some()
    }

    fn filter(&mut self, order: HistoryOrder) {
        self.matches.clear();
        let commands = &self.commands;
        let query = self.query.as_str();
        let include = |&index: &usize| query.is_empty() || commands.entries[index].matches(query);
        match order {
            HistoryOrder::Frequent => self
                .matches
                .extend((0..commands.entries.len()).filter(include)),
            HistoryOrder::Recent => self
                .matches
                .extend(commands.recent.iter().copied().filter(include)),
        }
        // Reset the scrollable and reject delayed row events from the old ordering.
        self.list_id = Uuid::new_v4();
        self.first_row = 0;
    }

    fn reset_results(&mut self) {
        self.loading = None;
        self.commands = Arc::default();
        self.matches.clear();
        self.first_row = 0;
        self.list_id = Uuid::new_v4();
        self.error = None;
    }

    pub(super) fn reload(
        &mut self,
        profiles: &[Profile],
        history: &CommandHistoryStore,
    ) -> Task<Message> {
        self.reset_results();
        let Some(source) = self.selected else {
            return Task::none();
        };
        let endpoint = match source {
            HistorySource::Ssh(id) => {
                let Some(profile) = profiles.iter().find(|p| p.connection.id == id) else {
                    self.selected = None;
                    return Task::none();
                };
                profile.connection.address()
            }
            #[cfg(windows)]
            HistorySource::Local(shell) => shell.name().to_owned(),
        };
        let request = Uuid::new_v4();
        let (task, handle) =
            Task::perform(history.saved_commands(source, endpoint), move |result| {
                Message::CommandHistory(CommandHistoryAction::Loaded { request, result })
            })
            .abortable();
        self.loading = Some((request, handle.abort_on_drop()));
        task
    }

    pub(super) fn clear(&mut self) {
        self.undo_all();
        self.reset_results();
    }

    fn undo_all(&mut self) {
        self.marked.clear();
        self.marked_count = 0;
    }

    pub(super) fn next_deletion(&self) -> Option<(HistorySource, Arc<HashSet<String>>)> {
        self.marked
            .iter()
            .next()
            .map(|(&source, keys)| (source, keys.clone()))
    }

    pub(super) fn deleted(&mut self, source: HistorySource) {
        if let Some(keys) = self.marked.remove(&source) {
            self.marked_count -= keys.len();
        }
    }

    fn toggle(&mut self, index: usize) {
        let (Some(source), Some(entry)) = (self.selected, self.commands.entries.get(index)) else {
            return;
        };
        let keys = Arc::make_mut(self.marked.entry(source).or_default());
        if keys.remove(&entry.key) {
            self.marked_count -= 1;
        } else {
            keys.insert(entry.key.clone());
            self.marked_count += 1;
        }
        if keys.is_empty() {
            self.marked.remove(&source);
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

    pub fn manage_command_history(&mut self, action: CommandHistoryAction) -> Task<Message> {
        let blocked = self.close_prompt.is_some()
            || !self.trust.is_empty()
            || self
                .settings_dialog
                .as_ref()
                .is_none_or(|dialog| dialog.settings_task.is_some());
        if !blocked && matches!(action, CommandHistoryAction::Browse(true)) {
            let _ = self.command_history_store();
        }
        let Some(dialog) = &mut self.settings_dialog else {
            return Task::none();
        };
        let browser = &mut dialog.history;
        match action {
            // Completion and layout events can arrive behind a modal prompt.
            #[cfg(windows)]
            CommandHistoryAction::LocationLoaded(request, location) => {
                if dialog.location_request == Some(request) {
                    dialog.location_request = None;
                    dialog.location = Some(location);
                }
            }
            CommandHistoryAction::Loaded { request, result } => {
                if browser
                    .loading
                    .as_ref()
                    .is_none_or(|(id, _)| *id != request)
                {
                    return Task::none();
                }
                browser.loading = None;
                match result {
                    Ok(commands) => {
                        browser.commands = commands;
                        browser.filter(dialog.draft.commands.order);
                        return scroll_to_start(COMMAND_HISTORY_LIST);
                    }
                    Err(error) => browser.error = Some(error),
                }
            }
            CommandHistoryAction::Viewport {
                list,
                first_row,
                height,
            } => {
                if browser.list_id == list {
                    browser.height = height;
                    if let Some(row) = first_row {
                        browser.first_row = row;
                    }
                }
            }
            _ if blocked => return Task::none(),
            CommandHistoryAction::Browse(visible) => {
                dialog.page = Page::CommandHistory;
                browser.visible = visible;
                if visible && let Some(history) = &self.command_history {
                    let load = browser.reload(&self.profiles, history);
                    let focus = operation::focus(if browser.selected.is_some() {
                        COMMAND_HISTORY_SEARCH
                    } else {
                        COMMAND_HISTORY_CONNECTION_SEARCH
                    });
                    return Task::batch([load, focus]);
                } else if !visible {
                    browser.reset_results();
                }
            }
            CommandHistoryAction::UndoAll => browser.undo_all(),
            _ if !browser.visible || dialog.page != Page::CommandHistory => return Task::none(),
            CommandHistoryAction::Connections => {
                browser.selected = None;
                browser.reset_results();
                return operation::focus(COMMAND_HISTORY_CONNECTION_SEARCH);
            }
            CommandHistoryAction::Select(source) => {
                let Some(history) = &self.command_history else {
                    return Task::none();
                };
                browser.selected = Some(source);
                return Task::batch([
                    browser.reload(&self.profiles, history),
                    operation::focus(COMMAND_HISTORY_SEARCH),
                ]);
            }
            CommandHistoryAction::ToggleGroup(id) => {
                if !browser.expanded_groups.remove(&id) {
                    browser.expanded_groups.insert(id);
                }
            }
            #[cfg(windows)]
            CommandHistoryAction::ToggleLocalGroup => {
                browser.local_group_expanded = !browser.local_group_expanded;
            }
            CommandHistoryAction::SearchConnections(query) => {
                browser.connection_query = query;
                return scroll_to_start(COMMAND_HISTORY_CONNECTION_TREE);
            }
            CommandHistoryAction::Search(search) => {
                let query = search.trim().to_lowercase();
                browser.search = search;
                if query != browser.query {
                    browser.query = query;
                    browser.filter(dialog.draft.commands.order);
                    return scroll_to_start(COMMAND_HISTORY_LIST);
                }
            }
            CommandHistoryAction::Sort(order) => {
                dialog.draft.commands.order = order;
                browser.filter(order);
                return scroll_to_start(COMMAND_HISTORY_LIST);
            }
            CommandHistoryAction::Copy { list, index } => {
                if browser.list_id == list
                    && let Some(entry) = browser.commands.entries.get(index)
                {
                    return clipboard::write(entry.command.to_string());
                }
            }
            CommandHistoryAction::Toggle { list, index } => {
                if browser.list_id == list {
                    browser.toggle(index);
                }
            }
        }
        Task::none()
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
