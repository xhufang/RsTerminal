use std::collections::HashSet;

use iced::Point;
use uuid::Uuid;

use super::{Group, GroupChoice, GroupPicker, Workspace};
use crate::i18n::{tr, tr_format};
use crate::storage::credentials;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TreeTarget {
    Group(Uuid),
    Connection(Uuid),
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum TreeAction {
    Edit,
    Tunnels,
    NewGroup,
    NewConnection,
    Move,
    Delete,
}

#[derive(Clone, Copy)]
pub(crate) struct TreeMenu {
    pub target: TreeTarget,
    pub position: Point,
}

#[derive(Clone, Copy)]
pub(crate) enum TreeIndex {
    Group(usize),
    Connection(usize),
}

pub(crate) enum Management {
    Move(MoveDraft),
    Delete(DeleteDraft),
}

pub(crate) struct MoveDraft {
    target: TreeTarget,
    pub name: String,
    pub picker: GroupPicker,
    pub destination: Option<GroupChoice>,
    pub error: Option<String>,
}

pub(crate) struct DeleteDraft {
    pub target: TreeTarget,
    pub name: String,
    pub connections: usize,
    pub warnings: Vec<String>,
    pub error: Option<String>,
}

pub(crate) struct GroupTree {
    pub roots: Vec<usize>,
    pub children: Vec<Vec<usize>>,
}

impl GroupTree {
    pub(super) fn new(groups: &[Group]) -> Self {
        let mut tree = Self {
            roots: Vec::new(),
            children: vec![Vec::new(); groups.len()],
        };
        for (id, group) in groups.iter().enumerate() {
            match group.parent {
                Some(parent) => tree.children[parent].push(id),
                None => tree.roots.push(id),
            }
        }
        tree
    }

    pub fn parent_order(&self) -> Vec<usize> {
        let mut order = Vec::with_capacity(self.children.len());
        order.extend(&self.roots);
        let mut index = 0;
        while let Some(&id) = order.get(index) {
            order.extend(&self.children[id]);
            index += 1;
        }
        order
    }

    fn subtree(&self, root: usize) -> Vec<bool> {
        let mut selected = vec![false; self.children.len()];
        let mut pending = vec![root];
        while let Some(id) = pending.pop() {
            selected[id] = true;
            pending.extend(&self.children[id]);
        }
        selected
    }
}

impl Workspace {
    pub fn group_tree(&self) -> GroupTree {
        GroupTree::new(&self.groups)
    }

    pub fn can_manage_tree(&self) -> bool {
        self.store.is_some() && self.workspace_available()
    }

    fn workspace_available(&self) -> bool {
        self.settings_dialog.is_none()
            && self.tunnels.dialog.is_none()
            && self.editor.is_none()
            && self.group_draft.is_none()
            && self.directory_draft.is_none()
            && self.file_menu.is_none()
            && self.tab_menu.is_none()
            && self.tab_rename.is_none()
            && self.close_prompt.is_none()
            && !self.file_modal()
            && self.pane_chooser.is_none()
            && self.remote_editor.is_none()
            && self.management.is_none()
            && self.trust.is_empty()
    }

    pub(crate) fn can_open_dialog(&self) -> bool {
        #[cfg(windows)]
        if self.update_dialog.is_some() {
            return false;
        }
        self.workspace_available()
            && self.tree_menu.is_none()
            && self.terminal_menu.is_none()
            && self.terminal_send_dialog.is_none()
    }

    pub fn tree_index(&self, target: TreeTarget) -> Option<TreeIndex> {
        match target {
            TreeTarget::Group(id) => self
                .groups
                .iter()
                .position(|group| group.id == id)
                .map(TreeIndex::Group),
            TreeTarget::Connection(id) => self
                .profiles
                .iter()
                .position(|session| session.connection.id == id)
                .map(TreeIndex::Connection),
        }
    }

    pub(super) fn group_name_available(
        &self,
        name: &str,
        parent: Option<usize>,
        except: Option<usize>,
    ) -> bool {
        !self
            .groups
            .iter()
            .enumerate()
            .any(|(id, group)| Some(id) != except && group.parent == parent && group.name == name)
    }

    pub fn open_move(&mut self, target: TreeTarget) {
        let Some(index) = self.tree_index(target) else {
            return;
        };
        let mut choices = self.group_choices();
        let name = match index {
            TreeIndex::Group(id) => {
                let name = choices[id].label().to_owned();
                let old_parent = self.groups[id].parent;
                let subtree = self.group_tree().subtree(id);
                choices.retain(|choice| {
                    choice
                        .id()
                        .is_some_and(|group| !subtree[group] && Some(group) != old_parent)
                });
                name
            }
            TreeIndex::Connection(id) => {
                let profile = &self.profiles[id];
                choices.retain(|choice| choice.id() != profile.group);
                profile.connection.name.clone()
            }
        };
        self.management = Some(Management::Move(MoveDraft {
            target,
            name,
            picker: GroupPicker::new(choices),
            destination: None,
            error: None,
        }));
    }

    pub fn open_delete(&mut self, target: TreeTarget) {
        let Some(index) = self.tree_index(target) else {
            return;
        };
        let name = match index {
            TreeIndex::Group(id) => self.group_choices()[id].label().to_owned(),
            TreeIndex::Connection(id) => {
                let connection = &self.profiles[id].connection;
                format!("{} ({})", connection.name, connection.address())
            }
        };
        let removal = self.removal(index);
        let connections = removal.profiles.iter().filter(|&&removed| removed).count();
        let closing = self.removed_sessions(&removal);
        let mut warnings = self.session_warnings(&closing);
        let tunnels: usize = self
            .profiles
            .iter()
            .zip(&removal.profiles)
            .filter(|(_, removed)| **removed)
            .map(|(profile, _)| {
                profile.connection.tunnels.len() + profile.connection.invalid_tunnels.len()
            })
            .sum();
        if tunnels == 1 {
            warnings.push(tr("This also stops and deletes the saved SSH tunnel.").into());
        } else if tunnels > 1 {
            warnings.push(tr_format!(
                "This also stops and deletes {tunnels} SSH tunnels.",
                "同时会停止并删除 {tunnels} 个 SSH 隧道。"
            ));
        }
        self.management = Some(Management::Delete(DeleteDraft {
            target,
            name,
            connections,
            warnings,
            error: None,
        }));
    }

    pub fn set_move_destination(&mut self, destination: GroupChoice) {
        if let Some(Management::Move(draft)) = &mut self.management
            && draft.picker.choices.contains(&destination)
        {
            draft.destination = Some(destination);
            draft.error = None;
        }
    }

    pub fn toggle_group_picker_branch(&mut self, id: usize) {
        if id >= self.groups.len() {
            return;
        }
        let picker = if let Some(Management::Move(draft)) = &mut self.management {
            &mut draft.picker
        } else if let Some(draft) = self
            .group_draft
            .as_mut()
            .filter(|draft| draft.target.is_none())
        {
            &mut draft.parent_picker
        } else if let Some(draft) = self.editor.as_mut().filter(|draft| draft.group_picker_open) {
            &mut draft.group_picker
        } else {
            return;
        };
        if !picker.collapsed.remove(&id) {
            picker.collapsed.insert(id);
        }
    }

    pub fn apply_management(&mut self) -> bool {
        let result = match &self.management {
            Some(Management::Move(draft)) => {
                let Some(destination) = &draft.destination else {
                    return false;
                };
                self.move_entry(draft.target, destination.id())
            }
            Some(Management::Delete(draft)) => self.delete_entry(draft.target),
            None => return false,
        };
        if let Err(error) = result {
            match &mut self.management {
                Some(Management::Move(draft)) => draft.error = Some(error),
                Some(Management::Delete(draft)) => draft.error = Some(error),
                None => {}
            }
            return false;
        }
        self.management = None;
        self.terminal_focused = self.active.is_some();
        true
    }

    fn move_entry(&mut self, target: TreeTarget, destination: Option<usize>) -> Result<(), String> {
        let index = self
            .tree_index(target)
            .ok_or(tr("The selected item no longer exists"))?;
        let current = match index {
            TreeIndex::Group(group) => self.groups[group].parent,
            TreeIndex::Connection(connection) => self.profiles[connection].group,
        };
        if destination == current {
            return Ok(());
        }
        let destination_id = destination
            .map(|group| {
                self.groups
                    .get(group)
                    .map(|group| group.id)
                    .ok_or(tr("The destination no longer exists"))
            })
            .transpose()?;
        let mut config = self.profile_config();
        match index {
            TreeIndex::Group(group) => {
                let mut ancestor = destination;
                while let Some(parent) = ancestor {
                    if group == parent {
                        return Err(tr(
                            "A group cannot be moved into itself or one of its subgroups",
                        )
                        .into());
                    }
                    ancestor = self.groups[parent].parent;
                }
                if !self.group_name_available(&self.groups[group].name, destination, Some(group)) {
                    return Err(
                        tr("A group with this name already exists at the destination").into(),
                    );
                }
                config.groups[group].parent_id = destination_id;
                self.write_config(config)?;
                self.groups[group].parent = destination;
            }
            TreeIndex::Connection(connection) => {
                config.connections[connection].group_id = destination_id;
                self.write_config(config)?;
                self.profiles[connection].connection.group_id = destination_id;
                self.profiles[connection].group = destination;
            }
        }
        if let Some(group) = destination {
            self.expand_group_path(group);
        }
        Ok(())
    }

    fn removal(&self, index: TreeIndex) -> Removal {
        match index {
            TreeIndex::Group(group) => {
                let groups = self.group_tree().subtree(group);
                let profiles = self
                    .profiles
                    .iter()
                    .map(|profile| profile.group.is_some_and(|id| groups[id]))
                    .collect();
                Removal { groups, profiles }
            }
            TreeIndex::Connection(connection) => {
                let mut profiles = vec![false; self.profiles.len()];
                profiles[connection] = true;
                Removal {
                    groups: vec![false; self.groups.len()],
                    profiles,
                }
            }
        }
    }

    fn removed_sessions(&self, removal: &Removal) -> Vec<usize> {
        self.sessions
            .keys()
            .copied()
            .filter(|id| {
                self.sessions[id]
                    .ssh_profile()
                    .is_some_and(|profile| removal.profiles[profile])
            })
            .collect()
    }

    fn delete_entry(&mut self, target: TreeTarget) -> Result<(), String> {
        let index = self
            .tree_index(target)
            .ok_or(tr("The selected item no longer exists"))?;
        let removal = self.removal(index);
        let group_indices = remaining_indices(&removal.groups);
        let profile_indices = remaining_indices(&removal.profiles);
        let mut config = self.profile_config();
        retain_unmarked(&mut config.groups, &removal.groups);
        retain_unmarked(&mut config.connections, &removal.profiles);

        let still_used: HashSet<_> = config
            .connections
            .iter()
            .filter_map(|connection| connection.credential_id)
            .collect();
        let obsolete_credentials: HashSet<_> = self
            .profiles
            .iter()
            .zip(&removal.profiles)
            .filter(|(_, removed)| **removed)
            .filter_map(|(session, _)| session.connection.credential_id)
            .filter(|id| !still_used.contains(id))
            .collect();
        let removed_profiles: Vec<_> = self
            .profiles
            .iter()
            .zip(&removal.profiles)
            .filter_map(|(profile, &removed)| removed.then_some(profile.connection.id))
            .collect();

        self.write_config(config)?;
        for (profile, &removed) in self.profiles.iter().zip(&removal.profiles) {
            if removed {
                self.tunnels.remove_connection(&profile.connection);
            }
        }
        self.sync_tunnel_stats();
        self.close_sessions(self.removed_sessions(&removal));

        retain_unmarked(&mut self.groups, &removal.groups);
        self.selected_group = self
            .selected_group
            .filter(|id| self.groups.iter().any(|group| group.id == *id));
        for group in &mut self.groups {
            group.parent = group.parent.and_then(|id| group_indices[id]);
        }
        retain_unmarked(&mut self.profiles, &removal.profiles);
        for profile in &mut self.profiles {
            profile.group = profile
                .group
                .map(|id| group_indices[id].expect("surviving connection has a surviving group"));
        }
        for session in self.sessions.values_mut() {
            if let Some(profile) = session.ssh_profile() {
                session.target = super::SessionTarget::Ssh(
                    profile_indices[profile].expect("surviving tab has a surviving connection"),
                );
            }
        }
        for id in obsolete_credentials {
            let _ = credentials::delete(id);
        }
        if !removed_profiles.is_empty()
            && let Some(history) = self.command_history_store()
        {
            self.command_history_cleanup_error = history
                .remove_profiles(removed_profiles)
                .err()
                .map(|error| {
                    tr_format!(
                        "Could not remove command history for deleted connections. {error}",
                        "无法清除已删除连接的命令历史。{error}"
                    )
                });
        }
        Ok(())
    }
}

struct Removal {
    groups: Vec<bool>,
    profiles: Vec<bool>,
}

fn remaining_indices(removed: &[bool]) -> Vec<Option<usize>> {
    let mut next = 0;
    removed
        .iter()
        .map(|&removed| {
            (!removed).then(|| {
                let index = next;
                next += 1;
                index
            })
        })
        .collect()
}

fn retain_unmarked<T>(items: &mut Vec<T>, removed: &[bool]) {
    let mut marked = removed.iter();
    items.retain(|_| !*marked.next().expect("each item has a removal flag"));
}
