use std::collections::HashSet;

use iced::{Task, widget::operation};

use super::{CloseTarget, SessionTarget, Workspace};
use crate::{Message, TAB_NAME, TERMINAL_FOCUS};

#[derive(Clone, Copy, Debug)]
pub(crate) enum TabAction {
    Duplicate,
    Rename,
    TogglePin,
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

impl Workspace {
    pub fn default_tab_name(&self, id: usize) -> &str {
        match self.sessions[&id].target {
            SessionTarget::Ssh(profile) => &self.profiles[profile].connection.name,
            #[cfg(windows)]
            SessionTarget::Local(shell) => shell.name(),
        }
    }

    pub fn tab_name(&self, id: usize) -> &str {
        self.sessions[&id]
            .tab_name
            .as_deref()
            .unwrap_or_else(|| self.default_tab_name(id))
    }

    pub fn pinned_count(&self) -> usize {
        self.tabs.partition_point(|id| self.sessions[id].pinned)
    }

    // The slot is a gap in the original list, before the dragged tab is removed.
    pub fn tab_slot(&self, id: usize, slot: usize) -> usize {
        let boundary = self.pinned_count();
        if self.sessions[&id].pinned {
            slot.min(boundary)
        } else {
            slot.clamp(boundary, self.tabs.len())
        }
    }

    pub fn reorder_tab(&mut self, id: usize, slot: usize) {
        let Some(index) = self.tabs.iter().position(|&tab| tab == id) else {
            return;
        };
        let slot = self.tab_slot(id, slot);
        let destination = if slot > index { slot - 1 } else { slot };
        if index != destination {
            self.tabs.remove(index);
            self.tabs.insert(destination, id);
        }
    }

    pub fn finish_tab_rename(&mut self, save: bool) -> Task<Message> {
        let Some(draft) = self.tab_rename.take() else {
            return Task::none();
        };
        if save && self.sessions.contains_key(&draft.id) {
            let name = draft.name.trim();
            let custom = !name.is_empty() && name != self.default_tab_name(draft.id);
            if let Some(session) = self.sessions.get_mut(&draft.id) {
                session.tab_name = custom.then(|| name.to_owned());
            }
        }
        self.focus_terminal()
    }

    pub fn tabs_to_close(&self, id: usize, action: TabAction) -> impl Iterator<Item = usize> + '_ {
        let index = self.tabs.iter().position(|&tab| tab == id);
        self.tabs.iter().enumerate().filter_map(move |(i, &tab)| {
            let index = index?;
            let matches = match action {
                TabAction::Close => return (tab == id).then_some(tab),
                TabAction::CloseOthers => i != index,
                TabAction::CloseRight => i > index,
                TabAction::CloseLeft => i < index,
                _ => false,
            };
            (matches && !self.sessions[&tab].pinned).then_some(tab)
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
        let Some(index) = self.tabs.iter().position(|&tab| tab == id) else {
            return Task::none();
        };
        self.terminal_focused = self.active.is_some();
        match action {
            TabAction::Duplicate => {
                let position = (index + 1).max(self.pinned_count());
                self.open_session(self.sessions[&id].target, position);
                self.focus_selected_tab()
            }
            TabAction::Rename => {
                self.tab_rename = Some(TabRename {
                    id,
                    name: self.tab_name(id).to_owned(),
                });
                self.terminal_focused = false;
                operation::focus(TAB_NAME).chain(operation::select_all(TAB_NAME))
            }
            TabAction::TogglePin => {
                let boundary = self.pinned_count();
                self.tabs.remove(index);
                let session = self.sessions.get_mut(&id).expect("open tab");
                session.pinned = !session.pinned;
                self.tabs.insert(
                    if session.pinned {
                        boundary
                    } else {
                        boundary - 1
                    },
                    id,
                );
                if self.active == Some(id) {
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

    pub(super) fn close_tabs(&mut self, ids: impl IntoIterator<Item = usize>) {
        let closing: HashSet<_> = ids.into_iter().collect();
        if closing.is_empty() {
            return;
        }
        let kept = |id: &usize| !closing.contains(id);
        let active = self
            .active
            .filter(kept)
            .or_else(|| {
                let index = self.tabs.iter().position(|&id| Some(id) == self.active)?;
                self.tabs[index + 1..].iter().copied().find(kept)
            })
            .or_else(|| self.tabs.iter().rev().copied().find(kept));
        self.tabs.retain(kept);
        self.sessions.retain(|id, _| kept(id));
        self.reconcile_session_closures();
        if self.active != active {
            self.activate(active);
        }
    }

    pub fn open_tab_menu(&mut self, tab: usize) -> bool {
        if !self.can_manage_tree() || self.tree_menu.is_some() || !self.sessions.contains_key(&tab)
        {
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
