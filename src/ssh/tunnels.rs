use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use russh::client;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::timeout;
use uuid::Uuid;

use super::{Endpoint, Error, Event, Events, Runtime, Session, Shell, Transport, network_timeout};
use crate::i18n::{tr, tr_format};
use crate::storage::{Tunnel, TunnelKind};

const LOOPBACK: &str = "127.0.0.1";
const MAX_CONNECTIONS: usize = 128;
const TEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub(crate) enum Update {
    Starting(Uuid),
    Started(Uuid),
    Finished(Uuid, Result<(), String>),
}

pub(crate) struct Stats {
    events: Events,
    active: AtomicUsize,
    sent: AtomicU64,
    received: AtomicU64,
    degraded: AtomicBool,
    error: Mutex<Option<String>>,
}

impl Stats {
    pub fn degraded(&self) -> bool {
        self.degraded.load(Relaxed)
    }

    fn set_error(&self, error: Option<String>) {
        let degraded = error.is_some();
        let mut last = self.error.lock().unwrap();
        *last = error;
        let changed = self.degraded.swap(degraded, Relaxed) != degraded;
        drop(last);
        // Refresh the toolbar on transitions even when the stats dialog is closed.
        if changed {
            let _ = self.events.unbounded_send(Event::TunnelTick);
        }
    }

    pub fn snapshot(&self) -> (usize, u64, u64, Option<String>) {
        (
            self.active.load(Relaxed),
            self.sent.load(Relaxed),
            self.received.load(Relaxed),
            self.error.lock().unwrap().clone(),
        )
    }
}

// Own the transport independently of its terminal tabs. Each run has a
// distinct ID so delayed notifications cannot affect a restarted rule.
pub(crate) struct Handle {
    pub run: Uuid,
    pub stats: Arc<Stats>,
    transport: Arc<Transport>,
    stop: Option<oneshot::Sender<()>>,
}

impl Handle {
    pub fn transport_id(&self) -> Uuid {
        self.transport.id
    }

    pub fn stop(&mut self) {
        self.stop.take();
    }

    pub fn stopping(&self) -> bool {
        self.stop.is_none()
    }
}

impl Transport {
    fn start_tunnel(self: Arc<Self>, rule: Tunnel, events: Events) -> Result<Handle, String> {
        let run = Uuid::new_v4();
        let stats = Arc::new(Stats {
            events,
            active: AtomicUsize::new(0),
            sent: AtomicU64::new(0),
            received: AtomicU64::new(0),
            degraded: AtomicBool::new(false),
            error: Mutex::new(None),
        });
        let (stop, stopped) = oneshot::channel();
        self.open
            .send(super::Request::Tunnel(Request {
                run,
                rule,
                stats: stats.clone(),
                stopped,
            }))
            .map_err(|_| tr("SSH connection closed").to_owned())?;
        Ok(Handle {
            run,
            stats,
            transport: self,
            stop: Some(stop),
        })
    }
}

impl super::Tab {
    pub fn start_tunnel(&self, rule: Tunnel, events: Events) -> Result<Handle, String> {
        self.transport.clone().start_tunnel(rule, events)
    }
}

// The dialog owns the transport lease and cancellation sender. Neither the
// test nor its result owns a listener or contributes to forwarding statistics.
pub(crate) struct Probe {
    pub id: Uuid,
    transport: Option<Arc<Transport>>,
    _cancel: oneshot::Sender<()>,
    deadline: Instant,
}

impl Probe {
    pub fn uses_transport(&self, id: Uuid) -> bool {
        self.transport
            .as_ref()
            .is_some_and(|transport| transport.id == id)
    }

    pub fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }
}

pub(super) struct TestRequest {
    id: Uuid,
    target: (String, u16),
    cancelled: oneshot::Receiver<()>,
    deadline: Instant,
}

impl TestRequest {
    pub(super) async fn run(mut self, session: Option<Arc<Session>>, events: Events) {
        if super::is_cancelled(&mut self.cancelled) || Instant::now() >= self.deadline {
            return;
        }
        // Measure the destination dial only, excluding any SSH login.
        let started = Instant::now();
        let result = if let Some(session) = session {
            let origin = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
            let opening = open_direct(&session, self.target, origin);
            tokio::pin!(opening);
            match timeout(network_timeout(), &mut opening).await {
                Ok(Ok(channel)) => {
                    let elapsed = started.elapsed();
                    let _ = timeout(network_timeout(), channel.close()).await;
                    Ok(elapsed)
                }
                Ok(Err(error)) => Err(error),
                Err(_) => {
                    if !super::is_cancelled(&mut self.cancelled) {
                        let _ = events.unbounded_send(Event::TunnelTested(
                            self.id,
                            Err(tr("Connecting to the destination via SSH timed out.").into()),
                        ));
                    }
                    // SSH has no cancel message for channel-open requests.
                    // Drain a late confirmation on a shared transport so we
                    // can close the channel without disturbing other users.
                    if let Ok(Ok(channel)) = timeout(TEST_TIMEOUT, opening).await {
                        let _ = timeout(network_timeout(), channel.close()).await;
                    }
                    return;
                }
            }
        } else {
            tokio::select! {
                _ = &mut self.cancelled => return,
                result = connect_local(self.target) => result.map(|_| started.elapsed()),
            }
        };
        if !super::is_cancelled(&mut self.cancelled) {
            let _ = events.unbounded_send(Event::TunnelTested(
                self.id,
                result.map_err(|error| error.to_string()),
            ));
        }
    }
}

impl Runtime {
    pub fn test_tunnel(
        &mut self,
        via_ssh: Option<(Endpoint, PathBuf)>,
        target: (String, u16),
        events: Events,
    ) -> Result<Probe, String> {
        let id = Uuid::new_v4();
        let (cancel, cancelled) = oneshot::channel();
        let deadline = Instant::now() + TEST_TIMEOUT;
        let test = TestRequest {
            id,
            target,
            cancelled,
            deadline,
        };
        let transport = if let Some((endpoint, root)) = via_ssh {
            let transport = self.transport(endpoint, root, events);
            transport
                .open
                .send(super::Request::TestTunnel(test))
                .map_err(|_| tr("SSH connection closed. Try again.").to_owned())?;
            Some(transport)
        } else {
            self.handle.spawn(test.run(None, events));
            None
        };
        Ok(Probe {
            id,
            transport,
            _cancel: cancel,
            deadline,
        })
    }

    pub fn start_tunnel(
        &mut self,
        endpoint: Endpoint,
        root: PathBuf,
        events: Events,
        rule: Tunnel,
    ) -> Result<Handle, String> {
        self.transport(endpoint, root, events.clone())
            .start_tunnel(rule, events)
    }

    pub fn watch_tunnels(&self, events: Events) -> oneshot::Sender<()> {
        let (stop, mut stopped) = oneshot::channel();
        self.handle.spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {
                        if events.unbounded_send(Event::TunnelTick).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        stop
    }
}

type Incoming = (Shell, client::ChannelOpenHandle);

#[derive(Clone, Default)]
pub(super) struct Routes(Arc<Mutex<HashMap<u16, mpsc::Sender<Incoming>>>>);

impl Routes {
    pub(super) fn incoming(
        &self,
        address: &str,
        port: u32,
        origin: &str,
        channel: Shell,
        reply: client::ChannelOpenHandle,
    ) {
        // An unrecognized request is rejected by dropping its open handle.
        // Never await a socket or a full queue on the SSH protocol task.
        if address == LOOPBACK
            && origin
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.to_canonical().is_loopback())
            && let Ok(port) = u16::try_from(port)
            && let Some(tx) = self.0.lock().unwrap().get(&port)
        {
            let _ = tx.try_send((channel, reply));
        }
    }
}

pub(super) struct Request {
    run: Uuid,
    rule: Tunnel,
    stats: Arc<Stats>,
    stopped: oneshot::Receiver<()>,
}

impl Request {
    pub(super) async fn run(mut self, session: Arc<Session>, routes: Routes, events: Events) {
        let _ = events.unbounded_send(Event::Tunnel(Update::Starting(self.run)));
        let result = if super::is_cancelled(&mut self.stopped) {
            Ok(())
        } else if self.rule.kind == TunnelKind::Remote {
            let result = self.remote(&session, routes, &events).await;
            // A dropped forwarding reply can race TransportClosed. Leave the
            // handle in place so that event can apply the transport retry policy.
            if result.is_err() && session.is_closed() {
                return;
            }
            result
        } else {
            self.local(session, &events).await
        };
        let _ = events.unbounded_send(Event::Tunnel(Update::Finished(
            self.run,
            result.map_err(|error| error.to_string()),
        )));
    }

    async fn local(&mut self, session: Arc<Session>, events: &Events) -> Result<(), Error> {
        let port = self.rule.listen_port;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::AddrInUse => tr_format!(
                    "Local port {port} is already in use. Edit the tunnel and choose another local port.", "本地端口 {port} 已被占用。请编辑隧道并选择其他本地端口。"
                ),
                _ => tr_format!("Cannot listen on {LOOPBACK}:{port}: {error}", "无法监听 {LOOPBACK}:{port}：{error}"),
            })?;
        let _ = events.unbounded_send(Event::Tunnel(Update::Started(self.run)));
        let mut clients = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _ = &mut self.stopped => break,
                Some(_) = clients.join_next(), if !clients.is_empty() => {}
                result = listener.accept(), if clients.len() < MAX_CONNECTIONS => {
                    let (socket, peer) = result?;
                    let session = session.clone();
                    let destination = self.rule.destination.clone();
                    let stats = self.stats.clone();
                    clients.spawn(async move {
                        let result = direct(socket, peer, destination, &session, &stats).await;
                        stats.record_error(result);
                    });
                }
            }
        }
        drop(listener);
        clients.shutdown().await;
        Ok(())
    }

    async fn remote(
        &mut self,
        session: &Session,
        routes: Routes,
        events: &Events,
    ) -> Result<(), Error> {
        let port = self.rule.listen_port;
        let target = self
            .rule
            .destination
            .as_ref()
            .ok_or(tr("Missing local destination"))?;
        let (tx, mut incoming) = mpsc::channel(16);
        {
            let mut map = routes.0.lock().unwrap();
            if map.contains_key(&port) {
                return Err(tr_format!(
                    "SSH server port {port} is already reserved",
                    "SSH 服务器端口 {port} 已被占用"
                )
                .into());
            }
            map.insert(port, tx);
        }
        // Keep this port reserved until cancellation is acknowledged. A late
        // cancel must never tear down a new listener for the same port.
        let registered = timeout(
            network_timeout(),
            session.tcpip_forward(LOOPBACK, port.into()),
        )
        .await;
        let result = match registered {
            Ok(Ok(_)) => {
                let _ = events.unbounded_send(Event::Tunnel(Update::Started(self.run)));
                let mut clients = JoinSet::new();
                loop {
                    tokio::select! {
                        biased;
                        _ = &mut self.stopped => break,
                        Some(_) = clients.join_next(), if !clients.is_empty() => {}
                        Some((channel, reply)) = incoming.recv(), if clients.len() < MAX_CONNECTIONS => {
                            let target = target.clone();
                            let stats = self.stats.clone();
                            clients.spawn(async move {
                                let result = forwarded(channel, reply, target, &stats).await;
                                stats.record_error(result);
                            });
                        }
                    }
                }
                drop(incoming);
                clients.shutdown().await;
                cancel(session, port).await
            }
            Ok(Err(error)) => Err(tr_format!(
                "The SSH server refused port {port}. Check whether the port is free and remote forwarding is allowed. ({error})",
                "SSH 服务器拒绝了端口 {port}。请检查端口是否空闲，以及是否允许远程转发。（{error}）"
            ).into()),
            Err(_) => {
                let _ = cancel(session, port).await;
                Err(tr_format!("Request for SSH server port {port} timed out", "请求 SSH 服务器端口 {port} 超时").into())
            }
        };
        routes.0.lock().unwrap().remove(&port);
        result
    }
}

async fn cancel(session: &Session, port: u16) -> Result<(), Error> {
    super::within(
        "Stopping remote forwarding",
        session.cancel_tcpip_forward(LOOPBACK, port.into()),
    )
    .await
}

async fn forwarded(
    channel: Shell,
    reply: client::ChannelOpenHandle,
    target: (String, u16),
    stats: &Stats,
) -> Result<(), Error> {
    let socket = connect_local(target).await?;
    socket.set_nodelay(true)?;
    reply.accept().await;
    stats.relay(socket, channel.into_stream()).await
}

async fn connect_local(target: (String, u16)) -> Result<TcpStream, Error> {
    use std::io::ErrorKind;
    match timeout(network_timeout(), TcpStream::connect(target)).await {
        Ok(Ok(socket)) => Ok(socket),
        Ok(Err(error)) if error.kind() == ErrorKind::ConnectionRefused => {
            Err(tr("The destination refused the connection. Check the port and service.").into())
        }
        Ok(Err(error)) if error.kind() != ErrorKind::TimedOut => Err(tr_format!(
            "Connecting from this PC: {error}",
            "从本机连接时出错：{error}"
        )
        .into()),
        _ => Err(tr("Connecting to the destination from this PC timed out.").into()),
    }
}

async fn direct(
    mut socket: TcpStream,
    peer: SocketAddr,
    destination: Option<(String, u16)>,
    session: &Session,
    stats: &Stats,
) -> Result<(), Error> {
    socket.set_nodelay(true)?;
    let dynamic = destination.is_none();
    let target = match destination {
        Some(target) => target,
        None => timeout(network_timeout(), socks_connect(&mut socket)).await??,
    };
    let result = super::within("Opening TCP channel", open_direct(session, target, peer))
        .await
        .map(Shell::into_stream);
    if dynamic {
        socks_reply(&mut socket, if result.is_ok() { 0 } else { 1 }).await?;
    }
    stats.relay(socket, result?).await
}

async fn open_direct(
    session: &Session,
    (host, port): (String, u16),
    peer: SocketAddr,
) -> Result<Shell, Error> {
    use russh::ChannelOpenFailure::{AdministrativelyProhibited, ConnectFailed};
    let result = session
        .channel_open_direct_tcpip(host, port.into(), peer.ip().to_string(), peer.port().into())
        .await;
    match result {
        Ok(channel) => Ok(channel),
        Err(russh::Error::ChannelOpenFailure(AdministrativelyProhibited)) => {
            Err(tr("The SSH server denied TCP forwarding. Check its forwarding policy.").into())
        }
        Err(russh::Error::ChannelOpenFailure(ConnectFailed)) => Err(tr(
            "The SSH server could not reach the target. Check the host, port and service.",
        )
        .into()),
        Err(error) => Err(error.into()),
    }
}

// SOCKS5 CONNECT only. The SSH server resolves domain names.
async fn socks_connect(socket: &mut TcpStream) -> Result<(String, u16), Error> {
    if socket.read_u8().await? != 5 {
        return Err(tr("Expected SOCKS5").into());
    }
    let count = socket.read_u8().await?;
    let mut methods = vec![0; usize::from(count)];
    socket.read_exact(&mut methods).await?;
    if !methods.contains(&0) {
        socket.write_all(&[5, 0xff]).await?;
        return Err(tr("SOCKS5 client requires authentication").into());
    }
    socket.write_all(&[5, 0]).await?;
    let mut header = [0; 4];
    socket.read_exact(&mut header).await?;
    if header[..3] != [5, 1, 0] {
        socks_reply(socket, 7).await?;
        return Err(tr("Only SOCKS5 CONNECT is supported").into());
    }
    let host = match header[3] {
        1 => Ipv4Addr::from(socket.read_u32().await?).to_string(),
        3 => {
            let len = socket.read_u8().await?;
            let mut name = vec![0; usize::from(len)];
            socket.read_exact(&mut name).await?;
            String::from_utf8(name)?
        }
        4 => std::net::Ipv6Addr::from(socket.read_u128().await?).to_string(),
        _ => {
            socks_reply(socket, 8).await?;
            return Err(tr("Unsupported SOCKS5 address type").into());
        }
    };
    let port = socket.read_u16().await?;
    if host.is_empty() || host.chars().any(char::is_control) || port == 0 {
        socks_reply(socket, 1).await?;
        return Err(tr("Invalid SOCKS5 destination").into());
    }
    Ok((host, port))
}

async fn socks_reply(socket: &mut TcpStream, status: u8) -> Result<(), Error> {
    socket
        .write_all(&[5, status, 0, 1, 0, 0, 0, 0, 0, 0])
        .await?;
    Ok(())
}

impl Stats {
    fn record_error(&self, result: Result<(), Error>) {
        if let Err(error) = result {
            self.set_error(Some(error.to_string()));
        }
    }

    async fn relay(
        &self,
        mut socket: TcpStream,
        stream: impl AsyncRead + AsyncWrite + Unpin,
    ) -> Result<(), Error> {
        self.set_error(None);
        self.active.fetch_add(1, Relaxed);
        let (local_read, local_write) = socket.split();
        let (ssh_read, ssh_write) = tokio::io::split(stream);
        let result = tokio::try_join!(
            copy(local_read, ssh_write, &self.sent),
            copy(ssh_read, local_write, &self.received),
        );
        self.active.fetch_sub(1, Relaxed);
        result?;
        Ok(())
    }
}

async fn copy(
    mut reader: impl AsyncRead + Unpin,
    mut writer: impl AsyncWrite + Unpin,
    bytes: &AtomicU64,
) -> std::io::Result<()> {
    let mut buffer = vec![0; 32 * 1024];
    loop {
        let count = reader.read(&mut buffer).await?;
        if count == 0 {
            return writer.shutdown().await;
        }
        writer.write_all(&buffer[..count]).await?;
        bytes.fetch_add(count as u64, Relaxed);
    }
}
