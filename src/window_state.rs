#[cfg(windows)]
use iced::window::settings::platform::CornerPreference;
use iced::{Task, window};
#[cfg(windows)]
use windows::Win32::Foundation::HWND;

use crate::model::WindowState;
#[cfg(windows)]
use crate::model::Workspace;
use crate::{INITIAL_WINDOW_SIZE, Message};

#[cfg(windows)]
mod animation;
#[cfg(windows)]
mod placement;

#[cfg(windows)]
pub(crate) use animation::{FullscreenOrigin, PendingFrame};

#[cfg(windows)]
#[derive(Default)]
pub(crate) struct WindowTransition {
    pub frame: Option<PendingFrame>,
    pub close_requested: bool,
}

pub(super) fn restore(id: window::Id) -> Task<Message> {
    #[cfg(windows)]
    if let Some(placement) = placement::Placement::load() {
        return window::run(id, move |window| placement.restore(window)).then(move |restored| {
            if restored {
                Task::done(Message::RefreshWindowState(id))
            } else {
                fit_window(id)
            }
        });
    }
    fit_window(id)
}

fn fit_window(id: window::Id) -> Task<Message> {
    window::monitor_size(id).and_then(move |screen| {
        if screen.width < INITIAL_WINDOW_SIZE.width || screen.height < INITIAL_WINDOW_SIZE.height {
            window::maximize(id, true).chain(Task::done(Message::RefreshWindowState(id)))
        } else {
            Task::none()
        }
    })
}

fn save_and_close(id: window::Id) -> Task<Message> {
    #[cfg(windows)]
    return window::mode(id).then(move |mode| {
        if mode == window::Mode::Fullscreen {
            window::close(id)
        } else {
            window::run(id, placement::capture)
                .then(save_placement)
                .chain(window::close(id))
        }
    });
    #[cfg(not(windows))]
    window::close(id)
}

#[cfg(windows)]
fn save_placement(placement: Option<placement::Placement>) -> Task<Message> {
    let Some(placement) = placement else {
        return Task::none();
    };
    // sync_all can stall even an async task polling the transition in the same batch.
    // Keep the write off both the window and animation threads.
    let (done, saved) = iced::futures::channel::oneshot::channel();
    if let Err(error) = std::thread::Builder::new()
        .name("rs-terminal-window-placement".into())
        .spawn(move || {
            placement.save();
            let _ = done.send(());
        })
    {
        eprintln!("Could not save window placement: {error}");
    }
    Task::future(saved).discard()
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum WindowAction {
    Drag,
    Resize(window::Direction),
    Minimize,
    MaximizeOrRestore,
    Close,
    Fullscreen,
}

impl WindowAction {
    pub(super) fn perform(self, id: window::Id) -> Task<Message> {
        match self {
            Self::Drag => window::drag(id),
            Self::Resize(direction) => window::drag_resize(id, direction),
            Self::Minimize => window::minimize(id, true),
            Self::Close => save_and_close(id),
            #[cfg(windows)]
            Self::Fullscreen | Self::MaximizeOrRestore => {
                read_window_state(id).map(move |current| Message::ChangeWindowState {
                    id,
                    current,
                    action: self,
                })
            }
            #[cfg(not(windows))]
            Self::Fullscreen | Self::MaximizeOrRestore => window::mode(id).then(move |mode| {
                let change = if mode == window::Mode::Fullscreen {
                    window::set_mode(id, window::Mode::Windowed)
                } else if matches!(self, Self::Fullscreen) {
                    window::set_mode(id, window::Mode::Fullscreen)
                } else {
                    window::toggle_maximize(id)
                };
                change.chain(Task::done(Message::RefreshWindowState(id)))
            }),
        }
    }
}

#[cfg(windows)]
impl Workspace {
    pub(crate) fn pending_window_frame(&self) -> Option<&PendingFrame> {
        self.window_transition.as_ref()?.frame.as_ref()
    }

    pub(super) fn change_window_state(
        &mut self,
        id: window::Id,
        current: WindowState,
        action: WindowAction,
    ) -> Task<Message> {
        use WindowState::*;
        if self.window_transition.is_some() {
            return Task::none();
        }
        self.window_transition = Some(WindowTransition::default());
        let origin = self.fullscreen_origin.take();
        let target = match (current, action) {
            (Fullscreen, _) if matches!(origin, Some(FullscreenOrigin::Maximized)) => Maximized,
            (Fullscreen, _) => Windowed,
            (_, WindowAction::Fullscreen) => Fullscreen,
            (Windowed, _) => Maximized,
            (Maximized, _) => Windowed,
        };
        // Invalidate outstanding reads so the target frame has the correct chrome
        // even when Windows briefly restores the window on the way to fullscreen.
        self.window_state_request += 1;
        self.window_state = target;
        window::run(id, move |window| {
            // Capture both coordinate systems before winit changes the window.
            let placement = (target == Fullscreen)
                .then(|| placement::capture(window))
                .flatten();
            let preview = animation::Preview::show(window, current, target, origin);
            (placement, preview)
        })
        .then(move |(placement, preview)| {
            let next_origin = match (current, target) {
                (Maximized, Fullscreen) => Some(FullscreenOrigin::Maximized),
                (Windowed, Fullscreen) => preview.as_ref().map(animation::Preview::origin),
                _ => None,
            };
            let change = apply_window_state(id, current, target);
            let transition = match preview {
                Some(preview) => preview.transition(id, change),
                None => change,
            };
            Task::batch([transition, save_placement(placement)]).chain(Task::done(
                Message::WindowTransitionFinished(id, next_origin),
            ))
        })
    }
}

#[cfg(windows)]
fn apply_window_state(id: window::Id, current: WindowState, target: WindowState) -> Task<Message> {
    use WindowState::*;
    match (current, target) {
        (_, Fullscreen) => {
            let mut prepare = set_corner_preference(id, CornerPreference::DoNotRound);
            if current == Maximized {
                // winit clips maximized frameless windows to the work area even in fullscreen.
                prepare = prepare.chain(window::maximize(id, false));
            }
            prepare.chain(window::set_mode(id, window::Mode::Fullscreen))
        }
        (Fullscreen, _) => {
            let mut restore = window::set_mode(id, window::Mode::Windowed);
            if target == Maximized {
                restore = restore.chain(window::maximize(id, true));
            }
            restore.chain(set_corner_preference(id, CornerPreference::Round))
        }
        _ => window::maximize(id, target == Maximized),
    }
}

pub(super) fn read_window_state(id: window::Id) -> Task<WindowState> {
    window::mode(id).then(move |mode| {
        if mode == window::Mode::Fullscreen {
            Task::done(WindowState::Fullscreen)
        } else {
            window::is_maximized(id).map(|maximized| {
                if maximized {
                    WindowState::Maximized
                } else {
                    WindowState::Windowed
                }
            })
        }
    })
}

#[cfg(windows)]
fn hwnd(window: &dyn window::Window) -> Option<HWND> {
    use iced::window::raw_window_handle::RawWindowHandle;
    let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    Some(HWND(handle.hwnd.get() as _))
}

#[cfg(windows)]
fn set_dwm_attribute(window: HWND, attribute: i32, value: i32) -> bool {
    use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
    // SAFETY: The caller owns or borrows a live window. These DWM attributes use 32-bit values.
    unsafe {
        DwmSetWindowAttribute(
            window.0,
            attribute as u32,
            (&raw const value).cast(),
            size_of::<i32>() as u32,
        ) >= 0
    }
}

#[cfg(windows)]
fn set_corner_preference(id: window::Id, preference: CornerPreference) -> Task<Message> {
    use windows_sys::Win32::Graphics::Dwm::DWMWA_WINDOW_CORNER_PREFERENCE;

    window::run(id, move |window| {
        if let Some(hwnd) = hwnd(window) {
            set_dwm_attribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, preference as i32);
        }
    })
    .discard()
}
