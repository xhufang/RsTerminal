use std::collections::HashMap;

use iced::Task;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::tabs::WorkspaceTab;
use super::{PaneLayout, Session, SessionStatus, SessionTarget, TabGroup, Workspace};
use crate::i18n::tr;
use crate::{Message, storage};

pub(super) const FILE: &str = "workspace.json";

#[derive(Serialize, Deserialize)]
struct Snapshot {
    layout: PaneLayout,
    groups: Vec<SavedGroup>,
    active_group: usize,
    zoomed: bool,
}

#[derive(Serialize, Deserialize)]
struct SavedGroup {
    id: usize,
    selected: Option<usize>,
    tabs: Vec<SavedTab>,
}

#[derive(Serialize, Deserialize)]
struct SavedTab {
    target: SavedTarget,
    name: Option<String>,
    pinned: bool,
}

// Persist only the connection identity. Credentials, commands and output stay out of the snapshot.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SavedTarget {
    Ssh(Uuid),
    #[cfg(windows)]
    Local(crate::local::Shell),
}

impl Snapshot {
    // Validate the entire split tree before starting any sessions. Each group must occur once.
    fn normalize(&mut self) -> bool {
        fn remap(layout: &mut PaneLayout, ids: &mut HashMap<usize, usize>) -> bool {
            match layout {
                PaneLayout::Leaf(id) => {
                    let Some(index) = ids.remove(id) else {
                        return false;
                    };
                    *id = index;
                    true
                }
                PaneLayout::Split {
                    ratio, children, ..
                } => *ratio > 0.0 && *ratio < 1.0 && children.iter_mut().all(|c| remap(c, ids)),
            }
        }

        let mut ids = HashMap::with_capacity(self.groups.len());
        for (index, group) in self.groups.iter().enumerate() {
            if ids.insert(group.id, index).is_some() {
                return false;
            }
        }
        let Some(&active) = ids.get(&self.active_group) else {
            return false;
        };
        self.active_group = active;
        remap(&mut self.layout, &mut ids) && ids.is_empty()
    }
}

impl Workspace {
    pub(super) fn save_workspace(&self) -> Result<(), String> {
        if !self.general_settings.restore_workspace || self.store.is_none() {
            return Ok(());
        }
        let groups = self
            .tab_groups
            .iter()
            .map(|group| SavedGroup {
                id: group.id,
                selected: group
                    .tabs
                    .iter()
                    .position(|tab| Some(tab.id) == group.selected),
                tabs: group
                    .tabs
                    .iter()
                    .map(|tab| SavedTab {
                        target: match self.sessions[&tab.id].target {
                            SessionTarget::Ssh(index) => {
                                SavedTarget::Ssh(self.profiles[index].connection.id)
                            }
                            #[cfg(windows)]
                            SessionTarget::Local(shell) => SavedTarget::Local(shell),
                        },
                        name: tab.name.clone(),
                        pinned: tab.pinned,
                    })
                    .collect(),
            })
            .collect();
        self.preferences.save(
            FILE,
            &Snapshot {
                layout: self.group_layout.clone(),
                groups,
                active_group: self.active_group,
                zoomed: self.group_zoomed,
            },
        )
    }

    pub(crate) fn restore_workspace(&mut self) -> Task<Message> {
        if !self.general_settings.restore_workspace || self.store.is_none() {
            return Task::none();
        }
        let Some(snapshot) = self.preferences.load_with(FILE, |bytes| {
            let mut snapshot: Snapshot = storage::decode_json(bytes)?;
            if !snapshot.normalize() {
                return Err(tr("Invalid workspace layout.").into());
            }
            Ok(snapshot)
        }) else {
            return Task::none();
        };
        let profiles: HashMap<_, _> = self
            .profiles
            .iter()
            .enumerate()
            .map(|(index, profile)| (profile.connection.id, index))
            .collect();
        let mut groups = Vec::with_capacity(snapshot.groups.len());
        let mut auto_start = Vec::new();
        for (index, saved) in snapshot.groups.into_iter().enumerate() {
            let mut group = TabGroup::new(index);
            for (position, tab) in saved.tabs.into_iter().enumerate() {
                let target = match tab.target {
                    SavedTarget::Ssh(uuid) => {
                        let Some(&profile) = profiles.get(&uuid) else {
                            continue;
                        };
                        SessionTarget::Ssh(profile)
                    }
                    #[cfg(windows)]
                    SavedTarget::Local(shell) => SessionTarget::Local(shell),
                };
                let id = self.next_session_id;
                self.next_session_id += 1;
                let mut session = Session::new(target);
                if target.requires_manual_start() {
                    session.status = SessionStatus::Offline(
                        "Reconnect to start this administrator terminal.".into(),
                    );
                } else {
                    auto_start.push(id);
                }
                self.sessions.insert(id, session);
                if saved.selected == Some(position) {
                    group.selected = Some(id);
                }
                group.tabs.push(WorkspaceTab {
                    id,
                    name: tab.name,
                    pinned: tab.pinned,
                });
            }
            // Keep the pinned prefix invariant even if the file was edited outside the app.
            group.tabs.sort_by_key(|tab| !tab.pinned);
            group.selected = group
                .selected
                .or_else(|| group.tabs.first().map(|tab| tab.id));
            groups.push(group);
        }
        self.next_group_id = groups.len();
        self.group_layout = snapshot.layout;
        self.group_zoomed = snapshot.zoomed && groups.len() > 1;
        self.active_group = snapshot.active_group;
        self.tab_groups = groups;
        self.activate(self.current_group().selected);
        for id in auto_start {
            self.start_session(id);
        }
        self.focus_selected_tab()
    }
}
