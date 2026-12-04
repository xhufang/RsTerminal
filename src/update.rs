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
use windows_core::{PCWSTR, w};

use crate::Message;

const REPOSITORY: &str = "xhufang/RsTerminal";
const MAX_INSTALLER_SIZE: u64 = 256 * 1024 * 1024;
const MAX_RELEASE_PAGE_SIZE: u64 = 8 * 1024 * 1024;
const RELEASES_PER_PAGE: usize = 30;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(180);

pub(crate) const CURRENT_VERSION: &str = match option_env!("RSTERMINAL_RELEASE_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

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
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    state: String,
    size: u64,
    digest: Option<String>,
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
                .unwrap_or_else(|_| Err("The update task ended unexpectedly.".into()))
        },
        message,
    )
}

pub(crate) fn check() -> io::Result<Option<Installer>> {
    let current = Version::parse(CURRENT_VERSION).map_err(io::Error::other)?;
    let arch = native_architecture()?;
    let headers = "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2026-03-10\r\n";
    let mut latest = current.clone();
    let mut installer = None;
    let mut page = 1;
    loop {
        let path = format!("/repos/{REPOSITORY}/releases?per_page={RELEASES_PER_PAGE}&page={page}");
        let response = Response::get(w!("api.github.com"), &path, headers)?;
        let mut body = Vec::new();
        response
            .take(MAX_RELEASE_PAGE_SIZE + 1)
            .read_to_end(&mut body)?;
        if body.len() as u64 > MAX_RELEASE_PAGE_SIZE {
            return Err(io::Error::other(
                "The GitHub release response is too large.",
            ));
        }
        let releases: Vec<Release> = serde_json::from_slice(&body)?;
        let last_page = releases.len() < RELEASES_PER_PAGE;
        for release in releases {
            let Some(version) = release.tag_name.strip_prefix('v') else {
                continue;
            };
            let Ok(candidate) = Version::parse(version) else {
                continue;
            };
            if release.draft
                || release.prerelease != !candidate.pre.is_empty()
                || (release.prerelease
                    && (current.pre.is_empty() || !candidate.pre.as_str().starts_with("beta.")))
                || !candidate.cmp_precedence(&latest).is_gt()
            {
                continue;
            }
            let name = format!("RsTerminal_{version}_{arch}-setup.exe");
            let Some(asset) = release.assets.into_iter().find(|asset| {
                asset.name == name
                    && asset.state == "uploaded"
                    && (1..=MAX_INSTALLER_SIZE).contains(&asset.size)
            }) else {
                continue;
            };
            let Some(sha256) = asset.digest.as_deref().and_then(parse_sha256) else {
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
        if last_page {
            return Ok(installer);
        }
        page += 1;
    }
}

fn native_architecture() -> io::Result<&'static str> {
    let mut process = IMAGE_FILE_MACHINE::default();
    let mut native = IMAGE_FILE_MACHINE::default();
    // SAFETY: Both output arguments are valid for the duration of the call.
    unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, Some(&mut native))? };
    match native {
        IMAGE_FILE_MACHINE_AMD64 => Ok("x64"),
        IMAGE_FILE_MACHINE_ARM64 => Ok("arm64"),
        _ => Err(io::Error::other(
            "No installer is available for this Windows architecture.",
        )),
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
        return Err(io::Error::other(
            "Open RsTerminal without administrator privileges to install the update.",
        ));
    }
    let path = format!(
        "/{REPOSITORY}/releases/download/{}/{}",
        installer.tag, installer.name
    );
    let mut response = Response::get(w!("github.com"), &path, "")?.take(installer.size + 1);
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
        return Err(io::Error::other(
            "The downloaded installer did not pass verification.",
        ));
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

struct HttpHandle(*mut c_void);

impl HttpHandle {
    fn new(handle: *mut c_void) -> io::Result<Self> {
        if handle.is_null() {
            Err(io::Error::last_os_error())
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
    fn get(host: PCWSTR, path: &str, headers: &str) -> io::Result<Self> {
        let started = Instant::now();
        let path: Vec<_> = path.encode_utf16().chain([0]).collect();
        let headers: Vec<_> = headers.encode_utf16().collect();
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
            WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 15_000)?;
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
            WinHttpSendRequest(
                request.0,
                (!headers.is_empty()).then_some(headers.as_slice()),
                None,
                0,
                0,
                0,
            )?;
            WinHttpReceiveResponse(request.0, null_mut())?;
            let mut status = 0u32;
            let mut length = std::mem::size_of_val(&status) as u32;
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                none,
                Some((&mut status as *mut u32).cast()),
                &mut length,
                null_mut(),
            )?;
            if status != 200 {
                return Err(io::Error::other(format!("GitHub returned HTTP {status}.")));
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
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "The request to GitHub timed out.",
            ));
        }
        let mut count = 0;
        // SAFETY: WinHTTP writes at most the supplied buffer length and returns synchronously.
        unsafe {
            WinHttpReadData(
                self.request.0,
                buffer.as_mut_ptr().cast(),
                buffer.len().min(u32::MAX as usize) as u32,
                &mut count,
            )?;
        }
        Ok(count as usize)
    }
}
