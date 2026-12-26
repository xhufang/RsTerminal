use std::{
    ffi::c_void,
    fs,
    io::{self, Read, Write},
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};

use iced::{Task, futures::channel::oneshot};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use windows::Win32::{
    Networking::WinHttp::{
        ERROR_WINHTTP_CANNOT_CONNECT, ERROR_WINHTTP_CONNECTION_ERROR,
        ERROR_WINHTTP_NAME_NOT_RESOLVED, ERROR_WINHTTP_TIMEOUT,
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER,
        WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
        WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
        WinHttpSendRequest, WinHttpSetTimeouts,
    },
    System::{
        Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize},
        SystemInformation::{
            IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64,
        },
        Threading::{GetCurrentProcess, IsWow64Process2},
    },
    UI::{
        Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::SW_SHOWNORMAL,
    },
};
use windows_core::{Error as WindowsError, HRESULT, PCWSTR, w};

use crate::Message;
use crate::i18n::{tr, tr_format};
use crate::model::Workspace;

pub(crate) const REPOSITORY: &str = "xhufang/RsTerminal";
const MAX_INSTALLER_SIZE: u64 = 256 * 1024 * 1024;
const MAX_UPDATE_MANIFEST_SIZE: u64 = 8 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(180);

pub(crate) const CURRENT_VERSION: &str = match option_env!("RSTERMINAL_RELEASE_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

impl Workspace {
    pub(crate) fn show_pending_update(&mut self) {
        if self.pending_update.is_some()
            && !self.in_tray
            && !self.filter_menu_open
            && !self.transfers.open
            && self.drag_tab.is_none()
            && self.file_path_input.is_none()
            && self.can_open_dialog()
            && let Some(installer) = self.pending_update.take()
        {
            self.update_dialog = Some(State::Available(installer));
        }
    }

    pub(crate) fn check_for_updates(&mut self, manual: bool) -> Task<Message> {
        if manual {
            if self.update_dialog.is_some() {
                return Task::none();
            }
            if let Some(installer) = self.pending_update.take() {
                self.update_dialog = Some(State::Available(installer));
                return Task::none();
            }
            self.update_dialog = Some(State::Checking);
        } else if !self.general_settings.check_updates {
            return Task::none();
        }
        // A manual check can join the silent startup request.
        if self.checking_updates {
            return Task::none();
        }
        self.checking_updates = true;
        task(check, Message::UpdateChecked)
    }
}

pub(crate) enum State {
    Checking,
    Available(Installer),
    UpToDate,
    Installing,
    Failed(String),
}

impl State {
    pub fn busy(&self) -> bool {
        matches!(self, Self::Checking | Self::Installing)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Installer {
    tag: String,
    name: String,
    size: u64,
    sha256: [u8; 32],
}

impl Installer {
    pub fn version(&self) -> &str {
        self.tag.trim_start_matches('v')
    }
}

#[derive(Deserialize)]
struct UpdateManifest {
    releases: Vec<Release>,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: String,
}

pub(crate) fn task<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
    message: impl FnOnce(Result<T, String>) -> Message + Send + 'static,
) -> Task<Message> {
    let (sender, receiver) = oneshot::channel();
    if let Err(error) = std::thread::Builder::new()
        .name("rs-terminal-update".into())
        .spawn(move || {
            let _ = sender.send(work().map_err(|error| error.to_string()));
        })
    {
        return Task::done(message(Err(error.to_string())));
    }
    Task::perform(
        async move {
            receiver
                .await
                .unwrap_or_else(|_| Err(tr("The update task ended unexpectedly.").into()))
        },
        message,
    )
}

pub(crate) fn check() -> io::Result<Option<Installer>> {
    let current = Version::parse(CURRENT_VERSION).map_err(io::Error::other)?;
    let arch = native_architecture()?;
    let path = format!("/{REPOSITORY}/refs/heads/update-manifest/latest.json");
    let response = Response::get(w!("raw.githubusercontent.com"), &path)?;
    let mut body = Vec::new();
    response
        .take(MAX_UPDATE_MANIFEST_SIZE + 1)
        .read_to_end(&mut body)?;
    if body.len() as u64 > MAX_UPDATE_MANIFEST_SIZE {
        return Err(io::Error::other(tr("The update manifest is too large.")));
    }
    let manifest: UpdateManifest = serde_json::from_slice(&body)?;

    let mut latest = current.clone();
    let mut installer = None;
    for release in manifest.releases {
        let Some(version) = release.tag_name.strip_prefix('v') else {
            continue;
        };
        let Ok(candidate) = Version::parse(version) else {
            continue;
        };
        if release.prerelease != !candidate.pre.is_empty()
            || (release.prerelease
                && (current.pre.is_empty() || !candidate.pre.as_str().starts_with("beta.")))
            || !candidate.cmp_precedence(&latest).is_gt()
        {
            continue;
        }
        let name = format!("RsTerminal_{version}_{arch}-setup.exe");
        let Some(asset) = release
            .assets
            .into_iter()
            .find(|asset| asset.name == name && (1..=MAX_INSTALLER_SIZE).contains(&asset.size))
        else {
            continue;
        };
        let Some(sha256) = parse_sha256(&asset.digest) else {
            continue;
        };
        latest = candidate;
        installer = Some(Installer {
            tag: release.tag_name,
            name,
            size: asset.size,
            sha256,
        });
    }
    Ok(installer)
}

pub(crate) fn native_architecture() -> io::Result<&'static str> {
    let mut process = IMAGE_FILE_MACHINE::default();
    let mut native = IMAGE_FILE_MACHINE::default();
    // SAFETY: Both output arguments are valid for the duration of the call.
    unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, Some(&mut native))? };
    match native {
        IMAGE_FILE_MACHINE_AMD64 => Ok("x64"),
        IMAGE_FILE_MACHINE_ARM64 => Ok("arm64"),
        _ => Err(io::Error::other(tr(
            "No installer is available for this Windows architecture.",
        ))),
    }
}

fn parse_sha256(digest: &str) -> Option<[u8; 32]> {
    let hex = digest.strip_prefix("sha256:")?;
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut result = [0; 32];
    for (index, byte) in result.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(result)
}

pub(crate) fn install(installer: Installer) -> io::Result<()> {
    if crate::local::is_elevated() {
        return Err(io::Error::other(tr(
            "Open RsTerminal without administrator privileges to install the update.",
        )));
    }
    let path = format!(
        "/{REPOSITORY}/releases/download/{}/{}",
        installer.tag, installer.name
    );
    let mut response = Response::get(w!("github.com"), &path)?.take(installer.size + 1);
    let mut file = tempfile::Builder::new()
        .prefix("RsTerminal-Setup-")
        .suffix(".exe")
        .tempfile()?;
    let mut sha256 = Sha256::new();
    let mut size = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = response.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        sha256.update(&buffer[..count]);
        file.write_all(&buffer[..count])?;
        size += count as u64;
    }
    if size != installer.size || sha256.finalize()[..] != installer.sha256 {
        return Err(io::Error::other(tr(
            "The downloaded installer did not pass verification.",
        )));
    }
    file.flush()?;
    // Preserve the Internet zone so Windows applies its normal downloaded-file checks.
    let mut zone = file.path().as_os_str().to_owned();
    zone.push(":Zone.Identifier");
    fs::write(Path::new(&zone), b"[ZoneTransfer]\r\nZoneId=3\r\n")?;
    let (file, path) = file.keep().map_err(|error| error.error)?;
    drop(file);
    let result = open_installer(&path);
    if result.is_err() {
        let _ = fs::remove_file(&path);
    }
    result
}

fn open_installer(path: &Path) -> io::Result<()> {
    let executable: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpVerb: w!("open"),
        lpFile: PCWSTR(executable.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: The installer path stays live through the synchronous shell call.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()?;
        let result = ShellExecuteExW(&mut launch);
        CoUninitialize();
        result?;
    }
    Ok(())
}

fn github_timeout() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        tr("The request to GitHub timed out. Check your network or proxy settings and try again."),
    )
}

fn github_request_error(error: WindowsError) -> io::Error {
    match error.code() {
        code if code == HRESULT::from_win32(ERROR_WINHTTP_TIMEOUT) => github_timeout(),
        code if code == HRESULT::from_win32(ERROR_WINHTTP_NAME_NOT_RESOLVED) => io::Error::other(
            tr("Could not resolve GitHub's address. Check your network or proxy settings."),
        ),
        code if code == HRESULT::from_win32(ERROR_WINHTTP_CANNOT_CONNECT)
            || code == HRESULT::from_win32(ERROR_WINHTTP_CONNECTION_ERROR) =>
        {
            io::Error::other(tr(
                "Could not connect to GitHub. Check your network or proxy settings.",
            ))
        }
        code => io::Error::other(tr_format!(
            "The request to GitHub failed ({code}).",
            "请求 GitHub 失败（{code}）。"
        )),
    }
}

struct HttpHandle(*mut c_void);

impl HttpHandle {
    fn new(handle: *mut c_void) -> io::Result<Self> {
        if handle.is_null() {
            Err(github_request_error(WindowsError::from_thread()))
        } else {
            Ok(Self(handle))
        }
    }
}

impl Drop for HttpHandle {
    fn drop(&mut self) {
        // SAFETY: This wrapper owns the handle and closes it once.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

struct Response {
    request: HttpHandle,
    _connection: HttpHandle,
    _session: HttpHandle,
    started: Instant,
}

impl Response {
    fn get(host: PCWSTR, path: &str) -> io::Result<Self> {
        let started = Instant::now();
        let path: Vec<_> = path.encode_utf16().chain([0]).collect();
        let none = PCWSTR::null();
        // SAFETY: The handles belong to this synchronous request, and all buffers stay live.
        unsafe {
            let session = HttpHandle::new(WinHttpOpen(
                w!("RsTerminal"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                none,
                none,
                0,
            ))?;
            WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 15_000)
                .map_err(github_request_error)?;
            let connection = HttpHandle::new(WinHttpConnect(session.0, host, 443, 0))?;
            let request = HttpHandle::new(WinHttpOpenRequest(
                connection.0,
                w!("GET"),
                PCWSTR(path.as_ptr()),
                none,
                none,
                null(),
                WINHTTP_FLAG_SECURE,
            ))?;
            WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(github_request_error)?;
            WinHttpReceiveResponse(request.0, null_mut()).map_err(github_request_error)?;
            let mut status = 0u32;
            let mut length = std::mem::size_of_val(&status) as u32;
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                none,
                Some((&mut status as *mut u32).cast()),
                &mut length,
                null_mut(),
            )
            .map_err(github_request_error)?;
            if status != 200 {
                return Err(io::Error::other(tr_format!(
                    "GitHub returned HTTP {status}.",
                    "GitHub 返回了 HTTP {status}。"
                )));
            }
            Ok(Self {
                request,
                _connection: connection,
                _session: session,
                started,
            })
        }
    }
}

impl Read for Response {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.started.elapsed() >= REQUEST_TIMEOUT {
            return Err(github_timeout());
        }
        let mut count = 0;
        // SAFETY: WinHTTP writes at most the supplied buffer length and returns synchronously.
        unsafe {
            WinHttpReadData(
                self.request.0,
                buffer.as_mut_ptr().cast(),
                buffer.len().min(u32::MAX as usize) as u32,
                &mut count,
            )
            .map_err(github_request_error)?;
        }
        Ok(count as usize)
    }
}
