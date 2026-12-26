use std::cell::Cell;

use iced::futures::channel::oneshot;
use iced::{Task, window};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Shell::{
    DefSubclassProc, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
    RemoveWindowSubclass, SetWindowSubclass, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, HICON, ICON_SMALL, IDI_APPLICATION,
    IsIconic, LoadIconW, MF_STRING, PostMessageW, RegisterWindowMessageW, SW_HIDE, SW_RESTORE,
    SW_SHOW, SendMessageW, SetForegroundWindow, ShowWindow, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP, WM_GETICON, WM_LBUTTONUP, WM_NCDESTROY, WM_NULL,
    WM_RBUTTONUP,
};
use windows_core::{HSTRING, w};

use crate::Message;
use crate::i18n::tr;

const CALLBACK: u32 = WM_APP + 73;
const ICON_ID: u32 = 1;
const RESTORE: usize = 1;
const EXIT: usize = 2;

#[derive(Clone, Copy, Debug)]
pub(crate) enum TrayAction {
    Restore,
    Exit,
    Unavailable,
}

thread_local! {
    // RsTerminal has one main window. The subclass and window::run share its UI thread.
    static REPLY: Cell<Option<oneshot::Sender<TrayAction>>> = const { Cell::new(None) };
}

pub(crate) fn hide_to_tray(id: window::Id) -> Task<Message> {
    window::run(id, |window| {
        let hwnd = super::hwnd(window)?;
        let (sender, receiver) = oneshot::channel();
        // SAFETY: Install and remove the subclass on the owning thread. The reference
        // data is a message number, so Windows never holds a pointer into Rust state.
        unsafe {
            let restart = RegisterWindowMessageW(w!("TaskbarCreated"));
            if restart == 0
                || !SetWindowSubclass(hwnd, Some(callback), 1, restart as usize).as_bool()
            {
                return None;
            }
            if !add_icon(hwnd) {
                let _ = RemoveWindowSubclass(hwnd, Some(callback), 1);
                return None;
            }
            REPLY.set(Some(sender));
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        Some(receiver)
    })
    .then(|receiver| match receiver {
        Some(receiver) => Task::perform(receiver, |result| {
            Message::Tray(result.unwrap_or(TrayAction::Unavailable))
        }),
        None => Task::done(Message::Tray(TrayAction::Unavailable)),
    })
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    }
}

fn add_icon(hwnd: HWND) -> bool {
    // SAFETY: The window and the system both lend shared icon handles. The shell
    // copies the notification data synchronously.
    unsafe {
        let icon = SendMessageW(hwnd, WM_GETICON, Some(WPARAM(ICON_SMALL as usize)), None);
        let mut data = icon_data(hwnd);
        data.hIcon = if icon.0 != 0 {
            HICON(icon.0 as _)
        } else if let Ok(icon) = LoadIconW(None, IDI_APPLICATION) {
            icon
        } else {
            return false;
        };
        data.uCallbackMessage = CALLBACK;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        let mut tip = [0; 128];
        for (slot, unit) in tip.iter_mut().zip("RsTerminal".encode_utf16()) {
            *slot = unit;
        }
        data.szTip = tip;
        Shell_NotifyIconW(NIM_ADD, &data).as_bool()
    }
}

fn menu(hwnd: HWND) -> Option<TrayAction> {
    // SAFETY: The popup belongs to this callback and is destroyed on every path.
    unsafe {
        let mut point = POINT::default();
        GetCursorPos(&mut point).ok()?;
        let menu = CreatePopupMenu().ok()?;
        let command = if AppendMenuW(
            menu,
            MF_STRING,
            RESTORE,
            &HSTRING::from(tr("Open RsTerminal")),
        )
        .is_ok()
            && AppendMenuW(menu, MF_STRING, EXIT, &HSTRING::from(tr("Exit"))).is_ok()
        {
            let _ = SetForegroundWindow(hwnd);
            let choice = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                None,
                hwnd,
                None,
            );
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            choice.0 as usize
        } else {
            RESTORE
        };
        let _ = DestroyMenu(menu);
        match command {
            RESTORE => Some(TrayAction::Restore),
            EXIT => Some(TrayAction::Exit),
            _ => None,
        }
    }
}

fn finish(hwnd: HWND, action: Option<TrayAction>) {
    let Some(sender) = REPLY.take() else {
        return;
    };
    // SAFETY: The HWND is still valid inside the subclass. Detach before showing
    // the window, as ShowWindow synchronously dispatches additional messages.
    unsafe {
        let _ = RemoveWindowSubclass(hwnd, Some(callback), 1);
        let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd));
        if let Some(action) = action {
            let show = if IsIconic(hwnd).as_bool() {
                SW_RESTORE
            } else {
                SW_SHOW
            };
            let _ = ShowWindow(hwnd, show);
            let _ = SetForegroundWindow(hwnd);
            let _ = sender.send(action);
        }
    }
}

unsafe extern "system" fn callback(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    restart: usize,
) -> LRESULT {
    if message == CALLBACK && wparam.0 == ICON_ID as usize {
        let action = match lparam.0 as u32 {
            WM_LBUTTONUP => Some(TrayAction::Restore),
            WM_RBUTTONUP => menu(hwnd),
            _ => None,
        };
        if action.is_some() {
            finish(hwnd, action);
        }
        return LRESULT(0);
    }
    if message == WM_NCDESTROY {
        finish(hwnd, None);
    } else if message == restart as u32 && !add_icon(hwnd) {
        // Explorer restarted. Never leave a hidden window without a way back.
        finish(hwnd, Some(TrayAction::Unavailable));
    }
    // SAFETY: Forward all unhandled messages with the original window arguments.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}
