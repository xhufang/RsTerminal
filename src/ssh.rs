pub(crate) mod tunnels;

use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use iced::futures::channel::mpsc as ui;
use russh::client::{self, Handler};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate, load_secret_key};
use russh::{Channel, ChannelMsg, Disconnect};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::AbortHandle;
use tokio::time::timeout;
use uuid::Uuid;

use crate::files::{
    self, BrowseResult, FileItem, FileOperation, RemoteFileOperation, RemoteFileResult, Sftp,
    TransferProgress,
};
use crate::i18n::{tr, tr_format};
use crate::model::Password;
use crate::storage::{self, Auth, SshSettings, authority};
use crate::terminal::{HistorySource, Input, Size, Terminal};

// One workspace owns all SSH and SFTP workers. Each operation snapshots its
// deadline when it starts, including operations on already open connections.
static TIMEOUT_SECONDS: AtomicUsize = AtomicUsize::new(12);

pub(crate) fn set_network_timeout(seconds: usize) {
    TIMEOUT_SECONDS.store(seconds, Ordering::Relaxed);
}

pub(crate) fn network_timeout() -> Duration {
    Duration::from_secs(TIMEOUT_SECONDS.load(Ordering::Relaxed) as u64)
}

const TRUST_TIMEOUT: Duration = Duration::from_secs(90);
const TERM: &str = "xterm-256color";
pub(crate) const MAX_INPUT_BYTES: usize = 64 * 1024;

type Error = Box<dyn std::error::Error + Send + Sync>;
type Session = client::Handle<VerifyHost>;
type Shell = Channel<client::Msg>;
type ChannelReply = oneshot::Sender<Result<Shell, Error>>;
pub(crate) type Events = ui::UnboundedSender<Event>;

#[derive(Debug, Clone)]
pub(crate) enum Event {
    Verify(TrustPrompt),
    TestFinished(Uuid, Result<(), String>),
    TransportClosed(Uuid, Result<(), TransportError>),
    Tunnel(tunnels::Update),
    TunnelTested(Uuid, Result<Duration, String>),
    TunnelTick,
    Reconnect(usize, Uuid),
    Ready(Uuid),
    Redraw(Uuid),
    CommandHistoryChanged(HistorySource),
    CommandHistoryCleanupDone,
    PasteSetupTimedOut(Uuid, Uuid),
    Directory(Uuid, Uuid, Result<BrowseResult, String>),
    DirectoryCreated(Uuid, Uuid, Result<(), String>),
    TransferProgress(Uuid, Uuid, Arc<Mutex<Option<TransferProgress>>>),
    TransferRequest(Uuid, Uuid, files::TransferRequest),
    TransferCanceled(Uuid, Uuid),
    FileOperationFinished(Uuid, Uuid, Result<files::FileNotice, String>),
    RemoteFileEdited(Uuid, Uuid, Result<RemoteFileResult, String>),
    Closed(Uuid, Result<(), TransportError>),
}

#[derive(Debug, Clone)]
pub(crate) struct TransportError {
    pub message: String,
    pub retryable: bool,
}

impl TransportError {
    fn network(error: impl ToString) -> Self {
        Self {
            message: error.to_string(),
            retryable: true,
        }
    }

    // A host-key decision, a bad credential or an incompatible SSH server
    // requires user action. Only retry identifiable network failures.
    fn ssh(error: Error) -> Self {
        let retryable = matches!(
            error.downcast_ref::<russh::Error>(),
            Some(
                russh::Error::IO(_)
                    | russh::Error::SendError
                    | russh::Error::Disconnect
                    | russh::Error::HUP
                    | russh::Error::ConnectionTimeout
                    | russh::Error::KeepaliveTimeout
                    | russh::Error::InactivityTimeout
            )
        ) || error.downcast_ref::<io::Error>().is_some_and(|error| {
            matches!(
                error.kind(),
                io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::BrokenPipe
                    | io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::TimedOut
            )
        });
        Self {
            message: error.to_string(),
            retryable,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct TrustPrompt {
    pub id: Uuid,
    pub address: String,
    pub fingerprint: String,
    response: mpsc::UnboundedSender<bool>,
}

impl TrustPrompt {
    pub fn respond(self, trust: bool) {
        let _ = self.response.send(trust);
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Endpoint {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: Auth,
    pub secret: Password,
}

impl Endpoint {
    fn host_entry(&self) -> String {
        if self.port == 22 {
            self.host.clone()
        } else {
            format!("[{}]:{}", self.host, self.port)
        }
    }
}

pub(crate) struct Runtime {
    handle: tokio::runtime::Handle,
    _shutdown: oneshot::Sender<()>,
    transports: Vec<Weak<Transport>>,
    keepalive: (usize, usize),
}

impl Runtime {
    pub fn new(settings: SshSettings) -> io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("rs-terminal-ssh-worker")
            .enable_all()
            .build()?;
        let handle = runtime.handle().clone();
        let (shutdown, stopped) = oneshot::channel();
        std::thread::Builder::new()
            .name("rs-terminal-ssh".into())
            .spawn(move || {
                runtime.block_on(stopped).ok();
            })?;
        Ok(Self {
            handle,
            _shutdown: shutdown,
            transports: Vec::new(),
            keepalive: (settings.keepalive_seconds, settings.keepalive_max),
        })
    }

    pub fn update_keepalive(&mut self, settings: SshSettings) {
        let next = (settings.keepalive_seconds, settings.keepalive_max);
        if self.keepalive != next {
            // Existing tabs and tunnels own their connections until closed.
            self.transports.clear();
            self.keepalive = next;
        }
    }

    pub fn schedule_reconnect(
        &self,
        session: usize,
        token: Uuid,
        delay: Duration,
        events: Events,
    ) -> oneshot::Sender<()> {
        let (cancel, cancelled) = oneshot::channel();
        self.handle.spawn(async move {
            tokio::select! {
                _ = cancelled => {}
                _ = tokio::time::sleep(delay) => {
                    let _ = events.unbounded_send(Event::Reconnect(session, token));
                }
            }
        });
        cancel
    }

    pub fn test(&self, id: Uuid, endpoint: Endpoint, root: PathBuf, events: Events) -> AbortHandle {
        let keepalive = self.keepalive;
        self.handle
            .spawn(async move {
                let result: Result<(), Error> = async {
                    let session = connect(id, &endpoint, root, events.clone(), keepalive)
                        .await
                        .map_err(|error| error.message)?
                        .session;
                    let mut channel = channel(&session).await?;
                    let result = start_shell(&mut channel, Size::default(), None).await;
                    let _ = timeout(network_timeout(), channel.close()).await;
                    let _ = timeout(
                        network_timeout(),
                        session.disconnect(Disconnect::ByApplication, "Test complete", ""),
                    )
                    .await;
                    result?;
                    Ok(())
                }
                .await;
                let _ = events
                    .unbounded_send(Event::TestFinished(id, result.map_err(|e| e.to_string())));
            })
            .abort_handle()
    }

    pub fn watch_paste_setup(&self, tab: Uuid, request: Uuid, events: &Events) {
        let events = events.clone();
        self.handle.spawn(async move {
            tokio::time::sleep(network_timeout()).await;
            let _ = events.unbounded_send(Event::PasteSetupTimedOut(tab, request));
        });
    }

    pub fn open(
        &mut self,
        endpoint: Endpoint,
        root: PathBuf,
        events: Events,
        size: Size,
        screen: Arc<Terminal>,
    ) -> Result<Tab, String> {
        self.transport(endpoint, root, events)
            .open_tab(size, screen)
    }

    // Keep existing sessions alive, but require a new handshake for subsequent tabs.
    pub fn forget_hosts(&mut self, removed: &std::collections::HashSet<&str>) {
        self.transports.retain(|weak| {
            weak.upgrade().is_some_and(|transport| {
                !removed.contains(transport.endpoint.host_entry().as_str())
            })
        });
    }

    fn transport(&mut self, endpoint: Endpoint, root: PathBuf, events: Events) -> Arc<Transport> {
        self.transports
            .retain(|transport| transport.strong_count() > 0);
        let existing = self
            .transports
            .iter()
            .filter_map(Weak::upgrade)
            .find(|transport| transport.endpoint == endpoint && !transport.open.is_closed());
        existing.unwrap_or_else(|| {
            let (open, requests) = mpsc::unbounded_channel();
            let (list, listings) = mpsc::unbounded_channel();
            let (shutdown, stopped) = oneshot::channel();
            let id = Uuid::new_v4();
            let connection = endpoint.clone();
            let keepalive = self.keepalive;
            self.handle.spawn(async move {
                tokio::select! {
                    _ = stopped => {}
                    result = transport_loop(id, connection, root, events.clone(), requests, listings, keepalive) => {
                        let _ = events.unbounded_send(Event::TransportClosed(id, result));
                    }
                }
            });
            let transport = Arc::new(Transport {
                id,
                endpoint,
                open,
                list,
                _shutdown: shutdown,
            });
            self.transports.push(Arc::downgrade(&transport));
            transport
        })
    }
}

struct Transport {
    id: Uuid,
    endpoint: Endpoint,
    open: mpsc::UnboundedSender<Request>,
    list: mpsc::UnboundedSender<ListRequest>,
    _shutdown: oneshot::Sender<()>,
}

// Keep the connection available for SFTP cleanup even after its last shell closes.
pub(crate) struct TransferLease(Arc<Transport>);

impl TransferLease {
    pub fn closed(&self) -> bool {
        self.0.open.is_closed()
    }
}

pub(crate) struct Tab {
    pub id: Uuid,
    pub screen: Arc<Terminal>,
    transport: Arc<Transport>,
    input: mpsc::Sender<Vec<u8>>,
    size: watch::Sender<Size>,
    _cancel: oneshot::Sender<()>,
}

impl Tab {
    pub fn transfer_lease(&self) -> TransferLease {
        TransferLease(Arc::clone(&self.transport))
    }

    pub fn server(&self) -> (&str, u16) {
        let endpoint = &self.transport.endpoint;
        (&endpoint.host, endpoint.port)
    }

    pub fn user(&self) -> &str {
        &self.transport.endpoint.user
    }

    pub fn transport_id(&self) -> Uuid {
        self.transport.id
    }

    pub fn browse(
        &self,
        id: Uuid,
        path: Vec<u8>,
        link: Option<files::LinkRequest>,
        restore: bool,
        options: files::ListingOptions,
    ) -> Result<oneshot::Sender<()>, String> {
        let (cancel, cancelled) = oneshot::channel();
        self.transport
            .list
            .send(ListRequest {
                tab: self.id,
                id,
                path,
                link,
                restore,
                options,
                cancelled,
            })
            .map_err(|_| tr("SSH connection closed").to_owned())?;
        Ok(cancel)
    }

    pub fn create_directory(
        &self,
        id: Uuid,
        path: Vec<u8>,
        mode: u32,
    ) -> Result<oneshot::Sender<()>, String> {
        self.directory_request(id, path, DirectoryOperation::Create { mode })
    }

    pub fn operate_on_files(
        &self,
        id: Uuid,
        parent: Vec<u8>,
        items: Vec<FileItem>,
        operation: FileOperation,
    ) -> Result<oneshot::Sender<()>, String> {
        self.directory_request(id, parent, DirectoryOperation::Items { items, operation })
    }

    pub fn edit_remote_file(
        &self,
        id: Uuid,
        path: Vec<u8>,
        operation: RemoteFileOperation,
    ) -> Result<oneshot::Sender<()>, String> {
        self.directory_request(id, path, DirectoryOperation::Edit(operation))
    }

    fn directory_request(
        &self,
        id: Uuid,
        path: Vec<u8>,
        operation: DirectoryOperation,
    ) -> Result<oneshot::Sender<()>, String> {
        let (cancel, cancelled) = oneshot::channel();
        self.transport
            .open
            .send(Request::Directory(DirectoryRequest {
                tab: self.id,
                id,
                path,
                operation,
                cancelled,
            }))
            .map_err(|_| tr("SSH connection closed").to_owned())?;
        Ok(cancel)
    }

    pub fn resize(&self, size: Size) {
        self.size.send_if_modified(|current| {
            if *current == size {
                return false;
            }
            *current = size;
            true
        });
    }

    pub fn send(
        &self,
        input: Input<'_>,
        before_submit: impl FnOnce(Arc<[u8]>),
    ) -> Result<bool, &'static str> {
        self.screen.send_input(input, |bytes, directory| {
            if bytes.len() > MAX_INPUT_BYTES {
                return Err("Paste is too large (64 KiB maximum)");
            }
            // Check capacity before letting the file browser react to the submission.
            let permit = self.input.try_reserve().map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => "SSH input buffer is full. Try again.",
                mpsc::error::TrySendError::Closed(_) => "SSH session closed",
            })?;
            if let Some(directory) = directory {
                before_submit(directory);
            }
            permit.send(bytes);
            Ok(())
        })
    }
}

enum Request {
    Shell(Open),
    Directory(DirectoryRequest),
    Tunnel(tunnels::Request),
    TestTunnel(tunnels::TestRequest),
}

struct ListRequest {
    tab: Uuid,
    id: Uuid,
    path: Vec<u8>,
    link: Option<files::LinkRequest>,
    restore: bool,
    options: files::ListingOptions,
    cancelled: oneshot::Receiver<()>,
}

impl ListRequest {
    fn finish(mut self, events: &Events, result: Result<Option<BrowseResult>, Error>) {
        if is_cancelled(&mut self.cancelled) {
            return;
        }
        let result = match result {
            Ok(Some(item)) => Ok(item),
            Ok(None) => return,
            Err(error) => Err(error.to_string()),
        };
        let _ = events.unbounded_send(Event::Directory(self.tab, self.id, result));
    }
}

fn is_cancelled(cancelled: &mut oneshot::Receiver<()>) -> bool {
    !matches!(
        cancelled.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    )
}

struct DirectoryRequest {
    tab: Uuid,
    id: Uuid,
    path: Vec<u8>,
    operation: DirectoryOperation,
    cancelled: oneshot::Receiver<()>,
}

enum DirectoryOperation {
    Create {
        mode: u32,
    },
    Items {
        items: Vec<FileItem>,
        operation: FileOperation,
    },
    Edit(RemoteFileOperation),
}

impl DirectoryOperation {
    fn is_transfer(&self) -> bool {
        matches!(
            self,
            Self::Items {
                operation: FileOperation::Upload(..) | FileOperation::Download(..),
                ..
            }
        )
    }
}

struct Open {
    id: Uuid,
    screen: Arc<Terminal>,
    input: mpsc::Receiver<Vec<u8>>,
    size: watch::Receiver<Size>,
    cancel: oneshot::Receiver<()>,
}

impl Transport {
    fn open_tab(self: Arc<Self>, size: Size, screen: Arc<Terminal>) -> Result<Tab, String> {
        let id = Uuid::new_v4();
        let (input, received) = mpsc::channel(16);
        let (size, resized) = watch::channel(size);
        let (cancel, cancelled) = oneshot::channel();
        self.open
            .send(Request::Shell(Open {
                id,
                screen: screen.clone(),
                input: received,
                size: resized,
                cancel: cancelled,
            }))
            .map_err(|_| tr("SSH connection closed. Try again.").to_owned())?;
        Ok(Tab {
            id,
            screen,
            transport: self,
            input,
            size,
            _cancel: cancel,
        })
    }
}

async fn transport_loop(
    id: Uuid,
    endpoint: Endpoint,
    root: PathBuf,
    events: Events,
    mut requests: mpsc::UnboundedReceiver<Request>,
    listings: mpsc::UnboundedReceiver<ListRequest>,
    keepalive: (usize, usize),
) -> Result<(), TransportError> {
    let Connected {
        session,
        routes,
        mut disconnected,
    } = connect(id, &endpoint, root, events.clone(), keepalive).await?;
    let session = Arc::new(session);
    let mut tunnels = tokio::task::JoinSet::new();
    drop(endpoint);
    let (open_browser, mut browser_requests) = mpsc::channel::<ChannelReply>(1);
    let browser_channel = Mutex::new(None);
    let dispatch = async {
        loop {
            tokio::select! {
                result = &mut disconnected => {
                    return result.map_err(TransportError::network)?.map_err(TransportError::ssh);
                }
                Some(_) = tunnels.join_next(), if !tunnels.is_empty() => {}
                Some(reply) = browser_requests.recv() => {
                    let _ = reply.send(channel(&session).await);
                }
                request = requests.recv() => {
                    let Some(request) = request else {
                        let _ = session.disconnect(Disconnect::ByApplication, "Session closed", "").await;
                        return Ok(());
                    };
                    let events = events.clone();
                    match request {
                        Request::Tunnel(request) => {
                            tunnels.spawn(request.run(session.clone(), routes.clone(), events));
                        }
                        Request::TestTunnel(test) => {
                            tunnels.spawn(test.run(Some(session.clone()), events));
                        }
                        Request::Shell(mut request) => {
                            let channel = tokio::select! {
                                _ = &mut request.cancel => continue,
                                result = channel_for_request(&session, &browser_channel) => result,
                            };
                            tokio::spawn(async move {
                                let id = request.id;
                                let result = match channel {
                                    Ok(channel) => receive_shell(request, channel, &events).await,
                                    Err(error) => Err(TransportError::ssh(error)),
                                };
                                let _ = events.unbounded_send(Event::Closed(id, result));
                            });
                        }
                        Request::Directory(mut request) => {
                            if is_cancelled(&mut request.cancelled) {
                                if request.operation.is_transfer() {
                                    let _ = events.unbounded_send(Event::TransferCanceled(request.tab, request.id));
                                }
                                continue;
                            }
                            let channel = channel_for_request(&session, &browser_channel).await;
                            // Dispatch and TransportClosed are ordered on this loop. Once
                            // dispatched, the worker will acknowledge even a lost transport.
                            if request.operation.is_transfer() {
                                let _ = events.unbounded_send(Event::TransferRequest(
                                    request.tab, request.id, files::TransferRequest::Started,
                                ));
                            }
                            tokio::spawn(receive_directory(request, channel, events));
                        }
                    }
                }
            }
        }
    };
    tokio::select! {
        result = dispatch => result,
        () = browse_directories(listings, open_browser, &browser_channel, &events) => Ok(()),
    }
}

struct BrowserChannel {
    close: oneshot::Sender<()>,
    closed: oneshot::Receiver<()>,
}

async fn channel_for_request(
    session: &Session,
    browser: &Mutex<Option<BrowserChannel>>,
) -> Result<Shell, Error> {
    let error = match timeout(network_timeout(), session.channel_open_session()).await {
        Ok(Ok(channel)) => return Ok(channel),
        Ok(Err(error)) => error,
        Err(_) => {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                tr("Opening SSH channel timed out"),
            )
            .into());
        }
    };
    if matches!(error, russh::Error::ChannelOpenFailure(_)) {
        let cached = browser.lock().unwrap().take();
        if let Some(cached) = cached {
            // A server can limit the session channels on one SSH connection.
            let _ = cached.close.send(());
            let _ = cached.closed.await;
            return channel(session).await;
        }
    }
    Err(tr_format!(
        "Opening SSH channel: {error}",
        "打开 SSH 通道时出错：{error}"
    )
    .into())
}

async fn browse_directories(
    mut requests: mpsc::UnboundedReceiver<ListRequest>,
    open: mpsc::Sender<ChannelReply>,
    browser: &Mutex<Option<BrowserChannel>>,
    events: &Events,
) {
    let mut current = None;
    loop {
        if current.is_none() {
            current = requests.recv().await;
        }
        let Some(request) = &mut current else { return };
        if is_cancelled(&mut request.cancelled) {
            current = None;
            continue;
        }
        let mut channel = match open_browser_channel(&open).await {
            Ok(channel) => channel,
            Err(error) => {
                current.take().unwrap().finish(events, Err(error));
                continue;
            }
        };
        let (close, closing) = oneshot::channel();
        let (closed, wait_closed) = oneshot::channel();
        *browser.lock().unwrap() = Some(BrowserChannel {
            close,
            closed: wait_closed,
        });
        tokio::select! {
            biased;
            _ = closing => {}
            () = async {
                let result: Result<(), Error> = async {
                    start_sftp(&mut channel).await?;
                    let writer = channel.make_writer();
                    let sftp = Sftp::connect(channel.make_reader(), writer).await?;
                    browse_on_channel(sftp, &mut requests, &mut current, events).await;
                    Ok(())
                }.await;
                if let Err(error) = result {
                    current.take().unwrap().finish(events, Err(error));
                }
            } => {}
        }
        let _ = timeout(network_timeout(), channel.close()).await;
        browser.lock().unwrap().take();
        let _ = closed.send(());
    }
}

async fn open_browser_channel(open: &mpsc::Sender<ChannelReply>) -> Result<Shell, Error> {
    let (reply, channel) = oneshot::channel();
    open.send(reply)
        .await
        .map_err(|_| tr("SSH connection closed"))?;
    channel.await.map_err(|_| tr("SSH connection closed"))?
}

async fn browse_on_channel(
    mut sftp: Sftp<impl AsyncRead + Unpin, impl AsyncWrite + Unpin>,
    requests: &mut mpsc::UnboundedReceiver<ListRequest>,
    current: &mut Option<ListRequest>,
    events: &Events,
) {
    let mut reused = false;
    loop {
        if current.is_none() {
            *current = requests.recv().await;
        }
        let Some(request) = current.as_mut() else {
            return;
        };
        let result = within(
            if request.link.is_some() {
                "Opening remote path"
            } else {
                "Listing remote directory"
            },
            sftp.list(
                &request.path,
                request.link,
                request.restore,
                request.options,
                || is_cancelled(&mut request.cancelled),
            ),
        )
        .await;
        let needs_new_channel = !sftp.is_synchronized();
        if needs_new_channel && reused && !is_cancelled(&mut request.cancelled) {
            // Retain the request for one retry on a newly opened channel.
            return;
        }
        current.take().unwrap().finish(events, result);
        if needs_new_channel {
            return;
        }
        reused = true;
    }
}

async fn start_sftp(channel: &mut Shell) -> Result<(), Error> {
    within("Opening SFTP", async {
        channel.request_subsystem(true, "sftp").await?;
        wait_reply(channel, None, "Server rejected the SFTP subsystem").await
    })
    .await
}

async fn receive_directory(
    request: DirectoryRequest,
    channel: Result<Shell, Error>,
    events: Events,
) {
    let tab = request.tab;
    let id = request.id;
    let (result, channel) = match channel {
        Ok(mut channel) => {
            let (cancelled, mut transfer_cancelled) = if request.operation.is_transfer()
                || matches!(
                    &request.operation,
                    DirectoryOperation::Edit(RemoteFileOperation::Save { .. })
                ) {
                // Transfers handle cancellation themselves so they can clean up staged files.
                (None, Some(request.cancelled))
            } else {
                (Some(request.cancelled), None)
            };
            let operation = async {
                if let Some(signal) = &mut transfer_cancelled
                    && request.operation.is_transfer()
                {
                    tokio::select! {
                        biased;
                        _ = signal => return Ok(Event::TransferCanceled(tab, id)),
                        result = start_sftp(&mut channel) => result?,
                    }
                } else {
                    start_sftp(&mut channel).await?;
                }
                let writer = channel.make_writer();
                let reader = channel.make_reader();
                let event = match &request.operation {
                    DirectoryOperation::Create { mode } => {
                        within(
                            "Creating remote directory",
                            files::create_directory(reader, writer, &request.path, *mode),
                        )
                        .await?;
                        Event::DirectoryCreated(tab, id, Ok(()))
                    }
                    DirectoryOperation::Items { items, operation } => {
                        // Only one notification per transfer can be waiting for
                        // the UI. Replace its payload even for the final sample.
                        let pending = Arc::new(Mutex::new(None));
                        let result = files::perform(
                            reader,
                            writer,
                            &request.path,
                            items,
                            operation,
                            transfer_cancelled,
                            |progress| {
                                if pending.lock().unwrap().replace(progress).is_none() {
                                    let _ = events.unbounded_send(Event::TransferProgress(
                                        tab,
                                        id,
                                        pending.clone(),
                                    ));
                                }
                            },
                            |request| {
                                let _ =
                                    events.unbounded_send(Event::TransferRequest(tab, id, request));
                            },
                        )
                        .await;
                        match result {
                            Err(error)
                                if error.kind() == io::ErrorKind::Interrupted
                                    && matches!(
                                        operation,
                                        FileOperation::Upload(..) | FileOperation::Download(..)
                                    ) =>
                            {
                                Event::TransferCanceled(tab, id)
                            }
                            result => Event::FileOperationFinished(
                                tab,
                                id,
                                result.map_err(|error| error.to_string()),
                            ),
                        }
                    }
                    DirectoryOperation::Edit(operation) => {
                        let result = files::edit_remote_file(
                            reader,
                            writer,
                            &request.path,
                            operation,
                            transfer_cancelled,
                        )
                        .await?;
                        Event::RemoteFileEdited(tab, id, Ok(result))
                    }
                };
                Ok::<Event, Error>(event)
            };
            let result = if let Some(cancelled) = cancelled {
                tokio::select! {
                    biased;
                    _ = cancelled => None,
                    result = operation => Some(result),
                }
            } else {
                Some(operation.await)
            };
            (result, Some(channel))
        }
        Err(error) => (Some(Err(error)), None),
    };
    if let Some(channel) = channel {
        let _ = timeout(network_timeout(), channel.close()).await;
    }
    if let Some(result) = result {
        let event = result.unwrap_or_else(|error| {
            let error = error.to_string();
            match request.operation {
                DirectoryOperation::Create { .. } => Event::DirectoryCreated(tab, id, Err(error)),
                DirectoryOperation::Items { .. } => {
                    Event::FileOperationFinished(tab, id, Err(error))
                }
                DirectoryOperation::Edit(_) => Event::RemoteFileEdited(tab, id, Err(error)),
            }
        });
        let _ = events.unbounded_send(event);
    }
}

async fn receive_shell(
    open: Open,
    mut channel: Shell,
    events: &Events,
) -> Result<(), TransportError> {
    let Open {
        id,
        screen,
        mut input,
        mut size,
        mut cancel,
    } = open;
    let initial_size = *size.borrow_and_update();
    screen.resize(initial_size);
    let startup = tokio::select! {
        _ = &mut cancel => {
            let _ = timeout(network_timeout(), channel.close()).await;
            return Ok(());
        }
        result = start_shell(&mut channel, initial_size, Some(&screen)) => result,
    };
    if startup.is_err() {
        let _ = timeout(network_timeout(), channel.close()).await;
        return startup.map_err(TransportError::ssh);
    }
    let _ = events.unbounded_send(Event::Ready(id));
    let (mut reader, writer) = channel.split();
    let (reply_tx, mut replies) = mpsc::channel(4);
    let read = async {
        let mut exited = false;
        loop {
            let reply = tokio::select! {
                message = reader.wait() => match message {
                    Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                        screen.advance(&data)
                    }
                    Some(ChannelMsg::ExitStatus { .. } | ChannelMsg::ExitSignal { .. }) => {
                        exited = true;
                        continue;
                    }
                    Some(ChannelMsg::Close | ChannelMsg::Eof) => break,
                    None if exited => break,
                    // A lost transport can drop this channel before the UI
                    // receives TransportClosed. A normal shell exit sends EOF.
                    None => return Err(tr("SSH connection closed").into()),
                    _ => continue,
                },
                () = wait_for_sync(&screen) => screen.finish_sync(),
            };
            if screen.queue_redraw() {
                let _ = events.unbounded_send(Event::Redraw(id));
            }
            if !reply.is_empty() && reply_tx.send(reply).await.is_err() {
                break;
            }
        }
        Ok::<(), Error>(())
    };
    let write = async {
        loop {
            tokio::select! {
                Some(bytes) = input.recv() => {
                    within("Sending terminal input", writer.data_bytes(bytes)).await?;
                }
                Some(bytes) = replies.recv() => {
                    within("Sending terminal response", writer.data_bytes(bytes)).await?;
                }
                Ok(()) = size.changed() => {
                    let size = *size.borrow_and_update();
                    screen.resize(size);
                    if screen.queue_redraw() {
                        let _ = events.unbounded_send(Event::Redraw(id));
                    }
                    within("Resizing the terminal", writer.window_change(size.columns, size.rows, 0, 0)).await?;
                }
                else => return Ok::<(), Error>(()),
            }
        }
    };
    let result = tokio::select! {
        _ = &mut cancel => Ok(()),
        result = read => result,
        result = write => result,
    };
    let _ = timeout(network_timeout(), writer.close()).await;
    result.map_err(TransportError::network)
}

async fn channel(session: &Session) -> Result<Shell, Error> {
    within("Opening SSH channel", session.channel_open_session()).await
}

async fn wait_for_sync(screen: &Terminal) {
    if let Some(deadline) = screen.sync_deadline() {
        tokio::time::sleep_until(deadline.into()).await;
    } else {
        std::future::pending::<()>().await;
    }
}

async fn start_shell(
    channel: &mut Shell,
    size: Size,
    screen: Option<&Terminal>,
) -> Result<(), Error> {
    timeout(network_timeout(), async {
        channel
            .request_pty(true, TERM, size.columns, size.rows, 0, 0, &[])
            .await?;
        wait_reply(channel, screen, "Server rejected the terminal request").await?;
        channel.request_shell(true).await?;
        wait_reply(channel, screen, "Server rejected the shell request").await
    })
    .await
    .map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            tr("Opening the remote shell timed out"),
        )
    })?
}

async fn wait_reply(
    channel: &mut Shell,
    screen: Option<&Terminal>,
    failure: &'static str,
) -> Result<(), Error> {
    while let Some(message) = channel.wait().await {
        match message {
            ChannelMsg::Success => return Ok(()),
            ChannelMsg::Failure | ChannelMsg::Close | ChannelMsg::Eof => {
                return Err(tr(failure).into());
            }
            ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => {
                if let Some(screen) = screen {
                    let reply = screen.advance(&data);
                    if !reply.is_empty() {
                        channel.data_bytes(reply).await?;
                    }
                }
            }
            _ => {}
        }
    }
    Err(io::Error::new(io::ErrorKind::UnexpectedEof, tr("SSH connection closed")).into())
}

async fn within<T, E: Into<Error>>(
    action: &str,
    future: impl Future<Output = Result<T, E>>,
) -> Result<T, Error> {
    timeout(network_timeout(), future)
        .await
        .map_err(|_| tr_format!("{} timed out", "{}超时", tr(action)))?
        .map_err(|error| tr_format!("{}: {}", "{}：{}", tr(action), error.into()).into())
}

struct Connected {
    session: Session,
    routes: tunnels::Routes,
    disconnected: oneshot::Receiver<Result<(), Error>>,
}

async fn connect(
    id: Uuid,
    endpoint: &Endpoint,
    root: PathBuf,
    events: Events,
    (keepalive_seconds, keepalive_max): (usize, usize),
) -> Result<Connected, TransportError> {
    let stream = within(
        "Connecting to the host",
        TcpStream::connect((endpoint.host.as_str(), endpoint.port)),
    )
    .await
    .map_err(TransportError::network)?;
    stream.set_nodelay(true).map_err(TransportError::network)?;
    let config = client::Config {
        channel_buffer_size: 128,
        // Russh refreshes the receive window below half of its initial size.
        window_size: files::DOWNLOAD_WINDOW * 2,
        keepalive_interval: Some(Duration::from_secs(keepalive_seconds as u64)),
        keepalive_max,
        ..client::Config::default()
    };
    let routes = tunnels::Routes::default();
    let (closed, disconnected) = oneshot::channel();
    let (prompting, mut prompt) = watch::channel(false);
    let handler = VerifyHost {
        routes: routes.clone(),
        closed: Some(closed),
        prompting,
        id,
        root,
        events,
        address: authority(&endpoint.host, endpoint.port),
        host_entry: endpoint.host_entry(),
        verified: None,
    };
    // Only the time spent deciding whether to trust a host is exempt from
    // the handshake deadline. The prompt has its own timeout below.
    let handshake = client::connect_stream(Arc::new(config), stream, handler);
    tokio::pin!(handshake);
    let mut remaining = network_timeout();
    let mut session = loop {
        let paused = *prompt.borrow_and_update();
        let started = tokio::time::Instant::now();
        tokio::select! {
            biased;
            result = &mut handshake => break result.map_err(TransportError::ssh)?,
            Ok(()) = prompt.changed() => {
                if !paused {
                    remaining = remaining.saturating_sub(started.elapsed());
                }
            }
            _ = tokio::time::sleep(remaining), if !paused => {
                return Err(TransportError::network(tr("SSH handshake timed out")));
            }
        }
    };
    timeout(network_timeout(), authenticate(&mut session, endpoint))
        .await
        .map_err(|_| TransportError::network(tr("SSH authentication timed out")))?
        .map_err(|error| {
            let mut failure = TransportError::ssh(error);
            failure.message = tr_format!(
                "SSH authentication: {}",
                "SSH 身份验证：{}",
                failure.message
            );
            failure
        })?;
    Ok(Connected {
        session,
        routes,
        disconnected,
    })
}

async fn authenticate(session: &mut Session, endpoint: &Endpoint) -> Result<(), Error> {
    let result = match &endpoint.auth {
        Auth::Password => {
            session
                .authenticate_password(&endpoint.user, &endpoint.secret.0)
                .await?
        }
        Auth::PrivateKey { path } => {
            let path = path.clone();
            let secret = endpoint.secret.clone();
            let key = tokio::task::spawn_blocking(move || {
                let passphrase = (!secret.0.is_empty()).then_some(secret.0.as_str());
                load_secret_key(path, passphrase)
            })
            .await?
            .map_err(|error| {
                tr_format!(
                    "Could not load private key: {error}",
                    "无法加载私钥：{error}"
                )
            })?;
            let hash = if key.algorithm().is_rsa() {
                session
                    .best_supported_rsa_hash()
                    .await?
                    .unwrap_or(Some(HashAlg::Sha256))
            } else {
                None
            };
            session
                .authenticate_publickey(
                    &endpoint.user,
                    PrivateKeyWithHashAlg::new(Arc::new(key), hash),
                )
                .await?
        }
    };
    if result.success() {
        Ok(())
    } else {
        Err(tr("Server rejected the SSH credentials").into())
    }
}

struct VerifyHost {
    routes: tunnels::Routes,
    closed: Option<oneshot::Sender<Result<(), Error>>>,
    prompting: watch::Sender<bool>,
    id: Uuid,
    root: PathBuf,
    events: Events,
    address: String,
    host_entry: String,
    verified: Option<String>,
}

impl Handler for VerifyHost {
    type Error = Error;

    // The handle is shared by independent channel opens, so it cannot also
    // be polled mutably as a Future by the transport loop.
    async fn disconnected(&mut self, reason: client::DisconnectReason<Error>) -> Result<(), Error> {
        if let Some(closed) = self.closed.take() {
            let _ = closed.send(match reason {
                client::DisconnectReason::ReceivedDisconnect(_) => Ok(()),
                client::DisconnectReason::Error(error) => Err(error),
            });
        }
        Ok(())
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Shell,
        connected_address: &str,
        connected_port: u32,
        originator_address: &str,
        _originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Error> {
        self.routes.incoming(
            connected_address,
            connected_port,
            originator_address,
            channel,
            reply,
        );
        Ok(())
    }

    async fn check_server_key(
        &mut self,
        server_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Error> {
        let key = server_key.public_key();
        let serialized = key.to_openssh()?;
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        if let Some(verified) = &self.verified {
            if verified != &serialized {
                return Err(tr_format!(
                    "SSH host key changed for {}",
                    "{} 的 SSH 主机密钥已更改",
                    self.address
                )
                .into());
            }
            return Ok(true);
        }
        let root = self.root.clone();
        let entry = self.host_entry.clone();
        let known_key = serialized.clone();
        let known =
            tokio::task::spawn_blocking(move || known_host(&root, &entry, &known_key, false))
                .await??;
        if !known {
            let (response, mut received) = mpsc::unbounded_channel();
            self.events
                .unbounded_send(Event::Verify(TrustPrompt {
                    id: self.id,
                    address: self.address.clone(),
                    fingerprint,
                    response,
                }))
                .map_err(|_| tr("The SSH dialog was closed"))?;
            let _ = self.prompting.send(true);
            let accepted = timeout(TRUST_TIMEOUT, received.recv()).await.ok().flatten();
            let _ = self.prompting.send(false);
            if accepted != Some(true) {
                return Err(tr("SSH host key was not accepted").into());
            }
            let root = self.root.clone();
            let entry = self.host_entry.clone();
            let known_key = serialized.clone();
            tokio::task::spawn_blocking(move || known_host(&root, &entry, &known_key, true))
                .await??;
        }
        self.verified = Some(serialized);
        Ok(true)
    }
}

fn read_known_hosts(root: &Path) -> io::Result<String> {
    match std::fs::read_to_string(root.join("known_hosts")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        result => result,
    }
}

#[derive(Clone, Debug)]
pub(crate) struct KnownHost {
    pub host: String,
    pub fingerprint: String,
    line: String,
}

// A removal applies only to the exact keys reviewed by the user. Another window
// may have added a host or accepted a replacement since the list was opened.
pub(crate) fn manage_known_hosts(root: &Path, remove: &[KnownHost]) -> io::Result<Vec<KnownHost>> {
    let content = {
        let _lock = storage::lock(root, "known_hosts.lock")?;
        let mut content = read_known_hosts(root)?;
        if !remove.is_empty() {
            let lines: std::collections::HashSet<_> =
                remove.iter().map(|entry| entry.line.as_str()).collect();
            let updated: String = content
                .split_inclusive('\n')
                .filter(|line| !lines.contains(line.trim_end_matches(['\r', '\n'])))
                .collect();
            if updated != content {
                storage::replace(&root.join("known_hosts"), updated.as_bytes())?;
                content = updated;
            }
        }
        content
    };
    let mut entries = Vec::new();
    for line in content.lines() {
        let Some((host, key)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        if host.is_empty() || host.starts_with('#') {
            continue;
        }
        let fingerprint = match russh::keys::PublicKey::from_openssh(key.trim()) {
            Ok(key) => format!("{}  {}", key.algorithm(), key.fingerprint(HashAlg::Sha256)),
            Err(_) => tr("Invalid SSH public key").into(),
        };
        entries.push(KnownHost {
            host: host.to_owned(),
            fingerprint,
            line: line.to_owned(),
        });
    }
    Ok(entries)
}

fn known_host(root: &Path, host: &str, key: &str, save: bool) -> io::Result<bool> {
    let _lock = storage::lock(root, "known_hosts.lock")?;
    let path = root.join("known_hosts");
    let mut content = read_known_hosts(root)?;
    if let Some(saved) = content.lines().find_map(|line| {
        let (name, saved) = line.split_once(char::is_whitespace)?;
        (name == host).then_some(saved.trim())
    }) {
        if saved == key {
            return Ok(true);
        }
        return Err(io::Error::other(tr_format!(
            "SSH host key changed for {host}",
            "{host} 的 SSH 主机密钥已更改"
        )));
    }
    if save {
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(&format!("{host} {key}\n"));
        storage::replace(&path, content.as_bytes())?;
    }
    Ok(save)
}
