use crate::i18n::tr;

use std::env;
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use polling::Poller;
use tokio::io::{self as async_io, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use tokio::sync::mpsc;
use tokio::time::{sleep, sleep_until, timeout};
use uuid::Uuid;
use windows::Win32::Foundation::{ERROR_CANCELLED, ERROR_PIPE_BUSY, HANDLE};
use windows::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
};
use windows::Win32::System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId};
use windows::Win32::System::Threading::{
    GetProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{HRESULT, PCWSTR, PWSTR, w};

use super::{
    Control, MAX_INPUT_BYTES, Output, Requests, Shell, Size, TerminalView, is_elevated, run_pty,
    system_directory,
};

const HELPER_FLAG: &str = "--elevated-terminal-helper";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const INPUT_TIMEOUT: Duration = Duration::from_secs(10);
const INPUT: u8 = 1;
const RESIZE: u8 = 2;
const READY: u8 = 3;
const OUTPUT: u8 = 4;
const EXIT: u8 = 5;
const ERROR: u8 = 6;

pub(super) enum OutputFrame {
    Ready,
    Data(Vec<u8>),
    Finished(io::Result<()>),
}

pub(crate) fn run_helper() -> Option<i32> {
    let mut args = env::args_os().skip(1);
    if args.next()?.to_str() != Some(HELPER_FLAG) {
        return None;
    }
    let shell = match args.next().as_deref().and_then(|arg| arg.to_str()) {
        Some("cmd") => Shell::AdminCmd,
        Some("powershell") => Shell::AdminPowerShell,
        _ => return Some(1),
    };
    let id = args
        .next()
        .and_then(|arg| Uuid::parse_str(arg.to_str()?).ok());
    let parent = args
        .next()
        .and_then(|arg| arg.to_str()?.parse::<u32>().ok());
    let (Some(id), Some(parent)) = (id, parent) else {
        return Some(1);
    };
    if args.next().is_some() || !is_elevated() {
        return Some(1);
    }
    // SAFETY: The helper loads its console libraries from Windows before opening the PTY.
    if unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) }.is_err() {
        return Some(1);
    }
    let result = verified_parent(parent).and_then(|_parent| {
        runtime()?.block_on(async {
            let pipe = timeout(CONNECT_TIMEOUT, connect(parent, id)).await??;
            serve(pipe, shell).await
        })
    });
    Some(if result.is_ok() { 0 } else { 1 })
}

pub(super) fn run_in_tab(
    shell: Shell,
    mut requests: Requests,
    view: &TerminalView,
) -> io::Result<()> {
    if *requests.stopped.borrow() {
        return Ok(());
    }
    runtime()?.block_on(async move {
        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .max_instances(1)
            .reject_remote_clients(true)
            .create(pipe_name(view.id))?;
        // The named pipe is already listening when the elevated helper starts.
        let (helper, pid) = launch(shell, view.id)?;
        if *requests.stopped.borrow() {
            return Ok(());
        }
        let mut stopped = requests.stopped.clone();
        let result = tokio::select! {
            _ = stopped.changed() => Ok(()),
            result = async {
                timeout(CONNECT_TIMEOUT, accept(&server, pid)).await
                    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, tr("Administrator terminal did not connect")))??;
                let (reader, writer) = async_io::split(server);
                let (replies, received) = mpsc::channel(16);
                tokio::select! {
                    result = read_output(reader, view, replies) => result,
                    result = write_requests(writer, &mut requests, received, view) => result,
                }
            } => result,
        };
        // Holding the process handle keeps its PID reserved while the pipe is in use.
        drop(helper);
        result
    })
}

fn runtime() -> io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

fn pipe_name(id: Uuid) -> String {
    format!(r"\\.\pipe\RsTerminal-Admin-{id}")
}

fn launch(shell: Shell, id: Uuid) -> io::Result<(OwnedHandle, u32)> {
    let program = match shell {
        Shell::AdminCmd => "cmd",
        Shell::AdminPowerShell => "powershell",
        _ => return Err(io::Error::other(tr("Choose an administrator terminal"))),
    };
    let arguments: Vec<u16> = format!("{HELPER_FLAG} {program} {id} {}", std::process::id())
        .encode_utf16()
        .chain([0])
        .collect();
    let executable: Vec<_> = env::current_exe()?
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let directory: Vec<_> = system_directory()?
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(executable.as_ptr()),
        lpParameters: PCWSTR(arguments.as_ptr()),
        lpDirectory: PCWSTR(directory.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: This worker owns its COM apartment and the buffers remain live during the call.
    let result = unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()?;
        let result = ShellExecuteExW(&mut launch);
        CoUninitialize();
        result
    };
    if let Err(error) = result {
        return if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
            Err(io::Error::other(tr("Administrator launch was canceled")))
        } else {
            Err(error.into())
        };
    }
    let process = launch.hProcess;
    if process.is_invalid() {
        return Err(io::Error::other(tr(
            "Windows did not return the administrator process",
        )));
    }
    // SAFETY: SEE_MASK_NOCLOSEPROCESS transferred the valid process handle to this caller.
    let helper = unsafe { OwnedHandle::from_raw_handle(process.0) };
    // SAFETY: The process handle is live until the tab disconnects.
    let pid = unsafe { GetProcessId(HANDLE(helper.as_raw_handle())) };
    if pid == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((helper, pid))
}

async fn accept(server: &NamedPipeServer, expected_pid: u32) -> io::Result<()> {
    loop {
        server.connect().await?;
        let mut pid = 0;
        // SAFETY: The server handle and the PID output buffer are valid for this call.
        if unsafe { GetNamedPipeClientProcessId(HANDLE(server.as_raw_handle()), &mut pid) }.is_ok()
            && pid == expected_pid
        {
            return Ok(());
        }
        server.disconnect()?;
    }
}

fn verified_parent(pid: u32) -> io::Result<OwnedHandle> {
    // SAFETY: OpenProcess returns an owned handle on success.
    let process = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        OwnedHandle::from_raw_handle(process.0)
    };
    let mut path = vec![0u16; 32_768];
    let mut length = path.len() as u32;
    // SAFETY: The process handle and writable path buffer outlive the call.
    unsafe {
        QueryFullProcessImageNameW(
            HANDLE(process.as_raw_handle()),
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut length,
        )?;
    }
    let original = PathBuf::from(OsString::from_wide(&path[..length as usize]));
    if std::fs::canonicalize(original)? != std::fs::canonicalize(env::current_exe()?)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            tr("Unexpected terminal host"),
        ));
    }
    Ok(process)
}

async fn connect(expected_pid: u32, id: Uuid) -> io::Result<NamedPipeClient> {
    let name = pipe_name(id);
    let client = loop {
        // Identification allows the host to check the client without using its elevated token.
        match ClientOptions::new()
            .security_qos_flags(SECURITY_IDENTIFICATION.0)
            .open(&name)
        {
            Ok(client) => break client,
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => {
                sleep(Duration::from_millis(40)).await;
            }
            Err(error) => return Err(error),
        }
    };
    let mut pid = 0;
    // SAFETY: The client handle and the PID output buffer are valid for this call.
    unsafe { GetNamedPipeServerProcessId(HANDLE(client.as_raw_handle()), &mut pid) }?;
    if pid != expected_pid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            tr("Unexpected terminal pipe server"),
        ));
    }
    Ok(client)
}

async fn serve(pipe: NamedPipeClient, shell: Shell) -> io::Result<()> {
    let (mut reader, writer) = async_io::split(pipe);
    let mut frame = Vec::new();
    if timeout(CONNECT_TIMEOUT, read_frame(&mut reader, &mut frame)).await?? != RESIZE {
        return Err(invalid_frame());
    }
    let poller = Arc::new(Poller::new()?);
    let (control, requests) = Control::new(decode_size(&frame)?, Some(poller.clone()));
    let (send, receive) = mpsc::channel(16);
    let worker = thread::Builder::new()
        .name("rs-terminal-admin-pty".into())
        .spawn(move || {
            let result = run_pty(shell, requests, &poller, Output::Pipe(&send));
            let _ = send.blocking_send(OutputFrame::Finished(result));
        })?;
    let result = tokio::select! {
        result = read_requests(reader, &control) => result,
        result = write_output(writer, receive) => result,
    };
    drop(control);
    worker
        .join()
        .map_err(|_| io::Error::other(tr("Administrator terminal worker stopped unexpectedly")))?;
    result
}

async fn read_requests(mut reader: impl AsyncRead + Unpin, control: &Control) -> io::Result<()> {
    let mut data = Vec::new();
    loop {
        match read_frame(&mut reader, &mut data).await? {
            RESIZE => control.resize(decode_size(&data)?),
            INPUT if !data.is_empty() => {
                let queued = timeout(INPUT_TIMEOUT, control.input.send(data.clone())).await?;
                if queued.is_ok() {
                    control.wake();
                }
            }
            _ => return Err(invalid_frame()),
        }
    }
}

async fn write_output(
    mut writer: impl AsyncWrite + Unpin,
    mut receive: mpsc::Receiver<OutputFrame>,
) -> io::Result<()> {
    while let Some(frame) = receive.recv().await {
        match frame {
            OutputFrame::Ready => write_frame(&mut writer, READY, &[]).await?,
            OutputFrame::Data(data) => write_frame(&mut writer, OUTPUT, &data).await?,
            OutputFrame::Finished(Ok(())) => return write_frame(&mut writer, EXIT, &[]).await,
            OutputFrame::Finished(Err(error)) => {
                let message = error.to_string();
                let bytes = message.as_bytes();
                return write_frame(
                    &mut writer,
                    ERROR,
                    &bytes[..bytes.len().min(MAX_INPUT_BYTES)],
                )
                .await;
            }
        }
    }
    Err(io::ErrorKind::BrokenPipe.into())
}

async fn write_requests(
    mut writer: impl AsyncWrite + Unpin,
    requests: &mut Requests,
    mut replies: mpsc::Receiver<Vec<u8>>,
    view: &TerminalView,
) -> io::Result<()> {
    let initial = *requests.size.borrow_and_update();
    write_size(&mut writer, initial, view).await?;
    loop {
        tokio::select! {
            changed = requests.size.changed() => {
                if changed.is_err() { return Ok(()); }
                let size = *requests.size.borrow_and_update();
                write_size(&mut writer, size, view).await?;
            }
            input = requests.input.recv() => {
                let Some(input) = input else { return Ok(()); };
                write_frame(&mut writer, INPUT, &input).await?;
            }
            Some(reply) = replies.recv() => write_frame(&mut writer, INPUT, &reply).await?,
        }
    }
}

async fn write_size(
    writer: &mut (impl AsyncWrite + Unpin),
    size: Size,
    view: &TerminalView,
) -> io::Result<()> {
    let [c0, c1] = (size.columns as u16).to_le_bytes();
    let [r0, r1] = (size.rows as u16).to_le_bytes();
    view.resize(size);
    write_frame(writer, RESIZE, &[c0, c1, r0, r1]).await
}

async fn read_output(
    mut reader: impl AsyncRead + Unpin,
    view: &TerminalView,
    replies: mpsc::Sender<Vec<u8>>,
) -> io::Result<()> {
    let mut data = Vec::new();
    loop {
        let kind = {
            // Keep the read alive if synchronized output expires in the middle of a frame.
            let next = read_frame(&mut reader, &mut data);
            tokio::pin!(next);
            loop {
                tokio::select! {
                    result = &mut next => break result?,
                    _ = wait_sync(view) => {
                        send_reply(&replies, view.screen.finish_sync())?;
                        view.redraw();
                    }
                }
            }
        };
        match kind {
            READY if data.is_empty() => view.ready(),
            OUTPUT => {
                send_reply(&replies, view.screen.advance(&data))?;
                view.redraw();
            }
            EXIT if data.is_empty() => {
                view.screen.finish_sync();
                view.redraw();
                return Ok(());
            }
            ERROR => {
                return Err(io::Error::other(
                    String::from_utf8_lossy(&data).into_owned(),
                ));
            }
            _ => return Err(invalid_frame()),
        }
    }
}

fn send_reply(replies: &mpsc::Sender<Vec<u8>>, bytes: Vec<u8>) -> io::Result<()> {
    if !bytes.is_empty() {
        replies.try_send(bytes).map_err(|_| {
            io::Error::other(tr("Administrator terminal reply queue is unavailable"))
        })?;
    }
    Ok(())
}

async fn wait_sync(view: &TerminalView) {
    if let Some(deadline) = view.screen.sync_deadline() {
        sleep_until(deadline.into()).await;
    } else {
        std::future::pending::<()>().await;
    }
}

async fn read_frame(reader: &mut (impl AsyncRead + Unpin), data: &mut Vec<u8>) -> io::Result<u8> {
    let mut header = [0; 5];
    reader.read_exact(&mut header).await?;
    let [kind, a, b, c, d] = header;
    let length = u32::from_le_bytes([a, b, c, d]) as usize;
    if length > MAX_INPUT_BYTES {
        return Err(invalid_frame());
    }
    data.resize(length, 0);
    reader.read_exact(data).await?;
    Ok(kind)
}

async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    kind: u8,
    data: &[u8],
) -> io::Result<()> {
    if data.len() > MAX_INPUT_BYTES {
        return Err(invalid_frame());
    }
    let [a, b, c, d] = (data.len() as u32).to_le_bytes();
    writer.write_all(&[kind, a, b, c, d]).await?;
    writer.write_all(data).await
}

fn decode_size(data: &[u8]) -> io::Result<Size> {
    let &[c0, c1, r0, r1] = data else {
        return Err(invalid_frame());
    };
    let columns = u16::from_le_bytes([c0, c1]) as u32;
    let rows = u16::from_le_bytes([r0, r1]) as u32;
    if !(2..=512).contains(&columns) || !(1..=256).contains(&rows) {
        return Err(invalid_frame());
    }
    Ok(Size { columns, rows })
}

fn invalid_frame() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        tr("Invalid administrator terminal message"),
    )
}
