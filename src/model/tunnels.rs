use std::collections::HashMap;
use std::time::{Duration, Instant};

use iced::Task;
use iced::widget::operation;
use tokio::sync::oneshot;
use uuid::Uuid;

use super::{Workspace, runtime, valid_host};
use crate::Message;
use crate::i18n::{tr, tr_format};
use crate::ssh::TransportError;
use crate::ssh::tunnels::{Handle, Probe, Update};
use crate::storage::{Connection, Tunnel, TunnelKind};

fn destination_host(host: &str) -> bool {
    valid_host(host) && (!host.contains(':') || host.parse::<std::net::Ipv6Addr>().is_ok())
}

#[derive(Clone, Debug)]
pub(crate) enum Action {
    Open(Option<usize>),
    Select(usize),
    Cancel,
    Add,
    Edit(Uuid),
    Change(Field, String),
    Kind(TunnelKind),
    AutoStart(bool),
    Test(Option<Uuid>),
    RunTest,
    CancelTest,
    Save { start: bool },
    Delete(Uuid),
    ConfirmDelete,
    Start(Uuid),
    Stop(Uuid),
    Copy(Uuid),
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Field {
    Name,
    Listen,
    Host,
    Port,
}

impl Field {
    pub fn id(self) -> &'static str {
        match self {
            Self::Name => "tunnel-name",
            Self::Listen => "tunnel-listen",
            Self::Host => "tunnel-host",
            Self::Port => "tunnel-port",
        }
    }
}

impl TunnelKind {
    // Generated tunnel names are persisted and must stay independent of the UI language.
    pub fn name(self) -> &'static str {
        match self {
            Self::Local => "Local",
            Self::Remote => "Remote",
            Self::Dynamic => "SOCKS5",
        }
    }
}

impl Tunnel {
    pub(crate) fn valid(&self) -> bool {
        self.listen_port != 0
            && !self.name.trim().is_empty()
            && match (&self.kind, &self.destination) {
                (TunnelKind::Dynamic, None) => true,
                (TunnelKind::Local | TunnelKind::Remote, Some((host, port))) => {
                    destination_host(host) && *port != 0
                }
                _ => false,
            }
    }

    pub fn listener(&self) -> String {
        format!("127.0.0.1:{}", self.listen_port)
    }
}

#[derive(Clone, Default)]
pub(crate) struct Target {
    pub host: String,
    pub port: String,
}

fn port_number(value: &str) -> Option<u16> {
    value.trim().parse().ok().filter(|&port| port != 0)
}

impl Target {
    fn from_rule(rule: Option<&Tunnel>) -> Self {
        match rule.and_then(|rule| rule.destination.as_ref()) {
            Some((host, port)) => Self {
                host: host.clone(),
                port: port.to_string(),
            },
            None => Self {
                host: "127.0.0.1".into(),
                port: String::new(),
            },
        }
    }

    fn address(&self) -> Result<(String, u16), String> {
        let host = self.host.trim();
        let host = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host);
        if !destination_host(host) {
            return Err(tr(
                "Enter a hostname or IP address. Put the port in the separate port field.",
            )
            .into());
        }
        let port =
            port_number(&self.port).ok_or(tr("Enter a destination port from 1 to 65535."))?;
        Ok((host.to_owned(), port))
    }
}

pub(crate) struct Draft {
    pub editing: Option<Uuid>,
    pub name: String,
    pub kind: TunnelKind,
    pub listen: String,
    pub target: Target,
    pub auto_start: bool,
}

impl Draft {
    fn new(rule: Option<&Tunnel>) -> Self {
        Self {
            editing: rule.map(|t| t.id),
            name: rule.map(|t| t.name.clone()).unwrap_or_default(),
            kind: rule.map_or(TunnelKind::Local, |t| t.kind),
            listen: rule.map(|t| t.listen_port.to_string()).unwrap_or_default(),
            target: Target::from_rule(rule),
            auto_start: rule.is_some_and(|t| t.auto_start),
        }
    }

    fn rule(&self) -> Result<Tunnel, String> {
        let listen_port =
            port_number(&self.listen).ok_or(tr("Enter a listening port from 1 to 65535."))?;
        let destination = if self.kind == TunnelKind::Dynamic {
            None
        } else {
            Some(self.target.address()?)
        };
        let name = match self.name.trim() {
            "" => format!("{} {listen_port}", self.kind.name()),
            name => name.to_owned(),
        };
        Ok(Tunnel {
            id: self.editing.unwrap_or_else(Uuid::new_v4),
            name,
            kind: self.kind,
            listen_port,
            destination,
            auto_start: self.auto_start,
        })
    }
}

pub(crate) enum TestStatus {
    Idle,
    Running(Probe),
    Reached(Duration),
    Unverified(String),
    Failed(String),
}

pub(crate) struct ConnectionTest {
    // None addresses the unsaved draft. Each saved row uses its stable rule ID.
    pub rule: Option<Uuid>,
    pub kind: TunnelKind,
    pub target: Target,
    pub status: TestStatus,
}

impl ConnectionTest {
    pub fn running(&self) -> bool {
        matches!(self.status, TestStatus::Running(_))
    }
}

pub(crate) struct Dialog {
    pub profile: usize,
    pub draft: Option<Draft>,
    pub deleting: Option<Uuid>,
    pub error: Option<String>,
    pub test: Option<ConnectionTest>,
}

impl Dialog {
    fn new(profile: usize) -> Self {
        Self {
            profile,
            draft: None,
            deleting: None,
            error: None,
            test: None,
        }
    }

    pub fn socks_test(&self) -> Option<&ConnectionTest> {
        self.test
            .as_ref()
            .filter(|test| test.kind == TunnelKind::Dynamic)
    }

    pub fn testing(&self) -> bool {
        self.test.as_ref().is_some_and(ConnectionTest::running)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Connecting,
    Starting,
    Listening,
}

pub(crate) enum State {
    Active {
        handle: Handle,
        phase: Phase,
        attempt: u32,
    },
    Reconnecting {
        reason: String,
        attempt: u32,
        retry_at: Instant,
    },
    Failed(String),
}

impl State {
    fn retry(reason: String, attempt: u32) -> Self {
        let seconds = 2u64.pow(attempt.min(6)).min(60);
        Self::Reconnecting {
            reason,
            attempt,
            retry_at: Instant::now() + Duration::from_secs(seconds),
        }
    }

    pub fn active(&self) -> bool {
        !matches!(self, Self::Failed(_))
    }

    pub fn listening(&self) -> bool {
        matches!(self, Self::Active { handle, phase: Phase::Listening, .. } if !handle.stopping())
    }

    pub fn needs_attention(&self) -> bool {
        match self {
            Self::Active { handle, .. } => !handle.stopping() && handle.stats.degraded(),
            Self::Reconnecting { .. } | Self::Failed(_) => true,
        }
    }

    fn handle(&self) -> Option<&Handle> {
        match self {
            Self::Active { handle, .. } => Some(handle),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(crate) struct Manager {
    pub dialog: Option<Dialog>,
    pub states: HashMap<Uuid, State>,
    pub skipped: usize,
    last_transport: HashMap<Uuid, Uuid>,
    ticker: Option<oneshot::Sender<()>>,
}

impl Manager {
    pub(super) fn new(profiles: &[super::Profile]) -> Self {
        Self {
            skipped: profiles
                .iter()
                .map(|profile| profile.connection.invalid_tunnels.len())
                .sum(),
            ..Self::default()
        }
    }

    pub(super) fn remove_connection(&mut self, connection: &Connection) {
        self.skipped -= connection.invalid_tunnels.len();
        self.reset(connection, false);
    }

    pub fn active_count(&self) -> usize {
        self.states.values().filter(|state| state.active()).count()
    }

    pub fn active(&self, rule: Uuid) -> bool {
        self.states.get(&rule).is_some_and(State::active)
    }

    pub fn needs_attention(&self, connection: &Connection) -> bool {
        !connection.invalid_tunnels.is_empty()
            || connection.tunnels.iter().any(|rule| {
                self.states
                    .get(&rule.id)
                    .is_some_and(State::needs_attention)
            })
    }

    pub(super) fn uses_transport(&self, id: Uuid) -> bool {
        self.states
            .values()
            .filter_map(State::handle)
            .any(|handle| !handle.stopping() && handle.transport_id() == id)
    }

    fn pending_test(&mut self, matches: impl FnOnce(&Probe) -> bool) -> Option<&mut TestStatus> {
        let status = &mut self.dialog.as_mut()?.test.as_mut()?.status;
        if let TestStatus::Running(probe) = status
            && matches(probe)
        {
            return Some(status);
        }
        None
    }

    pub(super) fn test_finished(&mut self, id: Uuid, result: Result<Duration, String>) {
        if let Some(status) = self.pending_test(|probe| probe.id == id) {
            *status = match result {
                Ok(elapsed) => TestStatus::Reached(elapsed),
                Err(error) => TestStatus::Failed(error),
            };
        }
    }

    pub(super) fn unverified_host(&mut self, id: Uuid) {
        if let Some(status) = self.pending_test(|probe| probe.uses_transport(id)) {
            *status = TestStatus::Unverified(
                tr("Verify the host key by opening the SSH connection, then test again.").into(),
            );
        }
    }

    pub(super) fn update(&mut self, update: Update) {
        let run = match &update {
            Update::Starting(run) | Update::Started(run) | Update::Finished(run, _) => *run,
        };
        let Some((&id, state)) = self
            .states
            .iter_mut()
            .find(|(_, state)| state.handle().is_some_and(|handle| handle.run == run))
        else {
            return;
        };
        match update {
            Update::Starting(_) | Update::Started(_) => {
                if let State::Active { phase, attempt, .. } = state {
                    if matches!(update, Update::Started(_)) {
                        *phase = Phase::Listening;
                        *attempt = 0;
                    } else {
                        *phase = Phase::Starting;
                    }
                }
            }
            Update::Finished(_, Err(error)) => *state = State::Failed(error),
            Update::Finished(_, Ok(())) => {
                self.states.remove(&id);
            }
        }
    }

    pub(super) fn disconnected(&mut self, id: Uuid, error: Option<&TransportError>) {
        if let Some(status) = self.pending_test(|probe| probe.uses_transport(id)) {
            *status = TestStatus::Unverified(error.map_or_else(
                || tr("SSH connection closed.").into(),
                |error| error.message.clone(),
            ));
        }
        self.last_transport.retain(|_, transport| *transport != id);
        self.states.retain(|_, state| {
            if let State::Active {
                handle,
                phase,
                attempt,
            } = state
                && handle.transport_id() == id
            {
                if handle.stopping() {
                    return false;
                }
                let reason = error
                    .map(|error| error.message.clone())
                    .unwrap_or_else(|| tr("SSH connection closed").into());
                // Only a previously established listener owns a retry loop.
                // Initial connection and bind failures need an explicit start.
                *state = if (*phase == Phase::Listening || *attempt > 0)
                    && error.is_none_or(|error| error.retryable)
                {
                    State::retry(reason, attempt.saturating_add(1))
                } else {
                    State::Failed(reason)
                };
            }
            true
        });
    }

    pub(super) fn reset(&mut self, connection: &Connection, resume: bool) {
        self.last_transport.remove(&connection.id);
        for rule in &connection.tunnels {
            if let Some(state) = self.states.remove(&rule.id)
                && resume
                && state.active()
                && !state.handle().is_some_and(Handle::stopping)
            {
                self.states
                    .insert(rule.id, State::retry(tr("Connection edited").into(), 1));
            }
        }
    }
}

impl Workspace {
    pub(super) fn start_profile_tunnels(&mut self, profile: usize, transport: Uuid) {
        let connection = &self.profiles[profile].connection;
        // A second shell on an existing transport must respect manual stops.
        if self.tunnels.last_transport.insert(connection.id, transport) == Some(transport) {
            return;
        }
        let rules: Vec<_> = connection
            .tunnels
            .iter()
            .filter(|rule| {
                rule.auto_start
                    || matches!(
                        self.tunnels.states.get(&rule.id),
                        Some(State::Reconnecting { .. })
                    )
            })
            .cloned()
            .collect();
        for rule in rules {
            self.start_tunnel(profile, rule);
        }
    }

    fn start_tunnel(&mut self, profile: usize, rule: Tunnel) {
        let id = rule.id;
        let attempt = match self.tunnels.states.get(&id) {
            Some(State::Active { .. }) => return,
            Some(State::Reconnecting { attempt, .. }) => *attempt,
            _ => 0,
        };
        let start = || {
            self.check_tunnel_port(profile, &rule)?;
            if let Some(tab) = self
                .sessions
                .values()
                .filter(|session| session.ssh_profile() == Some(profile) && session.is_connected())
                .find_map(|session| session.tab.as_ref())
            {
                return tab.start_tunnel(rule, self.events.clone());
            }
            let endpoint = self.profiles[profile].endpoint()?;
            let root = self
                .store
                .as_ref()
                .ok_or(tr("Configuration is unavailable"))?
                .root();
            runtime(&mut self.ssh, self.ssh_settings)?.start_tunnel(
                endpoint,
                root.to_owned(),
                self.events.clone(),
                rule,
            )
        };
        let state = match start() {
            Ok(handle) => State::Active {
                handle,
                phase: Phase::Connecting,
                attempt,
            },
            Err(error) => State::Failed(error),
        };
        self.tunnels.states.insert(id, state);
    }

    fn check_tunnel_port(&self, profile: usize, rule: &Tunnel) -> Result<(), String> {
        let remote = rule.kind == TunnelKind::Remote;
        let server = &self.profiles[profile].connection;
        for other in &self.profiles {
            let connection = &other.connection;
            // Local and SOCKS5 listeners share this PC. Remote listeners share
            // the SSH server's port space, even across different usernames.
            if remote
                && (server.port != connection.port
                    || !server.host.eq_ignore_ascii_case(&connection.host))
            {
                continue;
            }
            if let Some(owner) = connection.tunnels.iter().find(|other| {
                other.id != rule.id
                    && other.listen_port == rule.listen_port
                    && (other.kind == TunnelKind::Remote) == remote
                    && self.tunnels.active(other.id)
            }) {
                let side = if remote {
                    tr("SSH server")
                } else {
                    tr("Local")
                };
                return Err(tr_format!(
                    "{side} port {} is reserved by “{}” on “{}”. Stop that tunnel or choose another port.",
                    "{side}端口 {0} 已被连接“{2}”中的隧道“{1}”占用。请停止该隧道或选择其他端口。",
                    rule.listen_port,
                    owner.name,
                    connection.name
                ));
            }
        }
        Ok(())
    }

    pub fn tunnel_tick(&mut self) {
        if let Some(status) = self.tunnels.pending_test(Probe::expired) {
            *status = TestStatus::Failed(tr("Connection test timed out after 30 seconds.").into());
            self.sync_tunnel_stats();
        }
        let now = Instant::now();
        let due = |state: &State| matches!(state, State::Reconnecting { retry_at, .. } if *retry_at <= now);
        if !self.tunnels.states.values().any(due) {
            return;
        }
        // Resolve profiles at retry time. Removing a connection can renumber
        // all following profiles while the timer is sleeping.
        let mut pending = Vec::new();
        for (id, profile) in self.profiles.iter().enumerate() {
            for rule in &profile.connection.tunnels {
                if self.tunnels.states.get(&rule.id).is_some_and(due) {
                    pending.push((id, rule.clone()));
                }
            }
        }
        for (profile, rule) in pending {
            self.start_tunnel(profile, rule);
        }
        self.sync_tunnel_stats();
        self.refresh_close_prompt();
    }

    pub fn sync_tunnel_stats(&mut self) {
        let retrying = self
            .tunnels
            .states
            .values()
            .any(|state| matches!(state, State::Reconnecting { .. }));
        let visible = self.tunnels.dialog.as_ref().is_some_and(|dialog| {
            dialog.testing()
                || (dialog.draft.is_none()
                    && dialog.socks_test().is_none()
                    && dialog.deleting.is_none()
                    && self.profiles[dialog.profile]
                        .connection
                        .tunnels
                        .iter()
                        .any(|rule| self.tunnels.active(rule.id)))
        });
        if !visible && !retrying {
            self.tunnels.ticker = None;
        } else if self.tunnels.ticker.is_none()
            && let Some(runtime) = &self.ssh
        {
            self.tunnels.ticker = Some(runtime.watch_tunnels(self.events.clone()));
        }
    }

    fn run_tunnel_test(&mut self) {
        let Some(dialog) = &mut self.tunnels.dialog else {
            return;
        };
        let Some(test) = &mut dialog.test else { return };
        if test.running() {
            return;
        }
        let target = match test.target.address() {
            Ok(target) => target,
            Err(error) => {
                test.status = TestStatus::Failed(error);
                return;
            }
        };
        // Reverse forwarding dials the service from this PC. Local and
        // dynamic forwarding resolve and dial the destination on the SSH host.
        let start = || {
            let via_ssh = if test.kind == TunnelKind::Remote {
                None
            } else {
                let endpoint = self.profiles[dialog.profile].endpoint()?;
                let store = self
                    .store
                    .as_ref()
                    .ok_or(tr("Configuration is unavailable"))?;
                Some((endpoint, store.root().to_owned()))
            };
            runtime(&mut self.ssh, self.ssh_settings)?.test_tunnel(
                via_ssh,
                target,
                self.events.clone(),
            )
        };
        test.status = match start() {
            Ok(probe) => TestStatus::Running(probe),
            Err(error) => TestStatus::Unverified(error),
        };
    }

    fn save_tunnel_change(
        &mut self,
        profile: usize,
        replacement: Option<Tunnel>,
        id: Uuid,
    ) -> Result<(), String> {
        if self.tunnels.active(id) {
            return Err(tr("Stop this tunnel before changing it.").into());
        }
        let mut connection = self.profiles[profile].connection.clone();
        let rules = &mut connection.tunnels;
        match (rules.iter().position(|rule| rule.id == id), replacement) {
            (Some(index), Some(rule)) => rules[index] = rule,
            (None, Some(rule)) => rules.push(rule),
            (Some(index), None) => {
                rules.remove(index);
            }
            (None, None) => return Err(tr("This tunnel no longer exists.").into()),
        }
        self.persist(Some((Some(profile), &connection)))?;
        self.profiles[profile].connection = connection;
        self.tunnels.states.remove(&id);
        Ok(())
    }

    pub fn tunnel_action(&mut self, action: Action) -> Task<Message> {
        use Action::*;
        if !self.trust.is_empty() || self.close_prompt.is_some() {
            return Task::none();
        }
        if let Open(profile) = action {
            if !self.can_manage_tree() || self.profiles.is_empty() {
                return Task::none();
            }
            let profile = profile
                .or_else(|| {
                    self.profiles
                        .iter()
                        .position(|profile| self.tunnels.needs_attention(&profile.connection))
                })
                .or_else(|| {
                    self.active_profile()
                        .filter(|&id| !self.profiles[id].connection.tunnels.is_empty())
                })
                .or_else(|| {
                    self.profiles.iter().position(|p| {
                        p.connection
                            .tunnels
                            .iter()
                            .any(|rule| self.tunnels.states.contains_key(&rule.id))
                    })
                })
                .or_else(|| self.active_profile())
                .unwrap_or(0);
            if profile >= self.profiles.len() {
                return Task::none();
            }
            self.terminal_focused = false;
            self.dismiss_terminal_completion();
            self.sidebar_group_hover = None;
            self.filter_menu_open = false;
            self.tunnels.dialog = Some(Dialog::new(profile));
            self.sync_tunnel_stats();
            return operation::focus(crate::TERMINAL_FOCUS);
        }
        let Some(dialog) = &mut self.tunnels.dialog else {
            return Task::none();
        };
        let profile = dialog.profile;
        let connection = &self.profiles[profile].connection;
        let find = |id| connection.tunnels.iter().find(|rule| rule.id == id);
        dialog.error = None;
        match action {
            Open(_) => unreachable!(),
            Cancel => {
                let socks = dialog.socks_test().is_some();
                dialog.test = None;
                if !socks && dialog.draft.take().is_none() && dialog.deleting.take().is_none() {
                    self.tunnels.dialog = None;
                    self.sync_tunnel_stats();
                    return self.focus_terminal();
                }
            }
            Select(id) if id < self.profiles.len() => *dialog = Dialog::new(id),
            Test(rule) if !dialog.testing() && dialog.deleting.is_none() => {
                let (kind, target) = match (rule, &dialog.draft) {
                    (None, Some(draft)) => (draft.kind, draft.target.clone()),
                    (Some(id), None) => {
                        let Some(saved) = find(id) else {
                            return Task::none();
                        };
                        (saved.kind, Target::from_rule(Some(saved)))
                    }
                    _ => return Task::none(),
                };
                let dynamic = kind == TunnelKind::Dynamic;
                dialog.test = Some(ConnectionTest {
                    rule,
                    kind,
                    target: if dynamic { Target::default() } else { target },
                    status: TestStatus::Idle,
                });
                if dynamic {
                    self.sync_tunnel_stats();
                    return operation::focus(Field::Host.id());
                }
                self.run_tunnel_test();
            }
            RunTest if dialog.socks_test().is_some() => self.run_tunnel_test(),
            CancelTest => {
                if let Some(test) = &mut dialog.test {
                    test.status = TestStatus::Idle;
                }
            }
            Add | Edit(_) => {
                let rule = if let Edit(id) = action {
                    let Some(rule) = find(id) else {
                        return Task::none();
                    };
                    if self.tunnels.states.get(&id).is_some_and(State::active) {
                        return Task::none();
                    }
                    Some(rule)
                } else {
                    None
                };
                dialog.test = None;
                dialog.draft = Some(Draft::new(rule));
                self.sync_tunnel_stats();
                return operation::focus(Field::Name.id());
            }
            Change(field, value) => {
                if let Some(test) = &mut dialog.test
                    && test.kind == TunnelKind::Dynamic
                {
                    test.status = TestStatus::Idle;
                    match field {
                        Field::Host => test.target.host = value,
                        Field::Port => test.target.port = value,
                        _ => {}
                    }
                } else if let Some(draft) = &mut dialog.draft {
                    if matches!(field, Field::Host | Field::Port) {
                        dialog.test = None;
                    }
                    match field {
                        Field::Name => draft.name = value,
                        Field::Listen => draft.listen = value,
                        Field::Host => draft.target.host = value,
                        Field::Port => draft.target.port = value,
                    }
                }
            }
            Kind(kind) => {
                if let Some(draft) = &mut dialog.draft {
                    if kind != draft.kind {
                        dialog.test = None;
                    }
                    draft.kind = kind;
                    if kind == TunnelKind::Dynamic && draft.listen.is_empty() {
                        draft.listen = "1080".into();
                    }
                }
            }
            AutoStart(value) => {
                if let Some(draft) = &mut dialog.draft {
                    draft.auto_start = value;
                }
            }
            Save { start } if !dialog.testing() && dialog.socks_test().is_none() => {
                let Some(draft) = &dialog.draft else {
                    return Task::none();
                };
                let result = draft.rule().and_then(|rule| {
                    self.save_tunnel_change(profile, Some(rule.clone()), rule.id)?;
                    if start {
                        self.start_tunnel(profile, rule);
                    }
                    Ok(())
                });
                let dialog = self.tunnels.dialog.as_mut().unwrap();
                match result {
                    Ok(()) => *dialog = Dialog::new(profile),
                    Err(error) => dialog.error = Some(error),
                }
            }
            Delete(id) if find(id).is_some() => {
                dialog.test = None;
                dialog.deleting = Some(id);
            }
            ConfirmDelete => {
                if let Some(id) = dialog.deleting {
                    let result = self.save_tunnel_change(profile, None, id);
                    let dialog = self.tunnels.dialog.as_mut().unwrap();
                    match result {
                        Ok(()) => *dialog = Dialog::new(profile),
                        Err(error) => dialog.error = Some(error),
                    }
                }
            }
            Start(id) => {
                if let Some(rule) = find(id) {
                    self.start_tunnel(profile, rule.clone());
                }
            }
            Stop(id) if find(id).is_some() => {
                if let Some(State::Active { handle, phase, .. }) = self.tunnels.states.get_mut(&id)
                    && *phase != Phase::Connecting
                {
                    handle.stop();
                } else {
                    self.tunnels.states.remove(&id);
                }
            }
            Copy(id) => {
                if let Some(rule) = find(id) {
                    return iced::clipboard::write(rule.listener());
                }
            }
            _ => {}
        }
        self.sync_tunnel_stats();
        Task::none()
    }
}
