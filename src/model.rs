mod command_history;
mod file_menu;
mod files;
mod remote_editor;
mod search;
mod terminal_input;
mod terminal_search;
mod tree;

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use iced::keyboard::key::Physical;
use tokio::task::AbortHandle;
use uuid::Uuid;
use zeroize::Zeroize;

use crate::ssh::{self, Endpoint};
use crate::storage::{self, Auth, Config, Connection, Store, credentials};
use crate::style::Appearance;
use crate::terminal::{CommandHistoryStore, HistorySource, Input, Size, Terminal};

#[cfg(windows)]
pub(crate) use command_history::CommandHistoryLocation;
pub(crate) use command_history::{CommandHistoryAction, CommandHistoryDialog};
pub(crate) use file_menu::{FileCommand, FileMenu, FileMenuAction, FileTask};
use files::{Browser, FilePanelHeight};
pub(crate) use files::{DirectoryDraft, FileAction, FileColumns, FileSelection};
pub(crate) use remote_editor::{EditorConfirmation, RemoteEditor, RemoteEditorAction};
pub(crate) use search::{SearchAction, SearchChange, SearchInput, SearchNavigation};
use terminal_input::{PressedTerminalKey, TerminalContinuation};
pub(crate) use terminal_input::{
    TerminalCompletion, TerminalContinuationAction, TerminalMenu, TerminalMenuAction,
    TerminalSendAction, TerminalSendDialog,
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
    fn secret(&self) -> Result<Password, String> {
        if !self.secret.0.is_empty() {
            return Ok(self.secret.clone());
        }
        match self.connection.credential_id {
            Some(id) => credentials::read(id)
                .map(|secret| Password(secret.unwrap_or_default()))
                .map_err(|error| format!("Could not read SSH credentials: {error}")),
            None => Ok(Password::default()),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionTarget {
    Ssh(usize),
    #[cfg(windows)]
    Local(crate::local::Shell),
}

pub(crate) struct Session {
    pub target: SessionTarget,
    pub screen: Option<Arc<Terminal>>,
    pub search: Option<TerminalSearch>,
    pub search_case_sensitive: bool,
    pub tab: Option<ssh::Tab>,
    #[cfg(windows)]
    local_tab: Option<crate::local::Tab>,
    pub status: SessionStatus,
    pub input_error: Option<&'static str>,
    pub continuation: Option<TerminalContinuation>,
    paste_lines: VecDeque<String>,
    paste_cmd_continuation: bool,
    #[cfg(windows)]
    local_multiline: HashSet<crate::terminal::WindowsShell>,
    pub files: Browser,
}

impl Session {
    fn new(target: SessionTarget) -> Self {
        Self {
            target,
            screen: None,
            search: None,
            search_case_sensitive: false,
            tab: None,
            #[cfg(windows)]
            local_tab: None,
            status: SessionStatus::Offline("Disconnected".into()),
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

#[derive(Clone, Copy, Debug)]
pub(crate) enum TabAction {
    Duplicate,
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

pub(crate) enum SessionStatus {
    Offline(String),
    Failed(String),
    Connecting,
    Connected,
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
            Self::Password => "Password",
            Self::PrivateKey => "Private key",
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
            Self::TopLevel => "Top level",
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
    has_cached_secret: bool,
}

impl ConnectionDraft {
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

#[derive(Debug, Clone, Copy, Default)]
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
    pub tabs: Vec<usize>,
    pub active: Option<usize>,
    pub editor: Option<ConnectionDraft>,
    pub group_draft: Option<GroupDraft>,
    pub tree_menu: Option<TreeMenu>,
    pub tab_menu: Option<TabMenu>,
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
    pub appearance: Appearance,
    pub appearance_error: Option<String>,
    #[cfg(windows)]
    pub update_dialog: Option<crate::update::State>,
    pub window_state_request: u64,
    pub terminal_focused: bool,
    pub terminal_completion: Option<TerminalCompletion>,
    pub command_history_dialog: Option<CommandHistoryDialog>,
    pub command_history_cleanup_error: Option<String>,
    pub(super) completion_enter: Option<Physical>,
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
    pub file_task: Option<FileTask>,
    pub remote_editor: Option<RemoteEditor>,
    #[cfg(windows)]
    pub file_drop: crate::file_drop::DropArea,
    pub storage_error: Option<String>,
    pub trust: VecDeque<ssh::TrustPrompt>,
    terminal_size: Size,
    store: Option<Store>,
    command_history: Option<CommandHistoryStore>,
    ssh: Option<ssh::Runtime>,
    events: ssh::Events,
    test: Option<(Uuid, AbortHandle)>,
    next_session_id: usize,
}

impl Workspace {
    pub fn load(events: ssh::Events) -> Self {
        let loaded = Store::load().and_then(|(store, config)| {
            let (mut groups, profiles) = load_profiles(config)?;
            let collapsed_groups = store.load_collapsed_groups();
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
        let file_panel = storage::load_file_panel_state();
        Self {
            groups,
            profiles,
            sessions: HashMap::new(),
            store,
            command_history: None,
            storage_error,
            events,
            tabs: Vec::new(),
            active: None,
            editor: None,
            group_draft: None,
            tree_menu: None,
            tab_menu: None,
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
            appearance: storage::load_appearance(),
            appearance_error: None,
            #[cfg(windows)]
            update_dialog: None,
            window_state_request: 0,
            terminal_focused: false,
            terminal_completion: None,
            command_history_dialog: None,
            command_history_cleanup_error: None,
            completion_enter: None,
            terminal_menu: None,
            terminal_send_dialog: None,
            pressed_terminal_keys: HashMap::new(),
            sidebar_expanded: storage::load_sidebar_expanded(),
            sidebar_group_hover: None,
            preferred_sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            sidebar_width_limit: f32::INFINITY,
            files_expanded: file_panel.as_ref().is_none_or(|panel| panel.expanded),
            files_height: FilePanelHeight::new(file_panel.map(|panel| panel.height)),
            file_columns: FileColumns::default(),
            file_path_input: None,
            keyboard_modifiers: iced::keyboard::Modifiers::empty(),
            directory_draft: None,
            file_menu: None,
            file_task: None,
            remote_editor: None,
            #[cfg(windows)]
            file_drop: crate::file_drop::DropArea::default(),
            terminal_size: Size::default(),
            ssh: None,
            test: None,
            next_session_id: 0,
            trust: VecDeque::new(),
        }
    }

    pub fn save_group_expansion(&self) -> std::io::Result<()> {
        if let Some(store) = &self.store {
            let collapsed_groups: Vec<_> = self
                .groups
                .iter()
                .filter(|group| !group.expanded)
                .map(|group| group.id)
                .collect();
            store.save_collapsed_groups(&collapsed_groups)?;
        }
        Ok(())
    }

    pub fn close_command_history(&mut self) {
        drop(self.command_history.take());
    }

    fn command_history_store(&mut self) -> Option<&CommandHistoryStore> {
        let store = self.store.as_ref()?;
        Some(self.command_history.get_or_insert_with(|| {
            CommandHistoryStore::for_program(store.root(), self.events.clone())
        }))
    }

    pub fn toggle_appearance(&mut self) {
        self.appearance = self.appearance.toggled();
        self.appearance_error = storage::save_appearance(self.appearance).err();
    }

    pub fn active_profile(&self) -> Option<usize> {
        self.active
            .and_then(|id| self.sessions.get(&id))
            .and_then(Session::ssh_profile)
    }

    fn tab_for_target(&self, target: SessionTarget) -> Option<usize> {
        self.active
            .filter(|id| self.sessions[id].target == target)
            .or_else(|| {
                self.tabs
                    .iter()
                    .rev()
                    .copied()
                    .find(|id| self.sessions[id].target == target)
            })
    }

    fn tab_for_profile(&self, profile: usize) -> Option<usize> {
        self.tab_for_target(SessionTarget::Ssh(profile))
    }

    pub fn click_connection(&mut self, profile: usize) -> bool {
        self.selected_group = None;
        let Some(id) = self.tab_for_profile(profile) else {
            return false;
        };
        self.activate(Some(id));
        true
    }

    pub fn double_click_connection(&mut self, profile: usize) {
        if profile < self.profiles.len() {
            self.selected_group = None;
            self.open_session(SessionTarget::Ssh(profile), self.tabs.len());
        }
    }

    #[cfg(windows)]
    pub fn select_local_session(&mut self, shell: crate::local::Shell) -> bool {
        self.selected_group = None;
        let Some(id) = self.tab_for_target(SessionTarget::Local(shell)) else {
            return false;
        };
        self.activate(Some(id));
        true
    }

    #[cfg(windows)]
    pub fn open_local_session(&mut self, shell: crate::local::Shell) {
        self.selected_group = None;
        self.open_session(SessionTarget::Local(shell), self.tabs.len());
    }

    fn open_session(&mut self, target: SessionTarget, index: usize) {
        let id = self.next_session_id;
        self.next_session_id += 1;
        self.sessions.insert(id, Session::new(target));
        self.tabs.insert(index, id);
        self.start_session(id);
        self.activate(Some(id));
    }

    pub fn select_session(&mut self, id: usize) {
        if self.sessions.contains_key(&id) {
            self.activate(Some(id));
        }
    }

    fn activate(&mut self, active: Option<usize>) {
        if self.active != active {
            self.terminal_send_dialog = None;
            self.terminal_menu = None;
        }
        if let Some(screen) = self
            .active
            .and_then(|id| self.sessions.get(&id))
            .and_then(|session| session.screen.as_ref())
        {
            screen.set_visible(false);
        }
        if self.active != active
            && let Some(session) = active.and_then(|id| self.sessions.get_mut(&id))
        {
            session.files.reset_scroll();
        }
        #[cfg(windows)]
        if self.active != active {
            self.file_drop.clear();
        }
        self.active = active;
        self.terminal_focused = active.is_some();
        if let Some(session) = active.and_then(|id| self.sessions.get_mut(&id)) {
            if let Some(screen) = &session.screen {
                screen.set_visible(true);
            }
            session.resize_terminal(self.terminal_size);
            session.advance_terminal_paste();
        }
        self.refresh_active_files();
    }

    pub fn close_tab(&mut self, id: usize) {
        self.close_tabs([id]);
    }

    fn close_tabs(&mut self, ids: impl IntoIterator<Item = usize>) {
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

    pub fn run_tab_action(&mut self, action: TabAction) {
        if !self.trust.is_empty() {
            return;
        }
        let Some(menu) = self.tab_menu.take() else {
            return;
        };
        self.terminal_focused = self.active.is_some();
        let Some(index) = self.tabs.iter().position(|&tab| tab == menu.tab) else {
            return;
        };
        let closing = match action {
            TabAction::Duplicate => {
                self.open_session(self.sessions[&menu.tab].target, index + 1);
                return;
            }
            TabAction::Close => vec![menu.tab],
            TabAction::CloseOthers => self
                .tabs
                .iter()
                .copied()
                .filter(|&id| id != menu.tab)
                .collect(),
            TabAction::CloseRight => self.tabs[index + 1..].to_vec(),
            TabAction::CloseLeft => self.tabs[..index].to_vec(),
        };
        self.close_tabs(closing);
    }

    pub fn start_session(&mut self, id: usize) {
        let Some(session) = self.sessions.get_mut(&id) else {
            return;
        };
        if session.terminal_id().is_some() {
            return;
        }
        session.cancel_terminal_paste();
        session.files = Browser::default();
        let profile = match session.target {
            SessionTarget::Ssh(profile) => &self.profiles[profile],
            #[cfg(windows)]
            SessionTarget::Local(shell) => {
                let commands = self.store.as_ref().map(|store| {
                    self.command_history
                        .get_or_insert_with(|| {
                            CommandHistoryStore::for_program(store.root(), self.events.clone())
                        })
                        .open(HistorySource::Local(shell), shell.name().into())
                });
                match crate::local::Tab::open(
                    shell,
                    self.terminal_size,
                    self.events.clone(),
                    commands,
                ) {
                    Ok(tab) => {
                        tab.screen.set_visible(self.active == Some(id));
                        session.screen = Some(tab.screen.clone());
                        session.search = None;
                        session.local_tab = Some(tab);
                        session.status = SessionStatus::Connecting;
                        session.input_error = None;
                    }
                    Err(error) => session.status = SessionStatus::Failed(error.to_string()),
                }
                return;
            }
        };
        let mut start = || -> Result<ssh::Tab, String> {
            let connection = &profile.connection;
            let secret = profile.secret()?;
            if connection.auth.needs_secret() && secret.0.is_empty() {
                return Err("Enter the SSH password in Edit connection.".into());
            }
            let endpoint = Endpoint {
                host: connection.host.clone(),
                port: connection.port,
                user: connection.user.clone(),
                auth: connection.auth.clone(),
                secret,
            };
            let root = self
                .store
                .as_ref()
                .expect("loaded profile has a store")
                .root()
                .to_owned();
            let commands = self
                .command_history
                .get_or_insert_with(|| CommandHistoryStore::for_program(&root, self.events.clone()))
                .open(HistorySource::Ssh(connection.id), connection.address());
            runtime(&mut self.ssh)?.open(
                endpoint,
                root,
                self.events.clone(),
                self.terminal_size,
                commands,
            )
        };
        match start() {
            Ok(tab) => {
                tab.screen.set_visible(self.active == Some(id));
                session.screen = Some(tab.screen.clone());
                session.search = None;
                session.tab = Some(tab);
                session.status = SessionStatus::Connecting;
                session.input_error = None;
            }
            Err(error) => session.status = SessionStatus::Failed(error),
        }
    }

    fn reconcile_session_closures(&mut self) {
        self.pressed_terminal_keys.retain(|_, pressed| {
            self.sessions
                .get(&pressed.session)
                .and_then(Session::terminal_id)
                == Some(pressed.tab)
        });
        self.trust.retain(|prompt| {
            self.test.as_ref().is_some_and(|(id, _)| *id == prompt.id)
                || self.sessions.values().any(|session| {
                    session
                        .tab
                        .as_ref()
                        .is_some_and(|tab| tab.transport_id() == prompt.id)
                })
        });
        if self
            .tab_menu
            .is_some_and(|menu| !self.sessions.contains_key(&menu.tab))
        {
            self.close_tab_menu();
        }
        self.check_directory_connection();
        self.check_file_connection();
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
        if self.active != Some(id) || self.terminal_size == size {
            return;
        }
        self.terminal_size = size;
        if let Some(session) = self.sessions.get(&id) {
            session.resize_terminal(size);
        }
    }

    pub fn ssh_event(&mut self, event: ssh::Event) {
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
                if self.test.as_ref().is_some_and(|(id, _)| *id == prompt.id)
                    || self.sessions.values().any(|session| {
                        session
                            .tab
                            .as_ref()
                            .is_some_and(|tab| tab.transport_id() == prompt.id)
                    })
                {
                    self.trust.push_back(prompt);
                } else {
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
            ssh::Event::TransportClosed(id, result) => {
                self.trust.retain(|prompt| prompt.id != id);
                for session in self.sessions.values_mut() {
                    if let Some(tab) = &session.tab
                        && tab.transport_id() == id
                    {
                        self.pressed_terminal_keys
                            .retain(|_, pressed| pressed.tab != tab.id);
                        session.tab = None;
                        session.clear_terminal_continuation();
                        session.cancel_terminal_paste();
                        session.clear_terminal_undo();
                        session.files = Browser::default();
                        session.status = result.clone().map_or_else(SessionStatus::Failed, |_| {
                            SessionStatus::Offline("SSH connection closed".into())
                        });
                    }
                }
                self.check_directory_connection();
                self.check_file_connection();
            }
            ssh::Event::Ready(id) => {
                if let Some(session) = self.live_session(id) {
                    session.status = SessionStatus::Connected;
                }
                self.remote_editor_session_ready(id);
                self.refresh_active_files();
            }
            ssh::Event::Redraw(id) => {
                if let Some(session) = self.live_session(id) {
                    if let Some(screen) = &session.screen {
                        screen.redraw();
                    }
                    session.advance_command_history();
                    session.advance_terminal_paste();
                    session.advance_paste_setup(None);
                }
                self.refresh_active_files();
            }
            ssh::Event::PasteSetupTimedOut(tab, request) => {
                if let Some(session) = self.live_session(tab) {
                    session.advance_paste_setup(Some(request));
                }
            }
            ssh::Event::Directory(tab, id, result) => {
                if let Some(session) = self.live_session(tab) {
                    session.files.finish(id, result);
                }
            }
            ssh::Event::DirectoryCreated(tab, id, result) => {
                self.finish_directory_creation(tab, id, result);
            }
            ssh::Event::TransferProgress(tab, id, progress) => {
                self.update_transfer_progress(tab, id, progress);
            }
            ssh::Event::FileOperationFinished(tab, id, result) => {
                self.finish_file_operation(tab, id, result);
            }
            ssh::Event::RemoteFileEdited(tab, id, result) => {
                self.finish_remote_edit(tab, id, result);
            }
            ssh::Event::Closed(id, result) => {
                self.pressed_terminal_keys
                    .retain(|_, pressed| pressed.tab != id);
                if let Some(session) = self.live_session(id) {
                    session.tab = None;
                    session.clear_terminal_continuation();
                    session.cancel_terminal_paste();
                    session.clear_terminal_undo();
                    #[cfg(windows)]
                    {
                        session.local_tab = None;
                        session.local_multiline.clear();
                    }
                    session.files = Browser::default();
                    let reason = if session.ssh_profile().is_some() {
                        "Remote shell closed"
                    } else {
                        "Local shell closed"
                    };
                    session.status = result.map_or_else(SessionStatus::Failed, |_| {
                        SessionStatus::Offline(reason.into())
                    });
                }
                self.check_directory_connection();
                self.check_file_connection();
            }
        }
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
            .ok_or("Enter a valid SSH host, port and username")?;
        if endpoint.secret.0.is_empty()
            && draft.matches_original(&endpoint)
            && let Some(id) = draft.target
        {
            endpoint.secret = self.profiles[id].secret()?;
        }
        if endpoint.auth.needs_secret() && endpoint.secret.0.is_empty() {
            return Err("Enter the SSH password".into());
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
        let draft = self.editor.as_ref().ok_or("Open a connection form first")?;
        let endpoint = self.draft_endpoint(draft)?;
        let root = self
            .store
            .as_ref()
            .ok_or("Configuration is unavailable")?
            .root()
            .to_owned();
        let id = Uuid::new_v4();
        let task = runtime(&mut self.ssh)?.test(id, endpoint, root, self.events.clone());
        self.test = Some((id, task));
        self.editor.as_mut().unwrap().test_result = None;
        Ok(())
    }

    pub fn save_connection(&mut self) -> Result<usize, String> {
        let draft = self.editor.as_ref().ok_or("Open a connection form first")?;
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
                credentials::write(id, &endpoint.secret.0)
                    .map_err(|error| format!("Could not save SSH credentials: {error}"))?;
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
        let connection = Connection {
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
                .is_some_and(|id| self.profiles[id].connection.follow_terminal_directory),
        };
        let restart = !same_endpoint || !draft.password.0.is_empty();
        if let Err(error) = self.persist(Some((target, &connection))) {
            if add_group {
                self.groups.pop();
            }
            if let Some(id) = new_credential {
                credentials::delete(id);
            }
            return Err(error);
        }
        if let Some(id) = old_credential.filter(|_| old_credential != credential_id) {
            credentials::delete(id);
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
            let mut restarting = Vec::new();
            for (&tab_id, session) in &mut self.sessions {
                if session.target == SessionTarget::Ssh(id) {
                    *session = Session::new(SessionTarget::Ssh(id));
                    restarting.push(tab_id);
                }
            }
            self.reconcile_session_closures();
            for tab_id in restarting {
                self.start_session(tab_id);
            }
        }
        if let Some(tab_id) = self.tab_for_profile(id) {
            if !restart {
                self.start_session(tab_id);
            }
            self.activate(Some(tab_id));
        } else {
            self.open_session(SessionTarget::Ssh(id), self.tabs.len());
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
        let draft = self.group_draft.as_ref().ok_or("Open a group form first")?;
        if !self.can_save_group(draft) {
            return Err("Enter a unique group name for this parent".into());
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
            .ok_or("Configuration is unavailable")?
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

fn runtime(runtime: &mut Option<ssh::Runtime>) -> Result<&mut ssh::Runtime, String> {
    if runtime.is_none() {
        *runtime =
            Some(ssh::Runtime::new().map_err(|error| format!("Could not start SSH: {error}"))?);
    }
    Ok(runtime.as_mut().unwrap())
}

fn load_profiles(config: Config) -> Result<(Vec<Group>, Vec<Profile>), String> {
    let mut group_index = HashMap::with_capacity(config.groups.len());
    for (index, group) in config.groups.iter().enumerate() {
        if group.name.trim().is_empty() || group_index.insert(group.id, index).is_some() {
            return Err("Invalid group in connections.json".into());
        }
    }
    let mut groups = Vec::with_capacity(config.groups.len());
    for group in config.groups {
        let parent = match group.parent_id {
            Some(id) => Some(
                *group_index
                    .get(&id)
                    .ok_or("Invalid parent group in connections.json")?,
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
        return Err("Group hierarchy in connections.json contains a cycle".into());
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
                    .ok_or("Invalid connection group in connections.json")
            })
            .transpose()?;
        if !valid_host(&connection.host)
            || connection.port == 0
            || connection.user.trim().is_empty()
            || !connection_ids.insert(connection.id)
        {
            return Err("Invalid SSH connection in connections.json".into());
        }
        profiles.push(Profile {
            connection,
            group,
            secret: Password::default(),
        });
    }
    Ok((groups, profiles))
}
