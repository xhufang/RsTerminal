use iced::window::{Window, raw_window_handle::RawWindowHandle};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SW_SHOWNORMAL, SetWindowPlacement,
    WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED,
};

use crate::storage;

const FILE: &str = "window-placement.json";

#[derive(Serialize, Deserialize)]
pub(super) struct Placement {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    maximized: bool,
}

fn current(window: &dyn Window) -> Option<(HWND, WINDOWPLACEMENT)> {
    let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    let hwnd = HWND(handle.hwnd.get() as _);
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: Iced keeps the HWND live during window::run. The output has the advertised size.
    unsafe { GetWindowPlacement(hwnd, &mut placement) }.ok()?;
    Some((hwnd, placement))
}

pub(super) fn save(window: &dyn Window) {
    let Some((_, placement)) = current(window) else {
        return;
    };
    let rect = placement.rcNormalPosition;
    let maximized = placement.showCmd == SW_SHOWMAXIMIZED.0 as u32
        || (placement.showCmd == SW_SHOWMINIMIZED.0 as u32
            && placement.flags.contains(WPF_RESTORETOMAXIMIZED));
    let saved = Placement {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
        maximized,
    };
    if let Err(error) = storage::save_preference(FILE, &saved) {
        eprintln!("{error}");
    }
}

impl Placement {
    pub(super) fn load() -> Option<Self> {
        storage::load_preference(FILE)
    }

    pub(super) fn restore(&self, window: &dyn Window) -> bool {
        let Some((hwnd, mut placement)) = current(window) else {
            return false;
        };
        let Some(rect) = self.visible_rect() else {
            return false;
        };
        placement.rcNormalPosition = rect;
        placement.showCmd = if self.maximized {
            SW_SHOWMAXIMIZED
        } else {
            SW_SHOWNORMAL
        }
        .0 as u32;
        // SAFETY: Both the handle and placement were obtained from this live window.
        unsafe { SetWindowPlacement(hwnd, &placement) }.is_ok()
    }

    fn visible_rect(&self) -> Option<RECT> {
        let width = self.right.checked_sub(self.left)?;
        let height = self.bottom.checked_sub(self.top)?;
        if width <= 0 || height <= 0 {
            return None;
        }
        let rect = RECT {
            left: self.left,
            top: self.top,
            right: self.right,
            bottom: self.bottom,
        };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: The rectangle and sized output buffer live through both synchronous calls.
        unsafe {
            let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
            if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                return None;
            }
        }
        // WINDOWPLACEMENT uses workspace coordinates. Applying the taskbar offset
        // again here would move the window on every restart.
        let work = info.rcWork;
        let area = info.rcMonitor;
        let max_width = work.right - work.left;
        let max_height = work.bottom - work.top;
        if max_width <= 0 || max_height <= 0 {
            return None;
        }
        let width = width.min(max_width);
        let height = height.min(max_height);
        let left = self.left.clamp(area.left, area.left + max_width - width);
        let top = self.top.clamp(area.top, area.top + max_height - height);
        Some(RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        })
    }
}
