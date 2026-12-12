#[cfg(windows)]
use iced::window::settings::platform::CornerPreference;
use iced::{Task, window};

use crate::model::WindowState;
use crate::{INITIAL_WINDOW_SIZE, Message};

#[cfg(windows)]
mod placement;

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
            window::run(id, placement::save).then(move |_| window::close(id))
        }
    });
    #[cfg(not(windows))]
    window::close(id)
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
            Self::MaximizeOrRestore | Self::Fullscreen => window::mode(id).then(move |mode| {
                let change = if mode == window::Mode::Fullscreen {
                    set_window_mode(id, window::Mode::Windowed)
                } else if matches!(self, Self::Fullscreen) {
                    // Fullscreen changes the native restore rectangle. Keep the previous one.
                    let fullscreen = set_window_mode(id, window::Mode::Fullscreen);
                    #[cfg(windows)]
                    let fullscreen = window::run(id, placement::save).discard().chain(fullscreen);
                    fullscreen
                } else {
                    window::toggle_maximize(id)
                };
                change.chain(Task::done(Message::RefreshWindowState(id)))
            }),
        }
    }
}

fn set_window_mode(id: window::Id, mode: window::Mode) -> Task<Message> {
    let change_mode = window::set_mode(id, mode);
    #[cfg(target_os = "windows")]
    let change_mode = if mode == window::Mode::Fullscreen {
        set_corner_preference(id, CornerPreference::DoNotRound).chain(change_mode)
    } else {
        change_mode.chain(set_corner_preference(id, CornerPreference::Round))
    };
    change_mode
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

#[cfg(target_os = "windows")]
fn set_corner_preference(id: window::Id, preference: CornerPreference) -> Task<Message> {
    use iced::window::raw_window_handle::RawWindowHandle;
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute,
    };

    window::run(id, move |window| {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let preference = preference as i32;

        // SAFETY: Iced keeps the HWND valid during the callback, and DWM reads an i32.
        unsafe {
            DwmSetWindowAttribute(
                handle.hwnd.get() as _,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&raw const preference).cast(),
                std::mem::size_of_val(&preference) as u32,
            );
        }
    })
    .discard()
}
