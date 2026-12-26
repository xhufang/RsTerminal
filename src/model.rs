mod closing;
mod command_history;
mod file_menu;
mod files;
mod panes;
mod remote_editor;
mod search;
pub(crate) mod settings;
mod tabs;
mod terminal_input;
mod terminal_search;
pub(crate) mod transfers;
mod tree;
pub(crate) mod tunnels;
mod workspace;

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use iced::Task;
use iced::keyboard::key::Physical;
use tokio::task::AbortHandle;
use uuid::Uuid;
use zeroize::Zeroize;

use crate::Message;
use crate::i18n::{tr, tr_format};
use crate::ssh::{self, Endpoint};
use crate::storage::{self, Auth, Config, Connection, Store, credentials};
use crate::style::{Appearance, AppearanceSettings};
use crate::terminal::{CommandHistoryStore, HistorySource, Input, Size, Terminal, TerminalMetrics};

pub(crate) use closing::{ClosePrompt, CloseTarget};
#[cfg(windows)]
pub(crate) use command_history::CommandHistoryLocation;
pub(crate) use command_history::{CommandHistoryAction, HistoryBrowser};
pub(crate) use file_menu::{FileCommand, FileForm, FileMenu, FileMenuAction};
use files::{Browser, FilePanelHeight};
pub(crate) use files::{DirectoryDraft, FileAction, FileColumns, FileSelection};
pub(crate) use panes::{Divider, Edge, PaneAction, PaneLayout, PaneMenu, Regions, TAB_HEIGHT};
pub(crate) use remote_editor::{EditorConfirmation, RemoteEditor, RemoteEditorAction};
pub(crate) use search::{SearchAction, SearchChange, SearchInput, SearchNavigation};
pub(crate) use tabs::{TabAction, TabGroup, TabMenu, TabRename};
use terminal_input::{PressedTerminalKey, TerminalContinuation};
pub(crate) use terminal_input::{
    TerminalCompletion, TerminalContinuationAction, TerminalMenu, TerminalMenuAction,
    TerminalSendAction, TerminalSendDialog, TerminalZoomAction, TerminalZoomPanel,
};
pub(crate) use terminal_search::TerminalSearch;
use tree::GroupTree;
pub(crate) use tree::{
    DeleteDraft, Management, MoveDraft, TreeAction, TreeIndex, TreeMenu, TreeTarget,
};

const DEFAULT_SIDEBAR_WIDTH: f32 = 314.0;
const MIN_SIDEBAR_WIDTH: f32 = 240.0;
const MIN_WIDTH_BESIDE_SIDEBAR: f32 = 368.0;

pub(crate) struct Group {
    pub id: Uuid,
    pub name: String,
    pub parent: Option<usize>,
    pub expanded: bool,
}

impl Group {
    fn new(name: &str, parent: Option<usize>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            parent,
            expanded: true,
        }
    }

    #[cfg(windows)]
    pub fn local_index(groups: &[Self]) -> Option<usize> {
        groups
            .iter()
            .position(|group| group.parent.is_none() && group.name.eq_ignore_ascii_case("local"))
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Password(pub String);

impl fmt::Debug for Password {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[redacted]")
    }
}

impl Drop for Password {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

pub(crate) struct Profile {
    pub connection: Connection,
    pub group: Option<usize>,
    secret: Password,
}

impl Profile {
    fn endpoint(&self) -> Result<Endpoint, String> {
        self.session_endpoint()?
            .ok_or_else(|| tr("Enter the SSH password in Edit connection.").into())
    }

    fn session_endpoint(&self) -> Result<Option<Endpoint>, String> {
        let connection = &self.connection;
        let secret = self.secret()?;
        if connection.auth.needs_secret() && secret.0.is_empty() {
            return Ok(None);
        }
        Ok(Some(Endpoint {
            host: connection.host.clone(),
            port: connection.port,
            user: connection.user.clone(),
            auth: connection.auth.clone(),
            secret,
        }))
    }

    fn secret(&self) -> Result<Password, String> {
        if !self.secret.0.is_empty() {
            return Ok(self.secret.clone());
        }
        match self.connection.credential_id {
            Some(id) => credentials::read(id)
                .map(|secret| Password(secret.unwrap_or_default()))
                .map_err(|error| {
                    tr_format!(
                        "Could not read SSH credentials: {error}",
                        "无法读取 SSH 凭据：{error}"
                    )
                }),
            None => Ok(Password::default()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionTarget {
    Ssh(usize),
    #[cfg(windows)]
    Local(crate::local::Shell),
}

impl SessionTarget {
    fn requires_manual_start(self) -> bool {
        match self {
            Self::Ssh(_) => false,
            #[cfg(windows)]
            Self::Local(shell) => shell.is_admin(),
        }
    }
}

pub(crate) struct Session {
    size: Size,
    pub target: SessionTarget,
    pub screen: Option<Arc<Terminal>>,
    pub search: Option<TerminalSearch>,
    pub search_case_sensitive: bool,
    pub tab: Option<ssh::Tab>,
    #[cfg(windows)]
    local_tab: Option<crate::local::Tab>,
    pub status: SessionStatus,
    reconnect: Option<Reconnect>,
    separate_output: bool,
    previous_directory: Option<String>,
    pub input_error: Option<&'static str>,
    pub continuation: Option<TerminalContinuation>,
    paste_lines: VecDeque<String>,
    paste_cmd_continuation: bool,
    #[cfg(windows)]
    local_multiline: HashSet<crate::terminal::WindowsShell>,
    pub files: Browser,
}

struct Reconnect {
    attempt: usize,
    token: Uuid,
    // Dropping the sender cancels the timer. None means the attempt is in flight.
    timer: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Session {
    fn new(target: SessionTarget) -> Self {
        Self {
            size: Size::default(),
            target,
            screen: None,
            search: None,
            search_case_sensitive: false,
            tab: None,
            #[cfg(windows)]
            local_tab: None,
            status: SessionStatus::Offline("Disconnected".into()),
            reconnect: None,
            separate_output: false,
            previous_directory: None,
            input_error: None,
            continuation: None,
            paste_lines: VecDeque::new(),
            paste_cmd_continuation: false,
            #[cfg(windows)]
            local_multiline: HashSet::new(),
            files: Browser::default(),
        }
    }

    pub fn is_connected(&self) -> bool {
        matches!(self.status, SessionStatus::Connected)
    }

    pub fn can_retry(&self) -> bool {
        self.terminal_id().is_none()
            && matches!(
                self.status,
                SessionStatus::Offline(_) | SessionStatus::Failed(_)
            )
    }

    pub fn can_reconnect(&self) -> bool {
        (self.ssh_profile().is_some() || self.target.requires_manual_start()) && self.can_retry()
    }

    pub fn reconnect_attempt(&self) -> Option<usize> {
        self.reconnect.as_ref().map(|retry| retry.attempt)
    }

    fn restore_directory(&mut self) {
        let (Some(path), Some(tab)) = (&self.previous_directory, &self.tab) else {
            return;
        };
        if !self.is_connected() {
            return;
        }
        // The SSH shell acknowledgement and the login prompt can arrive in
        // either order. Do not treat this as a manual SFTP navigation.
        match tab.send(Input::RestoreDirectory(path), |_| {}) {
            Ok(false) => return,
            Ok(true) => {}
            Err(error) => self.input_error = Some(error),
        }
        self.previous_directory = None;
    }

    fn disconnect(&mut self, status: SessionStatus) {
        self.mark_activity();
        self.reconnect = None;
        if self.is_connected() && self.tab.is_some() {
            self.separate_output = true;
            if let Some(path) = self.screen.as_ref().and_then(|s| s.shell_state().directory) {
                self.previous_directory = std::str::from_utf8(&path)
                    .ok()
                    .filter(|path| !path.chars().any(char::is_control))
                    .map(str::to_owned);
            }
        }
        self.tab = None;
        #[cfg(windows)]
        {
            self.local_tab = None;
            self.local_multiline.clear();
        }
        self.clear_terminal_continuation();
        self.cancel_terminal_paste();
        self.clear_terminal_undo();
        self.input_error = None;
        self.files.disconnect();
        self.status = status;
    }

    fn mark_activity(&self) {
        if let Some(screen) = &self.screen {
            screen.mark_activity();
        }
    }

    pub fn ssh_profile(&self) -> Option<usize> {
        match self.target {
            SessionTarget::Ssh(profile) => Some(profile),
            #[cfg(windows)]
            SessionTarget::Local(_) => None,
        }
    }

    pub fn terminal_id(&self) -> Option<Uuid> {
        #[cfg(windows)]
        if let Some(tab) = &self.local_tab {
            return Some(tab.id);
        }
        self.tab.as_ref().map(|tab| tab.id)
    }

    pub fn send_terminal(&mut self, input: Input<'_>) -> Result<bool, &'static str> {
        Self::send_to_terminal(
            self.tab.as_ref(),
            #[cfg(windows)]
            self.local_tab.as_ref(),
            &mut self.files,
            input,
        )
    }

    fn send_to_terminal(
        tab: Option<&ssh::Tab>,
        #[cfg(windows)] local_tab: Option<&crate::local::Tab>,
        files: &mut Browser,
        input: Input<'_>,
    ) -> Result<bool, &'static str> {
        #[cfg(windows)]
        if let Some(tab) = local_tab {
            return tab.send(input);
        }
        let tab = tab.ok_or("Terminal closed")?;
        tab.send(input, |directory| files.resume_following(tab, directory))
    }

    fn resize_terminal(&self, size: Size) {
        #[cfg(windows)]
        if let Some(tab) = &self.local_tab {
            tab.resize(size);
        }
        if let Some(tab) = &self.tab {
            tab.resize(size);
        }
    }
}

pub(crate) enum SessionStatus {
    Offline(String),
    Failed(String),
    Connecting,
    Connected,
}

impl SessionStatus {
    pub fn message(&self) -> &str {
        match self {
            Self::Offline(reason) => tr(reason),
            Self::Failed(error) => error,
            Self::Connecting => tr("Connecting"),
            Self::Connected => tr("Connected"),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Field {
    Name,
    Host,
    User,
    Port,
    KeyPath,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuthChoice {
    Password,
    PrivateKey,
}

impl fmt::Display for AuthChoice {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Password => tr("Password"),
            Self::PrivateKey => tr("Private key"),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GroupChoice {
    TopLevel,
    Existing { id: usize, label: String },
    Named(String),
}

impl GroupChoice {
    pub fn id(&self) -> Option<usize> {
        match self {
            Self::Existing { id, .. } => Some(*id),
            _ => None,
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::TopLevel => tr("Top level"),
            Self::Existing { label, .. } | Self::Named(label) => label,
        }
    }
}

pub(crate) struct GroupPicker {
    pub choices: Vec<GroupChoice>,
    pub collapsed: HashSet<usize>,
}

impl GroupPicker {
    fn new(mut choices: Vec<GroupChoice>) -> Self {
        choices.insert(0, GroupChoice::TopLevel);
        Self {
            choices,
            collapsed: HashSet::new(),
        }
    }
}

pub(crate) struct GroupDraft {
    pub target: Option<usize>,
    pub name: String,
    pub parent: GroupChoice,
    pub parent_picker: GroupPicker,
    pub error: Option<String>,
}

pub(crate) struct ConnectionDraft {
    pub target: Option<usize>,
    pub name: String,
    pub host: String,
    pub user: String,
    pub port: String,
    pub key_path: String,
    pub auth: AuthChoice,
    pub password: Password,
    pub remember: bool,
    pub group: GroupChoice,
    pub group_picker: GroupPicker,
    pub group_picker_open: bool,
    pub error: Option<String>,
    pub test_result: Option<Result<(), String>>,
    original: Option<Connection>,
    pub has_cached_secret: bool,
}

impl ConnectionDraft {
    pub fn changes_tunnel_account(&self) -> bool {
        self.original.as_ref().is_some_and(|old| {
            !old.tunnels.is_empty()
                && self.endpoint().is_some_and(|new| {
                    !old.host.eq_ignore_ascii_case(&new.host)
                        || old.port != new.port
                        || old.user != new.user
                })
        })
    }

    pub fn change(&mut self, field: Field, value: String) {
        let input = match field {
            Field::Name => &mut self.name,
            Field::Host => &mut self.host,
            Field::User => &mut self.user,
            Field::Port => &mut self.port,
            Field::KeyPath => &mut self.key_path,
        };
        *input = value;
        self.error = None;
    }

    pub fn port_number(&self) -> Option<u16> {
        self.port.trim().parse().ok().filter(|&port| port != 0)
    }

    fn endpoint(&self) -> Option<Endpoint> {
        let host = self.host.trim();
        let host = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(host);
        let user = self.user.trim();
        let port = self.port_number()?;
        if !valid_host(host) || user.is_empty() {
            return None;
        }
        let auth = match self.auth {
            AuthChoice::Password => Auth::Password,
            AuthChoice::PrivateKey if self.key_path.trim().is_empty() => return None,
            AuthChoice::PrivateKey => Auth::PrivateKey {
                path: PathBuf::from(self.key_path.trim()),
            },
        };
        Some(Endpoint {
            host: host.to_ascii_lowercase(),
            port,
            user: user.into(),
            auth,
            secret: self.password.clone(),
        })
    }

    fn matches_original(&self, endpoint: &Endpoint) -> bool {
        self.original.as_ref().is_some_and(|original| {
            original.host == endpoint.host
                && original.port == endpoint.port
                && original.user == endpoint.user
                && original.auth == endpoint.auth
        })
    }

    pub fn can_submit(&self) -> bool {
        self.endpoint().is_some_and(|endpoint| {
            !endpoint.auth.needs_secret()
                || !endpoint.secret.0.is_empty()
                || (self.has_cached_secret && self.matches_original(&endpoint))
        })
    }
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '.' | '-' | '_' | ':' | '%'))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ConnectionFilter {
    #[default]
    All,
    Connected,
    Disconnected,
}

impl ConnectionFilter {
    pub fn matches(self, connected: bool) -> bool {
        match self {
            Self::All => true,
            Self::Connected => connected,
            Self::Disconnected => !connected,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum WindowState {
    #[default]
    Windowed,
    Maximized,
    Fullscreen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SidebarGroup {
    Saved(Uuid),
    #[cfg(windows)]
    Local,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SidebarGroupHover {
    pub group: SidebarGroup,
    pub anchor: iced::Rectangle,
}

pub(crate) struct Workspace {
    pub groups: Vec<Group>,
    pub profiles: Vec<Profile>,
    pub sessions: HashMap<usize, Session>,
    pub tab_groups: Vec<TabGroup>,
    pub group_layout: PaneLayout,
    pub active_group: usize,
    pub group_zoomed: bool,
    empty_group_opened: Option<(usize, iced::time::Instant)>,
    pub pane_bounds: iced::Rectangle,
    pub pane_chooser: Option<PaneMenu>,
    pub drag_tab: Option<usize>,
    next_group_id: usize,
    pub active: Option<usize>,
    pub editor: Option<ConnectionDraft>,
    pub group_draft: Option<GroupDraft>,
    pub tree_menu: Option<TreeMenu>,
    pub tab_menu: Option<TabMenu>,
    pub tab_rename: Option<TabRename>,
    pub close_prompt: Option<ClosePrompt>,
    pub management: Option<Management>,
    pub tree_click: iced::Point,
    pub selected_group: Option<Uuid>,
    pub connection_query: String,
    pub connection_filter: ConnectionFilter,
    pub filter_menu_open: bool,
    pub connection_tree_offset: f32,
    #[cfg(windows)]
    pub local_group_expanded: bool,
    pub window_state: WindowState,
    #[cfg(windows)]
    pub fullscreen_origin: Option<crate::window_state::FullscreenOrigin>,
    #[cfg(windows)]
    pub window_transition: Option<crate::window_state::WindowTransition>,
    pub appearance: Appearance,
    pub system_appearance: Appearance,
    pub general_settings: settings::GeneralSettings,
    pub confirmations: settings::security::Confirmations,
    pub command_settings: storage::CommandSettings,
    pub ssh_settings: storage::SshSettings,
    pub editor_settings: storage::RemoteEditorSettings,
    pub sftp_settings: storage::SftpSettings,
    pub appearance_settings: AppearanceSettings,
    pub appearance_error: Option<String>,
    pub settings_dialog: Option<settings::Dialog>,
    #[cfg(windows)]
    pub in_tray: bool,
    pub tray_unavailable: bool,
    #[cfg(windows)]
    pub checking_updates: bool,
    #[cfg(windows)]
    pub pending_update: Option<crate::update::Installer>,
    #[cfg(windows)]
    pub update_dialog: Option<crate::update::State>,
    pub window_state_request: u64,
    pub terminal_metrics: TerminalMetrics,
    pub terminal_zoom_panel: Option<TerminalZoomPanel>,
    terminal_zoom_remainder: f32,
    pub terminal_focused: bool,
    pub terminal_completion: Option<TerminalCompletion>,
    pub command_history_cleanup_error: Option<String>,
    pub(super) consumed_enter: Option<Physical>,
    pub terminal_menu: Option<TerminalMenu>,
    pub terminal_send_dialog: Option<TerminalSendDialog>,
    pressed_terminal_keys: HashMap<Physical, PressedTerminalKey>,
    pub sidebar_expanded: bool,
    pub sidebar_group_hover: Option<SidebarGroupHover>,
    preferred_sidebar_width: f32,
    sidebar_width_limit: f32,
    pub files_expanded: bool,
    pub files_height: FilePanelHeight,
    pub file_columns: FileColumns,
    pub file_path_input: Option<String>,
    pub keyboard_modifiers: iced::keyboard::Modifiers,
    pub directory_draft: Option<DirectoryDraft>,
    pub file_menu: Option<FileMenu>,
    pub file_form: Option<FileForm>,
    pub transfers: transfers::TransferManager,
    pub tunnels: tunnels::Manager,
    pub remote_editor: Option<RemoteEditor>,
    #[cfg(windows)]
    pub file_drop: crate::file_drop::DropArea,
    pub storage_error: Option<String>,
    pub preferences: storage::Preferences,
    pub trust: VecDeque<ssh::TrustPrompt>,
    store: Option<Store>,
    command_history: Option<CommandHistoryStore>,
    ssh: Option<ssh::Runtime>,
    events: ssh::Events,
    test: Option<(Uuid, AbortHandle)>,
    next_session_id: usize,
}

impl Workspace {
    pub fn load(events: ssh::Events) -> Self {
        let mut preferences = storage::Preferences::default();
        let appearance_settings = preferences.load_appearance();
        appearance_settings.language.apply();
        let loaded = Store::load().and_then(|(store, config)| {
            let (mut groups, profiles) = load_profiles(config)?;
            let collapsed_groups = preferences
                .load::<HashSet<Uuid>>(storage::COLLAPSED_GROUPS)
                .unwrap_or_default();
            for group in &mut groups {
                group.expanded = !collapsed_groups.contains(&group.id);
            }
            #[cfg(windows)]
            if let Some(index) = Group::local_index(&groups) {
                groups[index].expanded = false;
            }
            Ok((store, groups, profiles))
        });
        let (store, groups, profiles, storage_error) = match loaded {
            Ok((store, groups, profiles)) => (Some(store), groups, profiles, None),
            Err(error) => (None, Vec::new(), Vec::new(), Some(error)),
        };
        let file_panel = preferences.load::<storage::FilePanelState>(storage::FILE_PANEL);
        let sftp_settings = storage::SftpSettings::load(&mut preferences);
        let ssh_settings = storage::SshSettings::load(&mut preferences);
        ssh::set_network_timeout(ssh_settings.timeout_seconds);
        let system_appearance = Appearance::default();
        let sidebar = storage::SidebarState::load(&mut preferences, DEFAULT_SIDEBAR_WIDTH);
        let tunnels = tunnels::Manager::new(&profiles);
        Self {
            groups,
            profiles,
            sessions: HashMap::new(),
            store,
            command_history: None,
            storage_error,
            events,
            tab_groups: vec![TabGroup::new(0)],
            group_layout: PaneLayout::Leaf(0),
            active_group: 0,
            group_zoomed: false,
            empty_group_opened: None,
            active: None,
            editor: None,
            group_draft: None,
            tree_menu: None,
            tab_menu: None,
            tab_rename: None,
            close_prompt: None,
            management: None,
            tree_click: iced::Point::ORIGIN,
            selected_group: None,
            connection_query: String::new(),
            connection_filter: ConnectionFilter::default(),
            filter_menu_open: false,
            connection_tree_offset: 0.0,
            #[cfg(windows)]
            local_group_expanded: false,
            window_state: WindowState::default(),
            #[cfg(windows)]
            fullscreen_origin: None,
            #[cfg(windows)]
            window_transition: None,
            appearance: appearance_settings.theme.resolve(system_appearance),
            terminal_metrics: TerminalMetrics::from(&appearance_settings),
            system_appearance,
            general_settings: settings::GeneralSettings::load(&mut preferences),
            confirmations: preferences
                .load(settings::security::FILE)
                .unwrap_or_default(),
            command_settings: storage::CommandSettings::load(&mut preferences),
            ssh_settings,
            editor_settings: storage::RemoteEditorSettings::load(&mut preferences),
            preferences,
            appearance_settings,
            appearance_error: None,
            settings_dialog: None,
            #[cfg(windows)]
            in_tray: false,
            tray_unavailable: false,
            #[cfg(windows)]
            checking_updates: false,
            #[cfg(windows)]
            pending_update: None,
            #[cfg(windows)]
            update_dialog: None,
            window_state_request: 0,
            terminal_zoom_panel: None,
            terminal_zoom_remainder: 0.0,
            terminal_focused: false,
            terminal_completion: None,
            command_history_cleanup_error: None,
            consumed_enter: None,
            terminal_menu: None,
            terminal_send_dialog: None,
            pressed_terminal_keys: HashMap::new(),
            sidebar_expanded: sidebar.expanded,
            sidebar_group_hover: None,
            preferred_sidebar_width: sidebar.width.max(MIN_SIDEBAR_WIDTH),
            sidebar_width_limit: f32::INFINITY,
            files_expanded: file_panel.as_ref().is_none_or(|panel| panel.expanded),
            files_height: FilePanelHeight::new(file_panel.map(|panel| panel.height)),
            file_columns: FileColumns::default(),
            file_path_input: None,
            keyboard_modifiers: iced::keyboard::Modifiers::empty(),
            directory_draft: None,
            file_menu: None,
            file_form: None,
            transfers: transfers::TransferManager::new(sftp_settings.max_concurrent),
            sftp_settings,
            tunnels,
            remote_editor: None,
            #[cfg(windows)]
            file_drop: crate::file_drop::DropArea::default(),
            next_group_id: 1,
            pane_bounds: iced::Rectangle::default(),
            pane_chooser: None,
            drag_tab: None,
            ssh: None,
            test: None,
            next_session_id: 0,
            trust: VecDeque::new(),
        }
    }

    pub fn save_group_expansion(&self) -> Result<(), String> {
        if self.store.is_some() {
            let collapsed_groups: Vec<_> = self
                .groups
                .iter()
                .filter(|group| !group.expanded)
                .map(|group| group.id)
                .collect();
            self.preferences
                .save(storage::COLLAPSED_GROUPS, &collapsed_groups)?;
        }
        Ok(())
    }

    pub fn close_command_history(&mut self) {
        drop(self.command_history.take());
    }

    fn command_history_store(&mut self) -> Option<&CommandHistoryStore> {
        let store = self.store.as_ref()?;
        Some(self.command_history.get_or_insert_with(|| {
            CommandHistoryStore::for_program(
                store.root(),
                self.events.clone(),
                self.command_settings,
            )
        }))
    }

    pub fn active_profile(&self) -> Option<usize> {
        self.active
            .and_then(|id| self.sessions.get(&id))
            .and_then(Session::ssh_profile)
    }

    fn session_for_target(&self, target: SessionTarget) -> Option<usize> {
        self.active
            .filter(|id| self.sessions[id].target == target)
            .or_else(|| {
                self.current_group()
                    .tabs
                    .iter()
                    .rev()
                    .find(|tab| self.sessions[&tab.id].target == target)
                    .map(|tab| tab.id)
            })
    }

    fn session_for_profile(&self, profile: usize) -> Option<usize> {
        self.session_for_target(SessionTarget::Ssh(profile))
    }

    fn select_target(&mut self, target: SessionTarget) -> bool {
        self.selected_group = None;
        if self.tab_groups.len() > 1 && self.current_group().tabs.is_empty() {
            self.open_session(target, 0);
            self.empty_group_opened = self.active.map(|id| (id, iced::time::Instant::now()));
            return true;
        }
        let Some(id) = self.session_for_target(target) else {
            return false;
        };
        self.activate(Some(id));
        true
    }

    fn open_target(&mut self, target: SessionTarget) {
        self.selected_group = None;
        // The first press of a double click already opened the empty group.
        if let Some((id, at)) = self.empty_group_opened.take()
            && self.active == Some(id)
            && self.sessions[&id].target == target
            && at.elapsed() < std::time::Duration::from_millis(600)
        {
            return;
        }
        self.open_session(target, self.current_group().tabs.len());
    }

    pub fn click_connection(&mut self, profile: usize) -> bool {
        profile < self.profiles.len() && self.select_target(SessionTarget::Ssh(profile))
    }

    pub fn double_click_connection(&mut self, profile: usize) {
        if profile < self.profiles.len() {
            self.open_target(SessionTarget::Ssh(profile));
        }
    }

    #[cfg(windows)]
    pub fn select_local_session(&mut self, shell: crate::local::Shell) -> bool {
        self.select_target(SessionTarget::Local(shell))
    }

    #[cfg(windows)]
    pub fn open_local_session(&mut self, shell: crate::local::Shell) {
        self.open_target(SessionTarget::Local(shell));
    }

    fn open_session(&mut self, target: SessionTarget, index: usize) {
        let id = self.next_session_id;
        self.next_session_id += 1;
        self.sessions.insert(id, Session::new(target));
        self.insert_tab(id, index);
        self.start_session(id);
        self.activate(Some(id));
    }

    pub fn select_tab(&mut self, tab: usize) {
        if let Some(tab) = self.tab(tab) {
            self.activate(Some(tab.id));
        }
    }

    pub fn focus_pane(&mut self, id: usize) {
        if self.active != Some(id) && self.pane_visible(id) {
            self.activate(Some(id));
        }
    }

    fn activate(&mut self, active: Option<usize>) {
        if self.active != active {
            if let Some(session) = self.active.and_then(|id| self.sessions.get_mut(&id)) {
                session.files.cancel_link();
            }
            self.dismiss_terminal_completion();
            self.terminal_send_dialog = None;
            self.terminal_menu = None;
            self.file_path_input = None;
            #[cfg(windows)]
            self.file_drop.clear();
        }
        if let Some(id) = active
            && let Some(group) = self.tab_groups.iter_mut().find(|g| g.contains(id))
        {
            group.selected = Some(id);
            self.active_group = group.id;
        }
        self.active = active;
        self.terminal_focused = active.is_some();
        for (&id, session) in &self.sessions {
            if let Some(screen) = &session.screen {
                screen.set_pane_state(self.pane_visible(id), active == Some(id));
            }
        }
        if let Some(session) = active.and_then(|id| self.sessions.get_mut(&id)) {
            session.advance_terminal_paste();
        }
        self.refresh_active_files();
    }

    pub fn start_session(&mut self, id: usize) {
        // Background starts must never open the connection editor.
        let _ = self.try_start_session(id);
    }

    fn apply_ssh_settings(&mut self, settings: storage::SshSettings) {
        ssh::set_network_timeout(settings.timeout_seconds);
        if let Some(runtime) = &mut self.ssh {
            runtime.update_keepalive(settings);
        }
        for session in self.sessions.values_mut() {
            if let Some(retry) = &session.reconnect
                && (!settings.auto_reconnect || retry.attempt > settings.max_attempts)
            {
                session.reconnect = None;
            }
        }
        self.ssh_settings = settings;
    }

    fn finish_session(&mut self, id: usize, status: SessionStatus, retryable: bool) {
        let Some(session) = self.sessions.get_mut(&id) else {
            return;
        };
        let settings = self.ssh_settings;
        let attempt = session.reconnect_attempt().unwrap_or(0) + 1;
        let retry = retryable
            && settings.auto_reconnect
            && session.tab.is_some()
            && (session.is_connected() || session.reconnect.is_some())
            && attempt <= settings.max_attempts;
        session.disconnect(status);
        if retry && let Some(runtime) = &self.ssh {
            let delay = std::time::Duration::from_secs(settings.retry_interval.seconds(attempt));
            let token = Uuid::new_v4();
            session.reconnect = Some(Reconnect {
                attempt,
                token,
                timer: Some(runtime.schedule_reconnect(id, token, delay, self.events.clone())),
            });
        }
    }

    fn reconnect_session(&mut self, id: usize, token: Uuid) {
        let Some(session) = self.sessions.get_mut(&id) else {
            return;
        };
        // A manual reconnect, profile edit or another disconnect invalidates
        // even a timer notification already in the event queue.
        if !session.can_retry()
            || !session
                .reconnect
                .as_ref()
                .is_some_and(|r| r.token == token && r.timer.is_some())
        {
            return;
        }
        let mut retry = session.reconnect.take().unwrap();
        retry.timer = None;
        self.start_session(id);
        let session = self.sessions.get_mut(&id).unwrap();
        if matches!(session.status, SessionStatus::Connecting) {
            session.reconnect = Some(retry);
            if let Some(editor) = self
                .remote_editor
                .as_mut()
                .filter(|editor| editor.session == id)
            {
                editor.reconnecting = true;
                editor.error = None;
            }
        }
        self.check_remote_editor_connection();
    }

    // Return the profile needing a password so an explicit retry can prompt for it.
    fn try_start_session(&mut self, id: usize) -> Option<usize> {
        let visible = self.pane_visible(id);
        let active = self.active == Some(id);
        let session = self.sessions.get_mut(&id)?;
        if !session.can_retry() {
            return None;
        }
        session.reconnect = None;
        session.cancel_terminal_paste();
        let profile_id = match session.target {
            SessionTarget::Ssh(profile) => profile,
            #[cfg(windows)]
            SessionTarget::Local(shell) => {
                let commands = self.store.as_ref().map(|store| {
                    self.command_history
                        .get_or_insert_with(|| {
                            CommandHistoryStore::for_program(
                                store.root(),
                                self.events.clone(),
                                self.command_settings,
                            )
                        })
                        .open(HistorySource::Local(shell), shell.name().into())
                });
                match crate::local::Tab::open(shell, session.size, self.events.clone(), commands) {
                    Ok(tab) => {
                        tab.screen.set_pane_state(visible, active);
                        session.screen = Some(tab.screen.clone());
                        session.search = None;
                        session.local_tab = Some(tab);
                        session.status = SessionStatus::Connecting;
                        session.input_error = None;
                    }
                    Err(error) => session.status = SessionStatus::Failed(error.to_string()),
                }
                return None;
            }
        };
        let profile = &self.profiles[profile_id];
        let endpoint = match profile.session_endpoint() {
            Ok(Some(endpoint)) => endpoint,
            Ok(None) => {
                session.status =
                    SessionStatus::Offline("Password not saved. Reconnect to enter it.".into());
                return Some(profile_id);
            }
            Err(error) => {
                session.status = SessionStatus::Failed(error);
                return None;
            }
        };
        let start = || -> Result<ssh::Tab, String> {
            let connection = &profile.connection;
            let root = self
                .store
                .as_ref()
                .expect("loaded profile has a store")
                .root()
                .to_owned();
            let commands = self
                .command_history
                .get_or_insert_with(|| {
                    CommandHistoryStore::for_program(
                        &root,
                        self.events.clone(),
                        self.command_settings,
                    )
                })
                .open(HistorySource::Ssh(connection.id), connection.address());
            let runtime = runtime(&mut self.ssh, self.ssh_settings)?;
            session.search = None;
            let settings = self.ssh_settings;
            if !settings.restore_directory {
                session.previous_directory = None;
            }
            let screen = Arc::new(Terminal::new_ssh(
                session.size,
                commands,
                session.screen.as_deref().filter(|_| settings.keep_output),
                session.separate_output && settings.show_separator,
                session.previous_directory.is_some(),
            ));
            screen.set_pane_state(visible, active);
            // If the old output will be discarded, keep it visible until
            // there is actually a new shell to replace it.
            if settings.keep_output || session.screen.is_none() {
                session.screen = Some(screen.clone());
                session.separate_output = false;
            }
            runtime.open(endpoint, root, self.events.clone(), session.size, screen)
        };
        match start() {
            Ok(tab) => {
                session.files.configure(self.sftp_settings.listing);
                session.tab = Some(tab);
                session.status = SessionStatus::Connecting;
                session.input_error = None;
            }
            Err(error) => session.status = SessionStatus::Failed(error),
        }
        None
    }

    fn reconcile_session_closures(&mut self, closed_transport: Option<Uuid>) {
        self.pressed_terminal_keys.retain(|_, pressed| {
            self.sessions
                .get(&pressed.session)
                .and_then(Session::terminal_id)
                == Some(pressed.tab)
        });
        self.trust.retain(|prompt| {
            self.test.as_ref().is_some_and(|(id, _)| *id == prompt.id)
                || self.tunnels.uses_transport(prompt.id)
                || self.sessions.values().any(|session| {
                    session
                        .tab
                        .as_ref()
                        .is_some_and(|tab| tab.transport_id() == prompt.id)
                })
        });
        if self
            .tab_menu
            .is_some_and(|menu| self.tab(menu.tab).is_none())
        {
            self.close_tab_menu();
        }
        self.check_directory_connection();
        self.check_file_connection(closed_transport);
    }

    pub fn sidebar_width(&self) -> f32 {
        self.preferred_sidebar_width.min(self.sidebar_width_limit)
    }

    pub fn fit_sidebar(&mut self, workspace_width: f32) {
        self.sidebar_width_limit =
            (workspace_width - MIN_WIDTH_BESIDE_SIDEBAR).max(MIN_SIDEBAR_WIDTH);
    }

    pub fn resize_sidebar(&mut self, width: f32) {
        if self.sidebar_expanded {
            self.preferred_sidebar_width = width.clamp(MIN_SIDEBAR_WIDTH, self.sidebar_width_limit);
        }
    }

    pub fn resize_terminal(&mut self, id: usize, size: Size) {
        if self.pane_visible(id)
            && let Some(session) = self.sessions.get_mut(&id)
            && session.size != size
        {
            session.size = size;
            session.resize_terminal(size);
        }
    }

    pub fn ssh_event(&mut self, event: ssh::Event) -> Task<Message> {
        match event {
            ssh::Event::CommandHistoryChanged(source) => {
                self.refresh_command_history_completion(source);
            }
            ssh::Event::CommandHistoryCleanupDone => {
                if self
                    .command_history
                    .as_ref()
                    .is_some_and(|history| !history.has_pending_removals())
                {
                    self.command_history_cleanup_error = None;
                }
            }
            ssh::Event::Verify(prompt) => {
                let mut waiting = self.test.as_ref().is_some_and(|(id, _)| *id == prompt.id)
                    || self.tunnels.uses_transport(prompt.id);
                // Multiple tabs can be blocked on the same host key decision.
                for session in self.sessions.values().filter(|session| {
                    session
                        .tab
                        .as_ref()
                        .is_some_and(|tab| tab.transport_id() == prompt.id)
                }) {
                    session.mark_activity();
                    waiting = true;
                }
                if waiting {
                    self.trust.push_back(prompt);
                } else {
                    // A target check alone never grants trust to a new SSH host.
                    self.tunnels.unverified_host(prompt.id);
                    self.sync_tunnel_stats();
                    prompt.respond(false);
                }
            }
            ssh::Event::TestFinished(id, result) => {
                if self
                    .test
                    .as_ref()
                    .is_some_and(|(current, _)| *current == id)
                {
                    self.test = None;
                    self.trust.retain(|prompt| prompt.id != id);
                    if let Some(draft) = &mut self.editor {
                        draft.test_result = Some(result);
                    }
                }
            }
            ssh::Event::Tunnel(update) => self.tunnels.update(update),
            ssh::Event::TunnelTested(id, result) => self.tunnels.test_finished(id, result),
            ssh::Event::TunnelTick => {}
            ssh::Event::Reconnect(id, token) => self.reconnect_session(id, token),
            ssh::Event::TransportClosed(id, result) => {
                self.tunnels.disconnected(id, result.as_ref().err());
                let retryable = result.as_ref().err().is_none_or(|error| error.retryable);
                let result = result.map_err(|error| error.message);
                let affected: Vec<_> = self
                    .sessions
                    .iter()
                    .filter_map(|(&pane, session)| {
                        (session.tab.as_ref()?.transport_id() == id).then_some(pane)
                    })
                    .collect();
                for pane in affected {
                    let status = result.clone().map_or_else(SessionStatus::Failed, |_| {
                        SessionStatus::Offline("SSH connection closed".into())
                    });
                    self.finish_session(pane, status, retryable);
                }
                // A shell may have closed first. Transfers still need the final
                // transport notification to release undispatched requests.
                self.reconcile_session_closures(Some(id));
            }
            ssh::Event::Ready(id) => {
                let Some(pane) = self.session_id(id) else {
                    return Task::none();
                };
                let visible = self.pane_visible(pane);
                let session = self.sessions.get_mut(&pane).unwrap();
                if !matches!(session.status, SessionStatus::Connecting) {
                    return Task::none();
                }
                session.status = SessionStatus::Connected;
                session.reconnect = None;
                session.separate_output = false;
                if let Some(tab) = &session.tab {
                    tab.screen
                        .set_pane_state(visible, self.active == Some(pane));
                    session.screen = Some(tab.screen.clone());
                }
                session.restore_directory();
                if let (Some(profile), Some(tab)) = (session.ssh_profile(), &session.tab) {
                    let transport = tab.transport_id();
                    self.start_profile_tunnels(profile, transport);
                }
                self.remote_editor_session_ready(id);
                self.refresh_active_files();
            }
            ssh::Event::Redraw(id) => {
                let Some((&pane, session)) = self
                    .sessions
                    .iter_mut()
                    .find(|(_, session)| session.terminal_id() == Some(id))
                else {
                    return Task::none();
                };
                if let Some(screen) = &session.screen {
                    screen.redraw();
                }
                session.restore_directory();
                session.advance_command_history();
                session.advance_terminal_paste();
                session.advance_paste_setup(None);
                if self.active == Some(pane) {
                    self.refresh_active_files();
                }
                if self.pane_visible(pane) {
                    return self.refresh_pane_search(pane);
                }
            }
            ssh::Event::PasteSetupTimedOut(tab, request) => {
                if let Some(session) = self.live_session(tab) {
                    session.advance_paste_setup(Some(request));
                }
            }
            ssh::Event::Directory(tab, id, result) => {
                return self.finish_browse(tab, id, result);
            }
            ssh::Event::DirectoryCreated(tab, id, result) => {
                self.finish_file_operation(
                    tab,
                    id,
                    result.map(|()| crate::files::FileNotice::Created),
                );
            }
            ssh::Event::TransferProgress(tab, id, pending) => {
                if let Some(progress) = pending.lock().unwrap().take() {
                    self.transfers.progress(tab, id, progress);
                }
            }
            ssh::Event::TransferRequest(tab, id, request) => {
                self.transfers.request(tab, id, request, &self.sessions);
            }
            ssh::Event::TransferCanceled(tab, id) => {
                self.transfers.finish(tab, id, None, &mut self.sessions);
            }
            ssh::Event::FileOperationFinished(tab, id, result) => {
                if !self
                    .transfers
                    .finish(tab, id, Some(&result), &mut self.sessions)
                {
                    self.finish_file_operation(tab, id, result);
                }
            }
            ssh::Event::RemoteFileEdited(tab, id, result) => {
                self.finish_remote_edit(tab, id, result);
            }
            ssh::Event::Closed(id, result) => {
                let Some(pane) = self.session_id(id) else {
                    return Task::none();
                };
                let reason = if self.sessions[&pane].ssh_profile().is_some() {
                    "Remote shell closed"
                } else {
                    "Local shell closed"
                };
                let retryable = result.as_ref().is_err_and(|error| error.retryable);
                let status = result.map_or_else(
                    |error| SessionStatus::Failed(error.message),
                    |_| SessionStatus::Offline(reason.into()),
                );
                self.finish_session(pane, status, retryable);
                self.reconcile_session_closures(None);
            }
        }
        Task::none()
    }

    fn session_id(&self, tab: Uuid) -> Option<usize> {
        self.sessions
            .iter()
            .find_map(|(&id, session)| (session.terminal_id() == Some(tab)).then_some(id))
    }

    fn live_session(&mut self, id: Uuid) -> Option<&mut Session> {
        self.sessions
            .values_mut()
            .find(|session| session.terminal_id() == Some(id))
    }

    pub fn open_editor(&mut self, target: Option<usize>, group: Option<usize>) {
        self.cancel_test();
        let profile = target.map(|id| &self.profiles[id]);
        let original = profile.map(|profile| &profile.connection);
        let group = group.map(Some).or_else(|| {
            profile
                .or_else(|| self.active_profile().map(|id| &self.profiles[id]))
                .map(|profile| profile.group)
        });
        let group_choices = self.group_choices();
        let selected = match group {
            Some(Some(id)) => group_choices[id].clone(),
            Some(None) => GroupChoice::TopLevel,
            None => GroupChoice::Named(String::new()),
        };
        let (auth, key_path) = match original.map(|connection| &connection.auth) {
            Some(Auth::PrivateKey { path }) => {
                (AuthChoice::PrivateKey, path.to_string_lossy().into())
            }
            _ => (AuthChoice::Password, String::new()),
        };
        self.terminal_focused = false;
        self.editor = Some(ConnectionDraft {
            target,
            auth,
            key_path,
            name: original.map_or_else(String::new, |c| c.name.clone()),
            host: original.map_or_else(String::new, |c| c.host.clone()),
            user: original.map_or_else(String::new, |c| c.user.clone()),
            port: original.map_or(22, |c| c.port).to_string(),
            remember: original.is_some_and(|c| c.credential_id.is_some()),
            password: Password::default(),
            group: selected,
            group_picker: GroupPicker::new(group_choices),
            group_picker_open: false,
            error: None,
            test_result: None,
            original: original.cloned(),
            has_cached_secret: profile.is_some_and(|profile| {
                profile.connection.credential_id.is_some() || !profile.secret.0.is_empty()
            }),
        });
    }

    fn draft_endpoint(&self, draft: &ConnectionDraft) -> Result<Endpoint, String> {
        let mut endpoint = draft
            .endpoint()
            .ok_or(tr("Enter a valid SSH host, port and username"))?;
        if endpoint.secret.0.is_empty()
            && draft.matches_original(&endpoint)
            && let Some(id) = draft.target
        {
            endpoint.secret = self.profiles[id].secret()?;
        }
        if endpoint.auth.needs_secret() && endpoint.secret.0.is_empty() {
            return Err(tr("Enter the SSH password").into());
        }
        Ok(endpoint)
    }

    pub fn testing(&self) -> bool {
        self.test.is_some()
    }

    pub fn cancel_test(&mut self) {
        if let Some((id, task)) = self.test.take() {
            task.abort();
            self.trust.retain(|prompt| prompt.id != id);
        }
    }

    pub fn invalidate_test(&mut self) {
        self.cancel_test();
        if let Some(draft) = &mut self.editor {
            draft.test_result = None;
        }
    }

    pub fn test_connection(&mut self) -> Result<(), String> {
        if self.testing() {
            return Ok(());
        }
        let draft = self
            .editor
            .as_ref()
            .ok_or(tr("Open a connection form first"))?;
        let endpoint = self.draft_endpoint(draft)?;
        let root = self
            .store
            .as_ref()
            .ok_or(tr("Configuration is unavailable"))?
            .root()
            .to_owned();
        let id = Uuid::new_v4();
        let task = runtime(&mut self.ssh, self.ssh_settings)?.test(
            id,
            endpoint,
            root,
            self.events.clone(),
        );
        self.test = Some((id, task));
        self.editor.as_mut().unwrap().test_result = None;
        Ok(())
    }

    pub fn save_connection(&mut self) -> Result<usize, String> {
        let draft = self
            .editor
            .as_ref()
            .ok_or(tr("Open a connection form first"))?;
        let endpoint = self.draft_endpoint(draft)?;
        let target = draft.target;
        let original = draft.original.as_ref();
        let old_credential = original.and_then(|connection| connection.credential_id);
        let same_endpoint = draft.matches_original(&endpoint);
        let preserve_credential =
            same_endpoint && draft.password.0.is_empty() && old_credential.is_some();
        let new_credential =
            if draft.remember && !endpoint.secret.0.is_empty() && !preserve_credential {
                let id = Uuid::new_v4();
                credentials::write(id, &endpoint.secret.0).map_err(|error| {
                    tr_format!(
                        "Could not save SSH credentials: {error}",
                        "无法保存 SSH 凭据：{error}"
                    )
                })?;
                Some(id)
            } else {
                None
            };
        let credential_id = if draft.remember {
            new_credential.or(old_credential.filter(|_| preserve_credential))
        } else {
            None
        };
        let (group, add_group) =
            match &draft.group {
                GroupChoice::TopLevel => (None, false),
                GroupChoice::Existing { id, .. } => (Some(*id), false),
                GroupChoice::Named(name) => {
                    let name = match name.trim() {
                        "" => "Ungrouped",
                        name => name,
                    };
                    let existing =
                        self.groups
                            .iter()
                            .position(|group| group.parent.is_none() && group.name == name)
                            .or_else(|| {
                                draft.group_picker.choices.iter().find_map(|choice| {
                                    choice.id().filter(|_| choice.label() == name)
                                })
                            });
                    if let Some(id) = existing {
                        (Some(id), false)
                    } else {
                        let id = self.groups.len();
                        self.groups.push(Group::new(name, None));
                        (Some(id), true)
                    }
                }
            };
        let name = draft.name.trim();
        let mut connection = Connection {
            id: original.map_or_else(Uuid::new_v4, |connection| connection.id),
            group_id: group.map(|id| self.groups[id].id),
            name: if name.is_empty() {
                endpoint.host.clone()
            } else {
                name.into()
            },
            host: endpoint.host,
            port: endpoint.port,
            user: endpoint.user,
            auth: endpoint.auth,
            credential_id,
            follow_terminal_directory: target
                .map_or(self.sftp_settings.follow_terminal_directory, |id| {
                    self.profiles[id].connection.follow_terminal_directory
                }),
            tunnels: original.map(|old| old.tunnels.clone()).unwrap_or_default(),
            invalid_tunnels: original
                .map(|old| old.invalid_tunnels.clone())
                .unwrap_or_default(),
        };
        let restart = !same_endpoint || !draft.password.0.is_empty();
        let same_account = original.is_some_and(|old| {
            old.host.eq_ignore_ascii_case(&connection.host)
                && old.port == connection.port
                && old.user == connection.user
        });
        if !same_account {
            for rule in &mut connection.tunnels {
                rule.auto_start = false;
            }
        }
        if let Err(error) = self.persist(Some((target, &connection))) {
            if add_group {
                self.groups.pop();
            }
            if let Some(id) = new_credential {
                let _ = credentials::delete(id);
            }
            return Err(error);
        }
        if let Some(id) = old_credential.filter(|_| old_credential != credential_id) {
            let _ = credentials::delete(id);
        }
        let profile = Profile {
            connection,
            group,
            secret: endpoint.secret,
        };
        let id = target.unwrap_or(self.profiles.len());
        if target.is_some() {
            self.profiles[id] = profile;
        } else {
            self.profiles.push(profile);
        }
        self.cancel_test();
        self.editor = None;
        if let Some(group) = group {
            self.expand_group_path(group);
        }
        if restart && target.is_some() {
            self.tunnels
                .reset(&self.profiles[id].connection, same_account);
            self.sync_tunnel_stats();
            let mut restarting = Vec::new();
            for (&tab_id, session) in &mut self.sessions {
                if session.target == SessionTarget::Ssh(id) {
                    if same_account {
                        session.disconnect(SessionStatus::Offline("Connection edited".into()));
                    } else {
                        let mut replacement = Session::new(SessionTarget::Ssh(id));
                        replacement.size = session.size;
                        *session = replacement;
                    }
                    restarting.push(tab_id);
                }
            }
            self.reconcile_session_closures(None);
            for tab_id in restarting {
                self.start_session(tab_id);
            }
        }
        if let Some(tab_id) = self.session_for_profile(id) {
            if !restart {
                self.start_session(tab_id);
            }
            self.activate(Some(tab_id));
        } else {
            self.open_session(SessionTarget::Ssh(id), self.current_group().tabs.len());
        }
        Ok(id)
    }

    fn group_choices(&self) -> Vec<GroupChoice> {
        let mut choices = vec![GroupChoice::Named(String::new()); self.groups.len()];
        for id in self.group_tree().parent_order() {
            let group = &self.groups[id];
            let name = group.name.replace('\\', "\\\\").replace('/', "\\/");
            let label = match group.parent {
                Some(parent) => format!("{} / {name}", choices[parent].label()),
                None => name,
            };
            choices[id] = GroupChoice::Existing { id, label };
        }
        choices
    }

    pub fn open_group_editor(&mut self, target: Option<usize>, parent: Option<usize>) {
        let original = target.map(|id| &self.groups[id]);
        let parent = original.map_or(parent, |group| group.parent);
        let parent_choices = self.group_choices();
        let selected = parent.map_or(GroupChoice::TopLevel, |id| parent_choices[id].clone());
        self.terminal_focused = false;
        self.group_draft = Some(GroupDraft {
            target,
            name: original.map_or_else(String::new, |group| group.name.clone()),
            parent: selected,
            parent_picker: GroupPicker::new(parent_choices),
            error: None,
        });
    }

    pub fn can_save_group(&self, draft: &GroupDraft) -> bool {
        let name = draft.name.trim();
        let parent = draft.parent.id();
        !name.is_empty()
            && parent.is_none_or(|id| id < self.groups.len())
            && self.group_name_available(name, parent, draft.target)
    }

    pub fn save_group(&mut self) -> Result<(), String> {
        let draft = self
            .group_draft
            .as_ref()
            .ok_or(tr("Open a group form first"))?;
        if !self.can_save_group(draft) {
            return Err(tr("Enter a unique group name for this parent").into());
        }
        let name = draft.name.trim();
        let id = if let Some(id) = draft.target {
            let name = name.to_owned();
            let mut config = self.profile_config();
            config.groups[id].name = name.clone();
            self.write_config(config)?;
            self.groups[id].name = name;
            id
        } else {
            let group = Group::new(name, draft.parent.id());
            self.groups.push(group);
            if let Err(error) = self.persist(None) {
                self.groups.pop();
                return Err(error);
            }
            self.groups.len() - 1
        };
        self.expand_group_path(id);
        self.group_draft = None;
        self.terminal_focused = self.active.is_some();
        Ok(())
    }

    fn persist(&mut self, changed: Option<(Option<usize>, &Connection)>) -> Result<(), String> {
        let mut config = self.profile_config();
        match changed {
            Some((Some(id), connection)) => config.connections[id] = connection.clone(),
            Some((None, connection)) => config.connections.push(connection.clone()),
            None => {}
        }
        self.write_config(config)
    }

    fn profile_config(&self) -> Config {
        let mut config = Config::default();
        config.groups = self
            .groups
            .iter()
            .map(|group| storage::Group {
                id: group.id,
                parent_id: group.parent.map(|id| self.groups[id].id),
                name: group.name.clone(),
            })
            .collect();
        config.connections = self
            .profiles
            .iter()
            .map(|profile| profile.connection.clone())
            .collect();
        config
    }

    fn write_config(&mut self, config: Config) -> Result<(), String> {
        self.store
            .as_mut()
            .ok_or(tr("Configuration is unavailable"))?
            .save(config)
    }

    fn expand_group_path(&mut self, group: usize) {
        let mut next = Some(group);
        while let Some(id) = next {
            let group = &mut self.groups[id];
            group.expanded = true;
            next = group.parent;
        }
    }
}

fn runtime(
    runtime: &mut Option<ssh::Runtime>,
    settings: storage::SshSettings,
) -> Result<&mut ssh::Runtime, String> {
    if runtime.is_none() {
        *runtime = Some(ssh::Runtime::new(settings).map_err(|error| {
            tr_format!("Could not start SSH: {error}", "无法启动 SSH：{error}")
        })?);
    }
    Ok(runtime.as_mut().unwrap())
}

fn load_profiles(config: Config) -> Result<(Vec<Group>, Vec<Profile>), String> {
    let mut group_index = HashMap::with_capacity(config.groups.len());
    for (index, group) in config.groups.iter().enumerate() {
        if group.name.trim().is_empty() || group_index.insert(group.id, index).is_some() {
            return Err(tr("Invalid group in connections.json").into());
        }
    }
    let mut groups = Vec::with_capacity(config.groups.len());
    for group in config.groups {
        let parent = match group.parent_id {
            Some(id) => Some(
                *group_index
                    .get(&id)
                    .ok_or(tr("Invalid parent group in connections.json"))?,
            ),
            None => None,
        };
        groups.push(Group {
            id: group.id,
            name: group.name,
            parent,
            expanded: true,
        });
    }
    if GroupTree::new(&groups).parent_order().len() != groups.len() {
        return Err(tr("Group hierarchy in connections.json contains a cycle").into());
    }
    let mut connection_ids = std::collections::HashSet::new();
    let mut profiles = Vec::with_capacity(config.connections.len());
    for connection in config.connections {
        let group = connection
            .group_id
            .map(|id| {
                group_index
                    .get(&id)
                    .copied()
                    .ok_or(tr("Invalid connection group in connections.json"))
            })
            .transpose()?;
        if !valid_host(&connection.host)
            || connection.port == 0
            || connection.user.trim().is_empty()
            || !connection_ids.insert(connection.id)
        {
            return Err(tr("Invalid SSH connection in connections.json").into());
        }
        profiles.push(Profile {
            connection,
            group,
            secret: Password::default(),
        });
    }
    Ok((groups, profiles))
}
