use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use iced::futures::channel::oneshot;
use iced::window::Window;
use iced::{Size, Task, window};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetClientRect, GetForegroundWindow, HWND_TOP, IsWindowVisible,
    SPI_GETCLIENTAREAANIMATION, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SetWindowPos, ShowWindow, SystemParametersInfoW, WS_DISABLED, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{BOOL, w};
use windows_sys::Win32::Foundation::RECT as DwmRect;
use windows_sys::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DWMWA_CLOAK, DWMWA_FREEZE_REPRESENTATION,
    DWMWA_TRANSITIONS_FORCEDISABLED, DwmFlush, DwmRegisterThumbnail, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties,
};

use super::{hwnd, set_dwm_attribute};
use crate::Message;
use crate::model::WindowState;

const DURATION: Duration = Duration::from_millis(165);
const FADE: Duration = Duration::from_millis(50);
// Includes the animation itself. A minimized window may never submit a frame.
const FRAME_DEADLINE: Duration = Duration::from_millis(230);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DisplayLayout {
    screen: RECT,
    work: RECT,
    dpi: u32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum FullscreenOrigin {
    Maximized,
    // Physical client coordinates for the preview only. Windows restores the actual window.
    Windowed {
        client: RECT,
        display: DisplayLayout,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct PendingFrame {
    id: window::Id,
    width: i32,
    height: i32,
    submitted: mpsc::Sender<()>,
}

impl PendingFrame {
    pub(crate) fn after_present(&self, size: Size) -> Task<Message> {
        let frame = self.clone();
        // iced defers window actions issued during a redraw until after present().
        window::run(self.id, move |window| {
            let Some(owner) = hwnd(window) else {
                return;
            };
            // SAFETY: The callback borrows the live window on its owning thread.
            let scale = unsafe { GetDpiForWindow(owner) } as f32 / 96.0;
            // Maximized -> fullscreen can also produce an intermediate restored layout.
            if (size.width * scale).round() as i32 == frame.width
                && (size.height * scale).round() as i32 == frame.height
            {
                let _ = frame.submitted.send(());
            }
        })
        .discard()
    }
}

fn bounds(window: &dyn Window) -> Option<RECT> {
    let owner = hwnd(window)?;
    let mut rect = RECT::default();
    let mut origin = POINT::default();
    // Match the client-only thumbnail, excluding the invisible maximized frame.
    // SAFETY: The owner is live and the output buffers last through both calls.
    unsafe {
        GetClientRect(owner, &mut rect).ok()?;
        if !ClientToScreen(owner, &mut origin).as_bool() {
            return None;
        }
    }
    (rect.right > 0 && rect.bottom > 0).then_some(RECT {
        left: origin.x,
        top: origin.y,
        right: origin.x + rect.right,
        bottom: origin.y + rect.bottom,
    })
}

pub(super) struct Preview {
    popup: isize,
    thumbnail: isize,
    display: DisplayLayout,
    from: RECT,
    to: Option<RECT>,
    blend: bool,
}

impl Preview {
    pub(super) fn show(
        window: &dyn Window,
        current: WindowState,
        target: WindowState,
        origin: Option<FullscreenOrigin>,
    ) -> Option<Self> {
        use WindowState::*;
        let owner = hwnd(window)?;
        let from = bounds(window)?;
        let mut enabled = BOOL::default();
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: The owner is live on the UI thread. All output buffers are sized
        // for the corresponding Win32 calls.
        unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                Some((&raw mut enabled).cast()),
                Default::default(),
            )
            .ok()?;
            if !enabled.as_bool() || GetForegroundWindow() != owner {
                return None;
            }
            let handle = MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST);
            if !GetMonitorInfoW(handle, &mut monitor).as_bool() {
                return None;
            }
            let screen = monitor.rcMonitor;
            let display = DisplayLayout {
                screen,
                work: monitor.rcWork,
                dpi: GetDpiForWindow(owner),
            };
            let blend = matches!(
                (current, target),
                (Windowed, Fullscreen) | (Fullscreen, Windowed)
            );
            let to = match (current, target, origin) {
                (_, Fullscreen, _) => Some(screen),
                (Windowed, Maximized, _) => Some(display.work),
                (
                    Fullscreen,
                    Windowed,
                    Some(FullscreenOrigin::Windowed {
                        client,
                        display: old,
                    }),
                ) if old == display => Some(client),
                // A display change can invalidate the old screen coordinates.
                _ => None,
            };
            let popup = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP,
                w!("STATIC"),
                w!(""),
                WS_POPUP | WS_DISABLED,
                screen.left,
                screen.top,
                screen.right - screen.left,
                screen.bottom - screen.top,
                // An owned popup can inherit the main window's DWM cloak.
                to.is_none().then_some(owner),
                None,
                None,
                None,
            )
            .ok()?;
            set_dwm_attribute(popup, DWMWA_TRANSITIONS_FORCEDISABLED, 1);
            let mut thumbnail = 0;
            if DwmRegisterThumbnail(popup.0, owner.0, &mut thumbnail) < 0 {
                let _ = DestroyWindow(popup);
                return None;
            }
            let preview = Self {
                popup: popup.0 as isize,
                thumbnail,
                display,
                from,
                to,
                blend,
            };
            if !preview.draw(from) || !set_dwm_attribute(owner, DWMWA_FREEZE_REPRESENTATION, 1) {
                drop(preview);
                let _ = DestroyWindow(popup);
                return None;
            }
            // With known endpoints the native resize and animation run in parallel.
            // Hide the larger client even if the first shrinking frame wins the race.
            set_dwm_attribute(owner, DWMWA_TRANSITIONS_FORCEDISABLED, 1);
            let _ = ShowWindow(popup, SW_SHOWNOACTIVATE);
            if !IsWindowVisible(popup).as_bool()
                || (to.is_some() && !set_dwm_attribute(owner, DWMWA_CLOAK, 1))
            {
                set_dwm_attribute(owner, DWMWA_FREEZE_REPRESENTATION, 0);
                set_dwm_attribute(owner, DWMWA_TRANSITIONS_FORCEDISABLED, 0);
                drop(preview);
                let _ = DestroyWindow(popup);
                return None;
            }
            Some(preview)
        }
    }

    pub(super) fn origin(&self) -> FullscreenOrigin {
        FullscreenOrigin::Windowed {
            client: self.from,
            display: self.display,
        }
    }

    pub(super) fn transition(self, id: window::Id, change: Task<Message>) -> Task<Message> {
        let preview = Arc::new(self);
        let motion = if let Some(to) = preview.to {
            preview.move_to(id, to, change)
        } else {
            let preview = Arc::clone(&preview);
            change.chain(
                window::run(id, bounds).and_then(move |to| preview.move_to(id, to, Task::none())),
            )
        };
        motion.chain(window::run(id, move |window| preview.dismiss(window)).discard())
    }

    fn dismiss(self: Arc<Self>, window: &dyn Window) {
        let popup = self.popup;
        if let Some(owner) = hwnd(window) {
            if self.to.is_some() {
                set_dwm_attribute(owner, DWMWA_CLOAK, 0);
            }
            set_dwm_attribute(owner, DWMWA_FREEZE_REPRESENTATION, 0);
            set_dwm_attribute(owner, DWMWA_TRANSITIONS_FORCEDISABLED, 0);
        }
        drop(self);
        // SAFETY: Called on the creating thread after the last frame, while the owner is live.
        unsafe {
            let _ = DestroyWindow(HWND(popup as _));
        }
    }

    fn draw(&self, rect: RECT) -> bool {
        let screen = self.display.screen;
        let properties = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_VISIBLE | DWM_TNP_RECTDESTINATION | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: DwmRect {
                left: rect.left - screen.left,
                top: rect.top - screen.top,
                right: rect.right - screen.left,
                bottom: rect.bottom - screen.top,
            },
            fVisible: 1,
            fSourceClientAreaOnly: 1,
            ..Default::default()
        };
        // SAFETY: The preview retains the registration through the last draw.
        unsafe { DwmUpdateThumbnailProperties(self.thumbnail, &properties) >= 0 }
    }

    fn move_to(self: &Arc<Self>, id: window::Id, to: RECT, change: Task<Message>) -> Task<Message> {
        let (submitted, frame) = mpsc::channel();
        // Start layout and PTY reflow immediately, while DWM moves the preview.
        // The sensor is installed after the native actions, including any restore.
        Task::batch([
            change.chain(Task::done(Message::AwaitWindowFrame(PendingFrame {
                id,
                width: to.right - to.left,
                height: to.bottom - to.top,
                submitted,
            }))),
            self.animate(id, to, frame),
        ])
    }

    fn animate(
        self: &Arc<Self>,
        id: window::Id,
        to: RECT,
        frame: mpsc::Receiver<()>,
    ) -> Task<Message> {
        let (handoff, reveal) = oneshot::channel();
        let (done, finished) = oneshot::channel();
        let preview = Arc::clone(self);
        // Wait for presentation off the window and iced executor threads.
        let _ = std::thread::Builder::new()
            .name("rs-terminal-window-animation".into())
            .spawn(move || {
                if preview.play(to, frame, &done) && preview.blend && !done.is_canceled() {
                    // Keep the old pixels opaque until the real window is behind them.
                    let (visible, start_fade) = mpsc::channel();
                    if handoff.send(visible).is_ok() && start_fade.recv_timeout(FADE).is_ok() {
                        preview.fade(&done);
                    }
                }
                drop(preview);
                let _ = done.send(());
            });
        let preview = Arc::clone(self);
        Task::future(reveal)
            .then(move |handoff| {
                let Ok(visible) = handoff else {
                    // No blend, or the animation worker could not start.
                    return Task::none();
                };
                let preview = Arc::clone(&preview);
                window::run(id, move |window| {
                    if preview.reveal(window, to) {
                        let _ = visible.send(());
                    }
                })
                .discard()
            })
            .chain(Task::future(finished).discard())
    }

    fn reveal(&self, window: &dyn Window, to: RECT) -> bool {
        let Some(owner) = hwnd(window) else {
            return false;
        };
        if bounds(window) != Some(to) {
            return false;
        }
        if self.to.is_none() {
            return true;
        }
        // A native fullscreen switch can reorder the two windows.
        // SAFETY: Both HWNDs are live until dismiss runs on this thread.
        unsafe {
            if GetForegroundWindow() == owner {
                let _ = SetWindowPos(
                    HWND(self.popup as _),
                    Some(HWND_TOP),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                );
            }
        }
        set_dwm_attribute(owner, DWMWA_CLOAK, 0)
    }

    fn play(&self, to: RECT, frame: mpsc::Receiver<()>, done: &oneshot::Sender<()>) -> bool {
        let from = self.from;
        let start = Instant::now();
        let mut submitted = false;
        while from != to && !done.is_canceled() {
            // If the new layout was already submitted, this refresh also covers
            // its presentation. No extra refresh is needed at the handoff.
            submitted = submitted || frame.try_recv().is_ok();
            // SAFETY: DwmFlush has no arguments and runs only on the animation worker.
            if unsafe { DwmFlush() } < 0 {
                return false;
            }
            let t = (start.elapsed().as_secs_f64() / DURATION.as_secs_f64()).min(1.0);
            // Large changes in scale need a gentle start as well as a gentle stop.
            let progress = if self.blend {
                t * t * (3.0 - 2.0 * t)
            } else {
                t * (2.0 - t)
            };
            let edge = |a: i32, b: i32| a + (f64::from(b - a) * progress).round() as i32;
            let rect = RECT {
                left: edge(from.left, to.left),
                top: edge(from.top, to.top),
                right: edge(from.right, to.right),
                bottom: edge(from.bottom, to.bottom),
            };
            if !self.draw(rect) {
                return false;
            }
            if t >= 1.0 {
                break;
            }
        }
        let remaining = FRAME_DEADLINE.saturating_sub(start.elapsed());
        if submitted {
            return true;
        }
        if done.is_canceled() || frame.recv_timeout(remaining).is_err() {
            return false;
        }
        // SAFETY: The first matching presentation arrived after the last animation flush.
        unsafe { DwmFlush() >= 0 }
    }

    fn fade(&self, done: &oneshot::Sender<()>) {
        let start = Instant::now();
        // SAFETY: The worker retains the thumbnail until the last opacity update.
        while !done.is_canceled() && unsafe { DwmFlush() } >= 0 {
            let t = (start.elapsed().as_secs_f64() / FADE.as_secs_f64()).min(1.0);
            let properties = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_OPACITY,
                opacity: (255.0 * (1.0 - t)).round() as u8,
                ..Default::default()
            };
            // SAFETY: DWM reads only the flagged property from this live buffer.
            if unsafe { DwmUpdateThumbnailProperties(self.thumbnail, &properties) } < 0 || t >= 1.0
            {
                break;
            }
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        // SAFETY: Each successful registration has exactly one owner.
        unsafe { DwmUnregisterThumbnail(self.thumbnail) };
    }
}
