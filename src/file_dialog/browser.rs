use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;

use windows::Win32::Foundation::{E_INVALIDARG, HWND, LPARAM, S_OK};
use windows::Win32::System::Threading::{
    GetProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Shell::{ASSOCF_IS_PROTOCOL, ASSOCSTR_EXECUTABLE, AssocQueryStringW};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetForegroundWindow, GetWindow,
    GetWindowLongW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SW_RESTORE,
    SetForegroundWindow, ShowWindowAsync, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, HSTRING, Owned, PCWSTR, PWSTR, w};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};

pub(super) fn open(url: &str) -> windows::core::Result<()> {
    let scheme = match url.split_once("://") {
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("https") => w!("https"),
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("http") => w!("http"),
        _ => return Err(E_INVALIDARG.into()),
    };

    let url = HSTRING::from(url);
    // SAFETY: Foreground handles are borrowed and may become invalid at any time.
    let owner = unsafe { GetForegroundWindow() };
    if window_pid(owner) != std::process::id() {
        return super::shell_open(HWND::default(), w!("open"), &url).map(drop);
    }

    // A browser can forward the URL to an existing process and exit immediately.
    // Let that process choose the right window, including when it has several.
    let windows = browser_windows(scheme);
    if let Some(&(_, pid)) = windows.first()
        && windows.iter().all(|&(_, other)| other == pid)
        && unsafe { GetForegroundWindow() } == owner
    {
        // SAFETY: Only grant foreground permission to the registered handler.
        let _ = unsafe { AllowSetForegroundWindow(pid) };
    }

    let launched = super::shell_open(owner, w!("open"), &url)?;
    if unsafe { GetForegroundWindow() } != owner {
        return Ok(());
    }

    if windows.is_empty() {
        // SAFETY: The process handle is owned until the end of this scope.
        if let Some(process) = launched {
            unsafe {
                let pid = GetProcessId(*process);
                if pid != 0 {
                    let _ = AllowSetForegroundWindow(pid);
                }
            }
        }
    } else if let &[(window, pid)] = windows.as_slice()
        && window_pid(window) == pid
        && on_current_desktop(window)
        && unsafe { GetForegroundWindow() } == owner
    {
        // Never guess between multiple windows or user profiles.
        // SAFETY: These calls tolerate a window closing after the PID check.
        unsafe {
            if IsIconic(window).as_bool() {
                let _ = ShowWindowAsync(window, SW_RESTORE);
            }
            let _ = SetForegroundWindow(window);
        }
    }
    Ok(())
}

fn window_pid(window: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: The output pointer is valid for the duration of the call.
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    pid
}

fn browser_windows(scheme: PCWSTR) -> Vec<(HWND, u32)> {
    let Some(executable) = handler_path(scheme) else {
        return Vec::new();
    };
    let mut windows = Vec::<HWND>::new();
    // SAFETY: EnumWindows invokes the callback synchronously on this thread.
    let enumerated =
        unsafe { EnumWindows(Some(collect_window), LPARAM((&raw mut windows) as isize)) };
    if enumerated.is_err() {
        return Vec::new();
    }
    let mut buffer = vec![0u16; executable.len() + 1];
    let expected = OsString::from_wide(&executable);
    windows
        .into_iter()
        .filter_map(|window| {
            let pid = window_pid(window);
            let mut len = buffer.len() as u32;
            // SAFETY: OpenProcess transfers ownership. The path buffer has len UTF-16 units.
            unsafe {
                let process =
                    Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
                QueryFullProcessImageNameW(
                    *process,
                    PROCESS_NAME_WIN32,
                    PWSTR(buffer.as_mut_ptr()),
                    &mut len,
                )
                .ok()?;
            }
            let path = &buffer[..len as usize];
            (path.len() == executable.len()
                && OsString::from_wide(path).eq_ignore_ascii_case(&expected))
            .then_some((window, pid))
        })
        .collect()
}

unsafe extern "system" fn collect_window(window: HWND, data: LPARAM) -> BOOL {
    // SAFETY: EnumWindows passes the live vector from browser_windows and a borrowed HWND.
    unsafe {
        if IsWindowVisible(window).as_bool()
            && GetWindow(window, GW_OWNER).is_err()
            && GetWindowLongW(window, GWL_EXSTYLE) as u32 & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE).0
                == 0
        {
            (*(data.0 as *mut Vec<HWND>)).push(window);
        }
    }
    BOOL(1)
}

fn on_current_desktop(window: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: DWMWA_CLOAKED writes a single DWORD into the supplied buffer.
    unsafe {
        IsWindowVisible(window).as_bool()
            && DwmGetWindowAttribute(
                window.0,
                DWMWA_CLOAKED as u32,
                (&raw mut cloaked).cast(),
                size_of::<u32>() as u32,
            ) >= 0
            && cloaked == 0
    }
}

fn handler_path(scheme: PCWSTR) -> Option<Vec<u16>> {
    let query = |out, len: &mut u32| {
        // SAFETY: Both inputs are static strings. The output is either null or sized by len.
        unsafe {
            AssocQueryStringW(
                ASSOCF_IS_PROTOCOL,
                ASSOCSTR_EXECUTABLE,
                scheme,
                w!("open"),
                out,
                len,
            )
        }
    };
    let mut len = 0;
    if query(None, &mut len).is_err() || len <= 1 {
        return None;
    }
    let mut path = vec![0u16; len as usize];
    if query(Some(PWSTR(path.as_mut_ptr())), &mut len) != S_OK {
        return None;
    }
    path.truncate(path.iter().position(|&unit| unit == 0)?);
    (!path.is_empty()).then_some(path)
}
