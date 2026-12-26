use iced::{Task, widget::operation};
use serde::{Deserialize, Serialize};
#[cfg(windows)]
use std::collections::{HashMap, HashSet};
#[cfg(windows)]
use uuid::Uuid;

use super::{Action, Detail, SettingsTask, Workspace};
use crate::Message;
use crate::i18n::{tr, tr_format};
use crate::ssh::{self, KnownHost};
use crate::storage;

pub(crate) const FILE: &str = "security.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Confirmations {
    pub running_command: bool,
    pub transfers: bool,
    pub unsaved_file: bool,
}

impl Default for Confirmations {
    fn default() -> Self {
        Self {
            running_command: true,
            transfers: true,
            unsaved_file: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Hosts,
    #[cfg(windows)]
    Credentials,
}

impl Kind {
    pub fn title(self) -> &'static str {
        match self {
            Self::Hosts => tr("Trusted SSH host fingerprints"),
            #[cfg(windows)]
            Self::Credentials => tr("Saved SSH credentials"),
        }
    }
}

enum Target {
    Host(KnownHost),
    #[cfg(windows)]
    Credential(Uuid),
}

pub(crate) struct Entry {
    pub title: String,
    pub detail: String,
    pub selected: bool,
    target: Target,
}

pub(crate) struct Manager {
    pub kind: Kind,
    pub query: String,
    pub entries: Vec<Entry>,
}

impl Manager {
    fn new(kind: Kind, mut entries: Vec<Entry>) -> Self {
        entries.sort_by_cached_key(|entry| entry.title.to_lowercase());
        Self {
            kind,
            query: String::new(),
            entries,
        }
    }

    pub fn visible(&self) -> impl Iterator<Item = (usize, &Entry)> {
        let query = self.query.trim().to_lowercase();
        self.entries.iter().enumerate().filter(move |(_, entry)| {
            query.is_empty()
                || entry.title.to_lowercase().contains(&query)
                || entry.detail.to_lowercase().contains(&query)
        })
    }

    pub fn selected(&self) -> usize {
        self.entries.iter().filter(|entry| entry.selected).count()
    }

    pub(super) fn selected_hosts(&self) -> impl Iterator<Item = &KnownHost> {
        self.entries.iter().filter_map(|entry| match &entry.target {
            Target::Host(host) if entry.selected => Some(host),
            _ => None,
        })
    }

    #[cfg(windows)]
    fn selected_credentials(&self) -> HashSet<Uuid> {
        self.entries
            .iter()
            .filter_map(|entry| match &entry.target {
                Target::Credential(id) if entry.selected => Some(*id),
                _ => None,
            })
            .collect()
    }

    pub(super) fn hosts(hosts: Vec<KnownHost>) -> Self {
        Self::new(
            Kind::Hosts,
            hosts
                .into_iter()
                .map(|host| Entry {
                    title: host.host.clone(),
                    detail: host.fingerprint.clone(),
                    selected: false,
                    target: Target::Host(host),
                })
                .collect(),
        )
    }

    #[cfg(windows)]
    fn credentials(profiles: &[crate::model::Profile]) -> Self {
        // A credential may be shared. Show all affected connections together,
        // without reading a password or a private key from disk.
        let mut entries = HashMap::new();
        for profile in profiles {
            let connection = &profile.connection;
            if let Some(id) = connection.credential_id {
                let auth = match connection.auth {
                    storage::Auth::Password => tr("Password"),
                    storage::Auth::PrivateKey { .. } => tr("Private key passphrase"),
                };
                let entry = entries.entry(id).or_insert_with(|| Entry {
                    title: String::new(),
                    detail: String::new(),
                    selected: false,
                    target: Target::Credential(id),
                });
                if !entry.detail.is_empty() {
                    entry.detail.push('\n');
                    entry.title.push_str(", ");
                }
                entry.title.push_str(&connection.name);
                entry
                    .detail
                    .push_str(&format!("{}  ·  {auth}", connection.address()));
            }
        }
        Self::new(Kind::Credentials, entries.into_values().collect())
    }
}

impl Workspace {
    pub(super) fn open_security_manager(&mut self, kind: Kind) -> Task<Message> {
        let Some(dialog) = &mut self.settings_dialog else {
            return Task::none();
        };
        dialog.error = None;
        match kind {
            Kind::Hosts => self.load_hosts(Vec::new()),
            #[cfg(windows)]
            Kind::Credentials => {
                if self.store.is_none() {
                    dialog.error = Some(tr("Configuration is unavailable").into());
                    return Task::none();
                }
                let manager = Manager::credentials(&self.profiles);
                dialog.detail = Some(Detail::Manager(manager));
                operation::focus(super::SEARCH)
            }
        }
    }

    fn load_hosts(&mut self, remove: Vec<KnownHost>) -> Task<Message> {
        let Some(dialog) = &mut self.settings_dialog else {
            return Task::none();
        };
        dialog.settings_task = Some(SettingsTask::Hosts);
        Task::perform(
            async move {
                ssh::manage_known_hosts(&storage::config_dir()?, &remove).map_err(|error| {
                    tr_format!(
                        "Could not update the trusted hosts list: {error}",
                        "无法更新已信任的主机列表：{error}"
                    )
                })
            },
            |result| Message::Settings(Action::HostsLoaded(result)),
        )
    }

    pub(super) fn remove_selected(&mut self) -> Task<Message> {
        let Some(dialog) = &mut self.settings_dialog else {
            return Task::none();
        };
        dialog.settings_task = None;
        let Some(Detail::Manager(manager)) = &mut dialog.detail else {
            return Task::none();
        };
        match manager.kind {
            Kind::Hosts => {
                let hosts = manager.selected_hosts().cloned().collect();
                self.load_hosts(hosts)
            }
            #[cfg(windows)]
            Kind::Credentials => {
                let Some(mut store) = self.store.clone() else {
                    dialog.error = Some(tr("Configuration is unavailable").into());
                    return Task::none();
                };
                let ids = manager.selected_credentials();
                dialog.settings_task = Some(SettingsTask::Credentials);
                Task::perform(
                    async move {
                        store.forget_credentials(&ids)?;
                        Ok(store)
                    },
                    |result| Message::Settings(Action::CredentialsRemoved(result)),
                )
            }
        }
    }

    #[cfg(windows)]
    pub(super) fn finish_credential_removal(&mut self, result: Result<storage::Store, String>) {
        let Some(dialog) = &mut self.settings_dialog else {
            return;
        };
        dialog.settings_task = None;
        let Some(Detail::Manager(manager)) = &mut dialog.detail else {
            return;
        };
        let ids = manager.selected_credentials();
        for profile in &mut self.profiles {
            if profile
                .connection
                .credential_id
                .is_some_and(|id| ids.contains(&id))
            {
                profile.secret = Default::default();
                if result.is_ok() {
                    profile.connection.credential_id = None;
                }
            }
        }
        match result {
            Ok(store) => {
                self.store = Some(store);
                manager.entries.retain(|entry| !entry.selected);
            }
            Err(error) => {
                dialog.error = Some(tr_format!(
                    "Removal incomplete. Some credentials may already be cleared. {error}",
                    "清除未完成，部分凭据可能已被清除。{error}"
                ));
            }
        }
    }
}
