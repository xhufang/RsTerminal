use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

use iced::Task;
use tokio::sync::oneshot;
use uuid::Uuid;

use super::file_menu::FileTarget;
use super::{Session, Workspace};
use crate::Message;
use crate::files::{
    self, Conflict, ConflictChoice, DestinationChange, DownloadDestination, FileOperation,
    TransferPath, TransferProgress, TransferRequest,
};
use crate::i18n::tr;
use crate::ssh::Tab;

const HISTORY_LIMIT: usize = 200;
const SESSION_CLOSED: &str = "SSH session closed. Check the destination before retrying.";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum TransferFilter {
    #[default]
    All,
    Active,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum TransferAction {
    Open,
    Close,
    Cancel(Uuid),
    Retry(Uuid, Option<Uuid>),
    Dismiss(Uuid),
    Details(Uuid),
    Filter(TransferFilter),
    ApplyAll(Uuid, bool),
    Choose(Uuid, ConflictChoice),
    ClearCompleted,
    #[cfg(windows)]
    ShowFolder(Uuid),
    #[cfg(windows)]
    FolderOpened(bool),
}

pub(crate) enum TransferState {
    Queued(&'static str),
    Running {
        lease: crate::ssh::TransferLease,
        dispatched: bool,
        cancel: Option<oneshot::Sender<()>>,
        conflict: Option<Conflict>,
        apply_all: bool,
        // Reservations expire with this attempt, including on disconnect.
        reserved_remote: Vec<Vec<u8>>,
        reserved_local: Vec<PathBuf>,
    },
    Completed(files::FileNotice),
    Failed(String),
    Canceled,
}

pub(crate) enum TransferKind {
    Upload(Vec<PathBuf>),
    Download(DownloadDestination),
}

pub(crate) struct Transfer {
    pub id: Uuid,
    pub host: String,
    pub title: TransferTitle,
    pub progress: TransferProgress,
    pub state: TransferState,
    pub kind: TransferKind,
    // Capture at enqueue time. Changing settings cannot authorize an overwrite
    // for a transfer that was already queued.
    conflict_policy: Option<ConflictChoice>,
    destinations: HashMap<usize, DestinationChange>,
    published: Vec<usize>,
    skipped: usize,
    session: usize,
    target: FileTarget,
    transport: Uuid,
    server: (String, u16),
    user: String,
    remote: Vec<Vec<u8>>,
    local: Vec<PathBuf>,
}

pub(crate) enum TransferTitle {
    Item(String),
    Count(usize),
}

impl Transfer {
    pub fn uploading(&self) -> bool {
        matches!(self.kind, TransferKind::Upload(_))
    }

    pub fn conflict(&self) -> Option<&Conflict> {
        match &self.state {
            TransferState::Running {
                conflict,
                cancel: Some(_),
                ..
            } => conflict.as_ref(),
            _ => None,
        }
    }

    pub fn paths(&self) -> (String, String) {
        let mut from = String::new();
        let mut to = String::new();
        let mut append = |index: usize, source: &str, destination: &str| {
            if index > 0 {
                from.push('\n');
                to.push('\n');
            }
            from.push_str(source);
            if self.published.binary_search(&index).is_ok() {
                to.push_str(tr("Completed · "));
            }
            to.push_str(match self.destinations.get(&index) {
                Some(DestinationChange::Renamed(path)) => path,
                Some(DestinationChange::Skipped) => tr("Skipped"),
                None => destination,
            });
        };
        match &self.kind {
            TransferKind::Upload(sources) => {
                let directory = self.target.upload_directory();
                for (index, source) in sources.iter().enumerate() {
                    let name = source.file_name().unwrap_or_default().to_string_lossy();
                    let output = files::join(&directory, name.as_bytes());
                    append(
                        index,
                        &source.to_string_lossy(),
                        &files::path_label(&output),
                    );
                }
            }
            TransferKind::Download(destination) => {
                for (index, item) in self.target.items.iter().enumerate() {
                    let remote = files::join(&self.target.parent, &item.name);
                    let local = match destination {
                        DownloadDestination::IntoDirectory(path) => {
                            path.join(String::from_utf8_lossy(&item.name).as_ref())
                        }
                        DownloadDestination::SaveAs(path) => path.clone(),
                    };
                    append(index, &files::path_label(&remote), &local.to_string_lossy());
                }
            }
        }
        (from, to)
    }

    fn same_server(&self, tab: &Tab) -> bool {
        let (host, port) = tab.server();
        self.server.1 == port && self.server.0.eq_ignore_ascii_case(host)
    }

    pub fn compatible_tab<'a>(&self, session: &'a Session) -> Option<&'a Tab> {
        let tab = session.tab.as_ref()?;
        (session.is_connected() && self.same_server(tab) && self.user == tab.user()).then_some(tab)
    }

    fn session_tab<'a>(&self, sessions: &'a HashMap<usize, Session>) -> Option<&'a Tab> {
        self.compatible_tab(sessions.get(&self.session)?)
    }

    fn original_tab<'a>(&self, sessions: &'a HashMap<usize, Session>) -> Option<&'a Tab> {
        self.session_tab(sessions)
            .filter(|tab| tab.id == self.target.tab)
    }

    pub fn remaining(&self) -> usize {
        let count = match &self.kind {
            TransferKind::Upload(sources) => sources.len(),
            TransferKind::Download(_) => self.target.items.len(),
        };
        count.saturating_sub(self.published.len() + self.skipped)
    }

    pub fn partial(&self) -> bool {
        !self.published.is_empty() || self.skipped != 0
    }

    fn retain_unfinished(&mut self) {
        // Preserve selection order. A retry gets a fresh policy, without the
        // previous attempt's one-off choices.
        let mut index = 0;
        let mut unfinished = || {
            let keep = self.published.binary_search(&index).is_err()
                && !matches!(
                    self.destinations.get(&index),
                    Some(DestinationChange::Skipped)
                );
            index += 1;
            keep
        };
        match &mut self.kind {
            TransferKind::Upload(sources) => sources.retain(|_| unfinished()),
            TransferKind::Download(_) => self.target.items.retain(|_| unfinished()),
        }
    }

    fn uses_remote(&self, key: &[u8]) -> bool {
        overlaps_remote(&self.remote, key)
            || matches!(&self.state, TransferState::Running { reserved_remote, .. }
                if overlaps_remote(reserved_remote, key))
    }

    fn uses_local(&self, key: &Path) -> bool {
        overlaps_local(&self.local, key)
            || matches!(&self.state, TransferState::Running { reserved_local, .. }
                if overlaps_local(reserved_local, key))
    }

    fn blocks_reservation(&self, tab: &Tab, path: &TransferPath) -> bool {
        // A queued parent already waits for this transfer. Letting it claim
        // every sibling name would exhaust all Keep Both candidates.
        let queued = matches!(self.state, TransferState::Queued(_));
        match path {
            TransferPath::Remote(_) if !self.same_server(tab) => false,
            TransferPath::Remote(key) if queued => remote_at_or_below(&self.remote, key),
            TransferPath::Local(key) if queued => local_at_or_below(&self.local, key),
            TransferPath::Remote(key) => self.uses_remote(key),
            TransferPath::Local(key) => self.uses_local(key),
        }
    }

    fn blocked_by(&self, running: &Self) -> Option<&'static str> {
        if self.transport == running.transport {
            return Some("Waiting for another transfer on this SSH connection");
        }
        if self.server == running.server
            && (self.uploading() || running.uploading())
            && self.remote.iter().any(|path| running.uses_remote(path))
        {
            return Some("Waiting for a remote path in use");
        }
        // A local upload source may also be the destination of another download.
        ((!self.uploading() || !running.uploading())
            && self.local.iter().any(|path| running.uses_local(path)))
        .then_some("Waiting for a local path in use")
    }

    fn start(&mut self, tab: &Tab) {
        let operation = match &self.kind {
            TransferKind::Download(destination) => {
                FileOperation::Download(destination.clone(), self.conflict_policy)
            }
            TransferKind::Upload(sources) => {
                FileOperation::Upload(sources.clone(), self.conflict_policy)
            }
        };
        self.state = match tab.operate_on_files(
            self.id,
            self.target.parent.clone(),
            self.target.items.clone(),
            operation,
        ) {
            Ok(cancel) => TransferState::Running {
                lease: tab.transfer_lease(),
                dispatched: false,
                cancel: Some(cancel),
                conflict: None,
                apply_all: false,
                reserved_remote: Vec::new(),
                reserved_local: Vec::new(),
            },
            Err(error) => TransferState::Failed(error),
        };
    }

    fn cancel(&mut self) {
        match &mut self.state {
            TransferState::Queued(_) => self.state = TransferState::Canceled,
            TransferState::Running { cancel, .. } => {
                if let Some(cancel) = cancel.take() {
                    let _ = cancel.send(());
                }
            }
            _ => {}
        }
    }
}

impl FileTarget {
    fn upload_directory(&self) -> Vec<u8> {
        self.items.first().map_or_else(
            || self.parent.clone(),
            |item| files::join(&self.parent, &item.name),
        )
    }
}

// Compare whole components, including when a move destination contains "." or "..".
pub(super) fn remote_key(path: &[u8]) -> Vec<u8> {
    let mut components = Vec::new();
    for part in path.split(|&byte| byte == b'/') {
        match part {
            b"" | b"." => {}
            b".." => {
                components.pop();
            }
            _ => components.push(part),
        }
    }
    // Trailing separators distinguish /srv/app/ from /srv/app-old/.
    let mut key = vec![b'/'];
    for part in components {
        key.extend_from_slice(part);
        key.push(b'/');
    }
    key
}

fn remote_at_or_below(sorted: &[Vec<u8>], key: &[u8]) -> bool {
    let index = sorted.partition_point(|p| p.as_slice() < key);
    sorted.get(index).is_some_and(|p| p.starts_with(key))
}

fn overlaps_remote(sorted: &[Vec<u8>], key: &[u8]) -> bool {
    if sorted.is_empty() {
        return false;
    }
    remote_at_or_below(sorted, key)
        || key.iter().enumerate().any(|(end, &b)| {
            b == b'/'
                && sorted
                    .binary_search_by(|p| p.as_slice().cmp(&key[..=end]))
                    .is_ok()
        })
}

fn local_key(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(files::local_path_label(path).to_lowercase())
    }
    #[cfg(not(windows))]
    path.to_owned()
}

fn local_at_or_below(sorted: &[PathBuf], key: &Path) -> bool {
    let index = sorted.partition_point(|p| p.as_path() < key);
    sorted.get(index).is_some_and(|p| p.starts_with(key))
}

fn overlaps_local(sorted: &[PathBuf], key: &Path) -> bool {
    if sorted.is_empty() {
        return false;
    }
    local_at_or_below(sorted, key)
        || key
            .ancestors()
            .any(|parent| sorted.binary_search_by(|p| p.as_path().cmp(parent)).is_ok())
}

fn update_reservation<T: Ord>(paths: &mut Vec<T>, key: T, reserve: bool) -> bool {
    match (reserve, paths.binary_search(&key)) {
        (true, Err(index)) => paths.insert(index, key),
        (false, Ok(index)) => {
            paths.remove(index);
        }
        _ => return false,
    }
    true
}

fn changing(sessions: &HashMap<usize, Session>, tab: &Tab, key: &[u8]) -> bool {
    let (host, port) = tab.server();
    sessions.values().any(|session| {
        session.files.changing()
            && session.tab.as_ref().is_some_and(|other| {
                let (other_host, other_port) = other.server();
                port == other_port && host.eq_ignore_ascii_case(other_host)
            })
            && session
                .files
                .changes
                .values()
                .any(|change| overlaps_remote(&change.paths, key))
    })
}

pub(crate) struct TransferManager {
    max_running: usize,
    pub open: bool,
    pub filter: TransferFilter,
    pub details: Option<Uuid>,
    pub retry_for: Option<Uuid>,
    pub active: Vec<Transfer>,
    pub history: VecDeque<Transfer>,
    pub new_failures: usize,
    pub new_completions: usize,
    pub notice: Option<String>,
}

impl TransferManager {
    pub(super) fn new(limit: u8) -> Self {
        Self {
            max_running: usize::from(limit),
            open: false,
            filter: TransferFilter::All,
            details: None,
            retry_for: None,
            active: Vec::new(),
            history: VecDeque::new(),
            new_failures: 0,
            new_completions: 0,
            notice: None,
        }
    }

    pub(super) fn set_limit(&mut self, limit: u8, sessions: &HashMap<usize, Session>) {
        self.max_running = usize::from(limit);
        // A lower limit only delays queued work. Never interrupt active transfers.
        self.schedule(sessions);
    }

    pub fn visible(&self) -> bool {
        !self.active.is_empty() || !self.history.is_empty()
    }

    fn archive(&mut self, mut task: Transfer) {
        // Retry rebuilds the indexes from the original sources and destination.
        task.remote = Vec::new();
        task.local = Vec::new();
        match &task.state {
            TransferState::Completed(_) if !self.open => self.new_completions += 1,
            TransferState::Failed(_) if !self.open => self.new_failures += 1,
            _ => {}
        }
        if self.history.len() == HISTORY_LIMIT {
            // Prefer retiring successful records over losing a retryable task.
            let index = self
                .history
                .iter()
                .position(|entry| matches!(entry.state, TransferState::Completed(_)))
                .unwrap_or(0);
            self.remove_history(index);
        }
        self.history.push_back(task);
    }

    fn remove_history(&mut self, index: usize) -> Option<Transfer> {
        let task = self.history.remove(index)?;
        self.details = self.details.filter(|&id| id != task.id);
        self.retry_for = self.retry_for.filter(|&id| id != task.id);
        Some(task)
    }

    pub(super) fn has_tasks(&self, tab: Uuid) -> bool {
        self.active.iter().any(|task| task.target.tab == tab)
    }

    pub(super) fn busy(
        &self,
        sessions: &HashMap<usize, Session>,
        tab: &Tab,
        paths: &[Vec<u8>],
    ) -> bool {
        paths.iter().any(|path| {
            let key = remote_key(path);
            changing(sessions, tab, &key)
                || self
                    .active
                    .iter()
                    .any(|task| task.same_server(tab) && task.uses_remote(&key))
        })
    }

    pub(super) fn schedule(&mut self, sessions: &HashMap<usize, Session>) {
        // Compare queued paths only with the small set of running transfers.
        // Defer removals so these indices stay valid for the entire pass.
        let mut running = Vec::with_capacity(self.max_running);
        for (index, task) in self.active.iter().enumerate() {
            if matches!(task.state, TransferState::Running { .. }) {
                running.push(index);
            }
        }
        let mut failed = Vec::new();
        for index in 0..self.active.len() {
            let task = &self.active[index];
            if !matches!(task.state, TransferState::Queued(_)) {
                continue;
            }
            let Some(tab) = task.original_tab(sessions) else {
                self.active[index].state = TransferState::Failed(tr(SESSION_CLOSED).into());
                failed.push(index);
                continue;
            };
            let waiting = if running.len() >= self.max_running {
                Some("Waiting for a free transfer slot")
            } else {
                running
                    .iter()
                    .find_map(|&other| task.blocked_by(&self.active[other]))
                    .or_else(|| {
                        task.remote
                            .iter()
                            .any(|path| changing(sessions, tab, path))
                            .then_some("Waiting for a remote file operation")
                    })
            };
            if let Some(reason) = waiting {
                self.active[index].state = TransferState::Queued(reason);
                continue;
            }
            self.active[index].start(tab);
            if matches!(self.active[index].state, TransferState::Failed(_)) {
                failed.push(index);
            } else {
                running.push(index);
            }
        }
        for index in failed.into_iter().rev() {
            let task = self.active.remove(index);
            self.archive(task);
        }
    }

    pub(super) fn check_connections(
        &mut self,
        sessions: &HashMap<usize, Session>,
        closed_transport: Option<Uuid>,
    ) {
        for index in (0..self.active.len()).rev() {
            let task = &self.active[index];
            if task.original_tab(sessions).is_none() {
                // Only TransportClosed is ordered after all Started events.
                // A shell may close while Started is still in the UI queue.
                if let TransferState::Running { dispatched, .. } = &task.state
                    && (*dispatched || closed_transport != Some(task.transport))
                {
                    self.active[index].cancel();
                } else {
                    let mut task = self.active.remove(index);
                    task.state = TransferState::Failed(tr(SESSION_CLOSED).into());
                    self.archive(task);
                }
            }
        }
        self.schedule(sessions);
    }

    fn running(&mut self, tab: Uuid, id: Uuid) -> Option<&mut Transfer> {
        self.active.iter_mut().find(|task| {
            task.id == id
                && task.target.tab == tab
                && matches!(task.state, TransferState::Running { .. })
        })
    }

    pub(super) fn progress(&mut self, tab: Uuid, id: Uuid, progress: TransferProgress) {
        if let Some(task) = self.running(tab, id) {
            task.progress = progress;
        }
    }

    pub(super) fn request(
        &mut self,
        tab: Uuid,
        id: Uuid,
        request: TransferRequest,
        sessions: &HashMap<usize, Session>,
    ) {
        // Dropping the reply interrupts a stale or canceled attempt.
        let Some(index) = self
            .active
            .iter()
            .position(|task| task.id == id && task.target.tab == tab)
        else {
            return;
        };
        let task = &mut self.active[index];
        let TransferState::Running {
            dispatched,
            cancel,
            conflict,
            apply_all,
            ..
        } = &mut task.state
        else {
            return;
        };
        let (path, reply) = match request {
            // Dispatch may be reported after the user requested cancellation.
            TransferRequest::Started => {
                *dispatched = true;
                return;
            }
            TransferRequest::Destinations(changes) => {
                task.skipped += changes
                    .values()
                    .filter(|change| matches!(change, DestinationChange::Skipped))
                    .count();
                task.destinations.extend(changes);
                return;
            }
            TransferRequest::Published(indices) => {
                task.published = indices;
                return;
            }
            _ if cancel.is_none() => return,
            TransferRequest::Prompt(prompt) => {
                *conflict = Some(prompt);
                *apply_all = false;
                return;
            }
            TransferRequest::Reserve(path, reply) => (path, Some(reply)),
            TransferRequest::Release(path) => (path, None),
        };
        let Some(tab) = task
            .session_tab(sessions)
            .filter(|current| current.id == tab)
        else {
            return;
        };
        let key = match path {
            TransferPath::Remote(path) if task.uploading() => {
                TransferPath::Remote(remote_key(&path))
            }
            TransferPath::Local(path) if !task.uploading() => TransferPath::Local(local_key(&path)),
            _ => return,
        };
        // Check and insert in one workspace update, before acknowledging the worker.
        if let Some(reply) = &reply {
            let in_use =
                matches!(&key, TransferPath::Remote(path) if changing(sessions, tab, path));
            if in_use
                || self
                    .active
                    .iter()
                    .any(|other| other.blocks_reservation(tab, &key))
            {
                let _ = reply.send(false);
                return;
            }
        }
        let TransferState::Running {
            reserved_remote,
            reserved_local,
            ..
        } = &mut self.active[index].state
        else {
            return;
        };
        let changed = match key {
            TransferPath::Remote(key) => update_reservation(reserved_remote, key, reply.is_some()),
            TransferPath::Local(key) => update_reservation(reserved_local, key, reply.is_some()),
        };
        if let Some(reply) = reply {
            let _ = reply.send(changed);
        } else if changed {
            self.schedule(sessions);
        }
    }

    pub(super) fn finish(
        &mut self,
        tab: Uuid,
        id: Uuid,
        result: Option<&Result<files::FileNotice, String>>,
        sessions: &mut HashMap<usize, Session>,
    ) -> bool {
        let Some(index) = self
            .active
            .iter()
            .position(|task| task.id == id && task.target.tab == tab)
        else {
            return false;
        };
        let mut task = self.active.remove(index);
        let canceling = matches!(task.state, TransferState::Running { cancel: None, .. });
        let disconnected = task.original_tab(sessions).is_none()
            || matches!(&task.state, TransferState::Running { lease, .. } if lease.closed());
        task.state = match result {
            Some(Ok(notice)) => TransferState::Completed(notice.clone()),
            Some(Err(error)) => TransferState::Failed(error.clone()),
            None if disconnected => TransferState::Failed(tr(SESSION_CLOSED).into()),
            None if canceling => TransferState::Canceled,
            None => TransferState::Failed(tr("Transfer interrupted").into()),
        };
        if task.uploading() {
            let directory = task.target.upload_directory();
            for session in sessions.values_mut() {
                if let Some(tab) = &session.tab
                    && task.same_server(tab)
                {
                    session.files.refresh_directory(tab, &directory);
                }
            }
        }
        self.archive(task);
        self.schedule(sessions);
        true
    }
}

impl Workspace {
    pub(super) fn enqueue_transfer(&mut self, target: FileTarget, kind: TransferKind) {
        let Some((&session, tab)) = self.sessions.iter().find_map(|(id, session)| {
            session
                .tab
                .as_ref()
                .filter(|tab| tab.id == target.tab && session.is_connected())
                .map(|tab| (id, tab))
        }) else {
            return;
        };

        let (title, mut remote, mut local) = match &kind {
            TransferKind::Upload(sources) => {
                let directory = target.upload_directory();
                let title = match sources.as_slice() {
                    [path] => TransferTitle::Item(
                        path.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                    ),
                    _ => TransferTitle::Count(sources.len()),
                };
                let remote = sources
                    .iter()
                    .filter_map(|path| path.file_name())
                    .map(|name| {
                        remote_key(&files::join(&directory, name.to_string_lossy().as_bytes()))
                    })
                    .collect::<Vec<_>>();
                (
                    title,
                    remote,
                    sources
                        .iter()
                        .map(|path| local_key(path))
                        .collect::<Vec<_>>(),
                )
            }
            TransferKind::Download(destination) => {
                let title = match target.items.as_slice() {
                    [item] => TransferTitle::Item(files::path_label(&item.name)),
                    items => TransferTitle::Count(items.len()),
                };
                let remote = target
                    .items
                    .iter()
                    .map(|item| remote_key(&files::join(&target.parent, &item.name)))
                    .collect();
                let local = match destination {
                    DownloadDestination::SaveAs(path) => vec![local_key(path)],
                    DownloadDestination::IntoDirectory(directory) => target
                        .items
                        .iter()
                        .map(|item| {
                            local_key(&directory.join(String::from_utf8_lossy(&item.name).as_ref()))
                        })
                        .collect(),
                };
                (title, remote, local)
            }
        };
        remote.sort_unstable();
        local.sort_unstable();
        let (host, port) = tab.server();
        self.transfers.active.push(Transfer {
            id: Uuid::new_v4(),
            host: self.pane_label(session),
            title,
            progress: TransferProgress::default(),
            state: TransferState::Queued("Waiting for a free transfer slot"),
            kind,
            conflict_policy: self.sftp_settings.conflict,
            destinations: HashMap::new(),
            published: Vec::new(),
            skipped: 0,
            session,
            target,
            transport: tab.transport_id(),
            server: (host.to_ascii_lowercase(), port),
            user: tab.user().to_owned(),
            remote,
            local,
        });
        self.transfers.schedule(&self.sessions);
    }

    pub fn transfer_action(&mut self, action: TransferAction) -> Task<Message> {
        use TransferAction::*;
        if !self.trust.is_empty() || self.close_prompt.is_some() {
            return Task::none();
        }
        let manager = &mut self.transfers;
        match action {
            Open => {
                manager.open = true;
                manager.new_failures = 0;
                manager.new_completions = 0;
                manager.filter = TransferFilter::All;
                self.terminal_focused = false;
                self.dismiss_terminal_completion();
                return iced::widget::operation::focus(crate::TERMINAL_FOCUS);
            }
            Close => {
                manager.open = false;
                manager.retry_for = None;
                manager.notice = None;
                self.terminal_focused = self.active.is_some() && self.remote_editor.is_none();
                return self.focus_after_file_dialog();
            }
            #[cfg(windows)]
            FolderOpened(success) => {
                if !success {
                    manager.notice = Some(tr("Could not open the download folder.").into());
                }
            }
            _ if !manager.open => return Task::none(),
            ClearCompleted => {
                manager
                    .history
                    .retain(|task| !matches!(task.state, TransferState::Completed(_)));
                manager.details = manager.details.filter(|id| {
                    manager
                        .active
                        .iter()
                        .chain(&manager.history)
                        .any(|task| task.id == *id)
                });
                manager.notice = None;
            }
            Dismiss(id) => {
                if let Some(index) = manager.history.iter().position(|task| task.id == id) {
                    manager.remove_history(index);
                }
            }
            Filter(filter) => {
                manager.filter = filter;
                manager.retry_for = None;
                return crate::view::scroll_transfers_to_top();
            }
            Details(id) => {
                manager.details = (manager.details != Some(id)).then_some(id);
            }
            Cancel(id) => {
                if let Some(index) = manager.active.iter().position(|task| task.id == id) {
                    manager.active[index].cancel();
                    if matches!(manager.active[index].state, TransferState::Canceled) {
                        let canceled = manager.active.remove(index);
                        manager.archive(canceled);
                        manager.schedule(&self.sessions);
                    }
                }
            }
            Retry(id, selected) => {
                let Some(index) = manager.history.iter().position(|task| {
                    task.id == id
                        && matches!(
                            task.state,
                            TransferState::Failed(_) | TransferState::Canceled
                        )
                }) else {
                    return Task::none();
                };
                let previous = &manager.history[index];
                if previous.remaining() == 0 {
                    return Task::none();
                }
                let tab = match selected {
                    None => previous.session_tab(&self.sessions),
                    Some(tab) if manager.retry_for == Some(id) => self
                        .sessions
                        .values()
                        .filter_map(|session| previous.compatible_tab(session))
                        .find(|current| current.id == tab),
                    Some(_) => return Task::none(),
                };
                let Some(tab) = tab else {
                    manager.retry_for = Some(id);
                    return Task::none();
                };
                let Some(mut task) = manager.remove_history(index) else {
                    return Task::none();
                };
                task.retain_unfinished();
                task.target.tab = tab.id;
                manager.retry_for = None;
                manager.notice = None;
                manager.filter = TransferFilter::All;
                self.enqueue_transfer(task.target, task.kind);
                return crate::view::scroll_transfers_to_top();
            }
            ApplyAll(id, _) | Choose(id, _) => {
                // A delayed click must never answer the next conflict in this batch.
                if let Some(task) = manager
                    .active
                    .iter_mut()
                    .find(|task| task.conflict().is_some_and(|prompt| prompt.id == id))
                    && let TransferState::Running {
                        conflict,
                        apply_all,
                        ..
                    } = &mut task.state
                {
                    match action {
                        ApplyAll(_, value) => *apply_all = value,
                        Choose(_, choice) => {
                            if let Some(prompt) = conflict.take() {
                                let _ = prompt.reply.send((choice, *apply_all));
                            }
                        }
                        _ => unreachable!(),
                    }
                }
            }
            #[cfg(windows)]
            ShowFolder(id) => {
                if let Some(task) = manager.history.iter().find(|task| task.id == id)
                    && let TransferState::Completed(_) = task.state
                    && let TransferKind::Download(destination) = &task.kind
                {
                    let folder = match destination {
                        DownloadDestination::SaveAs(path) => path.parent(),
                        DownloadDestination::IntoDirectory(path) => Some(path.as_path()),
                    };
                    if let Some(folder) = folder {
                        return Task::perform(
                            crate::file_dialog::open_folder(folder.to_owned()),
                            |ok| Message::Transfer(FolderOpened(ok)),
                        );
                    }
                }
            }
        }
        Task::none()
    }
}
