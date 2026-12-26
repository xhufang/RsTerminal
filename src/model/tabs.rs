use std::collections::HashSet;

use iced::{Task, widget::operation};

use super::{CloseTarget, Edge, PaneAction, SessionTarget, Workspace};
use crate::{Message, TAB_NAME, TERMINAL_FOCUS};

#[derive(Clone, Copy, Debug)]
pub(crate) enum TabAction {
    Duplicate,
    Rename,
    TogglePin,
    MoveToSplit(Edge),
    Close,
    CloseOthers,
    CloseRight,
    CloseLeft,
}

#[derive(Clone, Copy)]
pub(crate) struct TabMenu {
    pub tab: usize,
    pub position: iced::Point,
}

pub(crate) struct TabRename {
    pub id: usize,
    pub name: String,
}

pub(crate) struct WorkspaceTab {
    pub id: usize,
    pub name: Option<String>,
    pub pinned: bool,
}

impl WorkspaceTab {
    pub(super) fn new(id: usize) -> Self {
        Self {
            id,
            name: None,
            pinned: false,
        }
    }
}

pub(crate) struct TabGroup {
    pub id: usize,
    pub tabs: Vec<WorkspaceTab>,
    pub selected: Option<usize>,
}

impl TabGroup {
    pub fn new(id: usize) -> Self {
        Self {
            id,
            tabs: Vec::new(),
            selected: None,
        }
    }

    pub fn contains(&self, id: usize) -> bool {
        self.tabs.iter().any(|tab| tab.id == id)
    }

    pub fn current(&self) -> Option<&WorkspaceTab> {
        self.tabs.iter().find(|t| Some(t.id) == self.selected)
    }

    pub fn pinned_count(&self) -> usize {
        self.tabs.partition_point(|tab| tab.pinned)
    }

    pub fn reorder_range(&self, source: usize) -> std::ops::Range<usize> {
        let boundary = self.pinned_count();
        if source < boundary {
            0..boundary
        } else {
            boundary..self.tabs.len()
        }
    }

    pub fn tab_destination(&self, source: usize, target: usize) -> usize {
        let range = self.reorder_range(source);
        target.clamp(range.start, range.end - 1)
    }

    pub(super) fn append(&mut self, tab: WorkspaceTab) {
        let slot = if tab.pinned {
            self.pinned_count()
        } else {
            self.tabs.len()
        };
        self.tabs.insert(slot, tab);
    }

    pub(super) fn remove(&mut self, id: usize) -> Option<WorkspaceTab> {
        let index = self.tabs.iter().position(|tab| tab.id == id)?;
        let tab = self.tabs.remove(index);
        if self.selected == Some(id) {
            self.selected = self
                .tabs
                .get(index)
                .or_else(|| self.tabs.last())
                .map(|t| t.id);
        }
        Some(tab)
    }
}

impl Workspace {
    pub fn tab_group(&self, id: usize) -> Option<&TabGroup> {
        self.tab_groups.iter().find(|g| g.id == id)
    }

    pub fn current_group(&self) -> &TabGroup {
        self.tab_group(self.active_group).expect("active tab group")
    }

    pub fn tab(&self, id: usize) -> Option<&WorkspaceTab> {
        self.tab_groups
            .iter()
            .flat_map(|g| &g.tabs)
            .find(|t| t.id == id)
    }

    pub(super) fn tab_mut(&mut self, id: usize) -> Option<&mut WorkspaceTab> {
        self.tab_groups
            .iter_mut()
            .flat_map(|g| &mut g.tabs)
            .find(|t| t.id == id)
    }

    pub(super) fn insert_tab(&mut self, id: usize, index: usize) {
        let group = self
            .tab_groups
            .iter_mut()
            .find(|g| g.id == self.active_group)
            .unwrap();
        group.tabs.insert(index, WorkspaceTab::new(id));
    }

    pub fn default_tab_name(&self, id: usize) -> &str {
        self.session_name(id)
    }

    pub fn session_name(&self, id: usize) -> &str {
        match self.sessions[&id].target {
            SessionTarget::Ssh(profile) => &self.profiles[profile].connection.name,
            #[cfg(windows)]
            SessionTarget::Local(shell) => shell.label(),
        }
    }

    pub fn tab_name<'a>(&'a self, tab: &'a WorkspaceTab) -> &'a str {
        tab.name
            .as_deref()
            .unwrap_or_else(|| self.session_name(tab.id))
    }

    pub fn reorder_tab(&mut self, id: usize, target: usize) {
        let Some(group) = self.tab_groups.iter_mut().find(|g| g.contains(id)) else {
            return;
        };
        let index = group.tabs.iter().position(|tab| tab.id == id).unwrap();
        let destination = group.tab_destination(index, target);
        if index != destination {
            let tab = group.tabs.remove(index);
            group.tabs.insert(destination, tab);
        }
    }

    pub fn finish_tab_rename(&mut self, save: bool) -> Task<Message> {
        let Some(draft) = self.tab_rename.take() else {
            return Task::none();
        };
        if save && self.tab(draft.id).is_some() {
            let name = draft.name.trim();
            let custom = !name.is_empty() && name != self.default_tab_name(draft.id);
            if let Some(tab) = self.tab_mut(draft.id) {
                tab.name = custom.then(|| name.to_owned());
            }
        }
        self.focus_terminal()
    }

    pub fn tabs_to_close(&self, id: usize, action: TabAction) -> impl Iterator<Item = usize> + '_ {
        let tabs = self
            .tab_groups
            .iter()
            .find(|g| g.contains(id))
            .map_or(&[][..], |g| g.tabs.as_slice());
        let index = tabs.iter().position(|tab| tab.id == id);
        tabs.iter().enumerate().filter_map(move |(i, tab)| {
            let index = index?;
            let matches = match action {
                TabAction::Close => return (tab.id == id).then_some(tab.id),
                TabAction::CloseOthers => i != index,
                TabAction::CloseRight => i > index,
                TabAction::CloseLeft => i < index,
                _ => false,
            };
            (matches && !tab.pinned).then_some(tab.id)
        })
    }

    pub fn run_tab_action(&mut self, action: TabAction) -> Task<Message> {
        if !self.trust.is_empty() {
            return Task::none();
        }
        let Some(menu) = self.tab_menu.take() else {
            return Task::none();
        };
        let id = menu.tab;
        let Some(group) = self.tab_groups.iter().position(|g| g.contains(id)) else {
            return Task::none();
        };
        let index = self.tab_groups[group]
            .tabs
            .iter()
            .position(|tab| tab.id == id)
            .unwrap();
        self.terminal_focused = self.active.is_some();
        match action {
            TabAction::Duplicate => {
                let position = (index + 1).max(self.tab_groups[group].pinned_count());
                self.active_group = self.tab_groups[group].id;
                self.open_session(self.sessions[&id].target, position);
                self.focus_selected_tab()
            }
            TabAction::MoveToSplit(edge) => self.pane_action(
                self.tab_groups[group].id,
                PaneAction::MoveTab(id, Some(edge)),
            ),
            TabAction::Rename => {
                self.tab_rename = Some(TabRename {
                    id,
                    name: self
                        .tab_name(&self.tab_groups[group].tabs[index])
                        .to_owned(),
                });
                self.terminal_focused = false;
                operation::focus(TAB_NAME).chain(operation::select_all(TAB_NAME))
            }
            TabAction::TogglePin => {
                let group = &mut self.tab_groups[group];
                let boundary = group.pinned_count();
                let mut tab = group.tabs.remove(index);
                tab.pinned = !tab.pinned;
                let active = self.active == Some(id);
                group
                    .tabs
                    .insert(if tab.pinned { boundary } else { boundary - 1 }, tab);
                if active {
                    self.focus_selected_tab()
                } else {
                    operation::focus(TERMINAL_FOCUS)
                }
            }
            _ => {
                let closing = self.tabs_to_close(id, action).collect();
                self.request_close(CloseTarget::Tabs(closing))
            }
        }
    }

    pub(super) fn close_sessions(&mut self, ids: impl IntoIterator<Item = usize>) {
        let closing: HashSet<_> = ids.into_iter().collect();
        if closing.is_empty() {
            return;
        }
        for group in &mut self.tab_groups {
            let mut before = 0;
            let mut found = false;
            group.tabs.retain(|tab| {
                found |= Some(tab.id) == group.selected;
                let keep = !closing.contains(&tab.id);
                if keep && !found {
                    before += 1;
                }
                keep
            });
            if group.selected.is_some_and(|id| closing.contains(&id)) {
                group.selected = group
                    .tabs
                    .get(before)
                    .or_else(|| group.tabs.last())
                    .map(|t| t.id);
            }
        }
        self.sessions.retain(|id, _| !closing.contains(id));
        self.reconcile_session_closures(None);
        self.activate(self.current_group().selected);
    }

    pub fn open_tab_menu(&mut self, tab: usize) -> bool {
        if !self.can_manage_tree() || self.tree_menu.is_some() || self.tab(tab).is_none() {
            return false;
        }
        self.tab_menu = Some(TabMenu {
            tab,
            position: self.tree_click,
        });
        self.terminal_focused = false;
        true
    }

    pub fn close_tab_menu(&mut self) {
        if self.tab_menu.take().is_some() {
            self.terminal_focused = self.active.is_some();
        }
    }
}
