use std::sync::OnceLock;

use iced::Color;
use iced::widget::{Svg, svg};

pub(crate) fn project_logo() -> Svg<'static> {
    static LOGO: OnceLock<svg::Handle> = OnceLock::new();
    let handle = LOGO.get_or_init(|| {
        svg::Handle::from_memory(include_bytes!("../design/RsTerminal-Icon.svg").as_slice())
    });
    svg(handle.clone()).width(24).height(24)
}

#[cfg(all(windows, target_env = "msvc"))]
pub(crate) fn set_native_icon(id: iced::window::Id) -> iced::Task<crate::Message> {
    use iced::window::raw_window_handle::RawWindowHandle;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        ICON_BIG, ICON_SMALL, LoadIconW, SendMessageW, WM_SETICON,
    };
    use windows_core::PCWSTR;

    iced::window::run(id, |window| {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let hwnd = HWND(handle.hwnd.get() as _);

        // SAFETY: The callback borrows a live window. LoadIconW shares the executable's icon handle.
        unsafe {
            let Ok(module) = GetModuleHandleW(PCWSTR::null()) else {
                return;
            };
            let resource = PCWSTR(std::ptr::without_provenance(1)); // APP_ICON_ID in build.rs.
            let Ok(icon) = LoadIconW(Some(HINSTANCE(module.0)), resource) else {
                return;
            };
            for kind in [ICON_BIG, ICON_SMALL] {
                SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(kind as usize)),
                    Some(LPARAM(icon.0 as isize)),
                );
            }
        }
    })
    .discard()
}

#[derive(Clone, Copy)]
pub(crate) enum Icon {
    Server,
    Folder,
    Down,
    Right,
    Plus,
    Close,
    Minimize,
    Maximize,
    Restore,
    Fullscreen,
    ExitFullscreen,
    Edit,
    Filter,
    FolderPlus,
    ServerPlus,
    Moon,
    Sun,
    File,
    Network,
    FolderOpen,
    Link,
    Up,
    Refresh,
    Reset,
    Locate,
    Trash,
    Move,
    Download,
    Copy,
    Terminal,
    CloseOthers,
    CloseRight,
    CloseLeft,
    Upload,
    Cut,
    Paste,
    SelectAll,
    Find,
    FirstMatch,
    LastMatch,
    Lock,
    Unlock,
    Crosshair,
    Pin,
    SplitRight,
    SplitDown,
    Detach,
    Settings,
    #[cfg(windows)]
    Update,
    Check,
}

// Each glyph keeps its native view box.
const GLYPHS: &[(u8, &str)] = &[
    (
        16,
        "<rect x='2.5' y='3' width='11' height='10' rx='2'/><path d='M2.5 8h11M5 5.5h.5M5 10.5h.5'/>",
    ),
    (
        20,
        "<path d='M2 5a1.5 1.5 0 0 1 1.5-1.5h4l2 2H16a1.5 1.5 0 0 1 1.5 1.5v7.5A1.5 1.5 0 0 1 16 16H3.5A1.5 1.5 0 0 1 2 14.5Z'/>",
    ),
    (10, "<path d='m1 3 4 4 4-4'/>"),
    (10, "<path d='m3 1 4 4-4 4'/>"),
    (16, "<path d='M2 8h12M8 2v12'/>"),
    (12, "<path d='m2 2 8 8m0-8-8 8'/>"),
    (16, "<path d='M2 8.5h12'/>"),
    (16, "<rect x='2' y='2.5' width='12' height='12' rx='1.5'/>"),
    (
        16,
        "<rect x='2' y='5' width='9' height='9' rx='1'/><path d='M5 5V3a1 1 0 0 1 1-1h7a1 1 0 0 1 1 1v7a1 1 0 0 1-1 1h-2'/>",
    ),
    (17, "<path d='M1 6V1h5m5 0h5v5m0 5v5h-5m-5 0H1v-5'/>"),
    (17, "<path d='M1 6H6V1M11 1V6H16M16 11H11V16M6 16V11H1'/>"),
    (
        16,
        "<path d='m10 3 3 3M2 14l3.5-.8L14 4.7 11.3 2 2.8 10.5Z'/>",
    ),
    (16, "<path d='M2 3h12L9.5 8v4l-3 1V8Z'/>"),
    (
        20,
        "<path d='M18 8V7a1.5 1.5 0 0 0-1.5-1.5H10l-2-2H3.5A1.5 1.5 0 0 0 2 5v10a1.5 1.5 0 0 0 1.5 1.5H9M12 14h6m-3-3v6'/>",
    ),
    (
        20,
        "<path d='M9 17.5H4a2 2 0 0 1-2-2v-11a2 2 0 0 1 2-2h12a2 2 0 0 1 2 2V9H2m3.5-3.25h2m-2 7h2M12 14h6m-3-3v6'/>",
    ),
    (
        16,
        "<path d='M7.5 2a6 6 0 1 0 6.5 8.3A5.6 5.6 0 0 1 7.5 2Z'/>",
    ),
    (
        16,
        "<circle cx='8' cy='8' r='3'/><path d='M8 1v2m0 10v2M1 8h2m10 0h2M3 3l1.4 1.4m7.2 7.2L13 13M3 13l1.4-1.4m7.2-7.2L13 3'/>",
    ),
    (16, "<path d='M4 2h5l3 3v9H4Zm5 0v3h3'/>"),
    (
        18,
        concat!(
            "<g transform='scale(.9)'>",
            "<rect x='7.5' y='2' width='5' height='4.5' rx='1.1'/>",
            "<rect x='2' y='13' width='5' height='4.5' rx='1.1'/>",
            "<rect x='13' y='13' width='5' height='4.5' rx='1.1'/>",
            "<path d='M10 6.5V10m-5.5 3v-3h11v3'/></g>",
        ),
    ),
    (
        18,
        concat!(
            "<g transform='scale(.9)'>",
            "<path d='M2 15V5q0-1.5 1.5-1.5H8l2 2h5q1.5 0 1.5 1.5v2'/>",
            "<path d='M2 15.5 4.3 9H18l-2.1 6.4q-.3 1-1.5 1H3.5q-1.2 0-1.5-.9Z'/></g>",
        ),
    ),
    (
        16,
        "<path d='m7 5 2-2a3 3 0 0 1 4 4l-2 2M9 11l-2 2a3 3 0 0 1-4-4l2-2M6 10l4-4'/>",
    ),
    (10, "<path d='m1 7 4-4 4 4'/>"),
    (
        16,
        "<path d='M13.5 3v3.5H10m3.5 0a5.75 5.75 0 1 0 .25 3.5'/>",
    ),
    (16, "<path d='M2 2.5v4h4M2 6.5a6 6 0 1 1 .5 4'/>"),
    (
        16,
        "<circle cx='8' cy='8' r='5'/><circle cx='8' cy='8' r='1'/><path d='M8 1v2m0 10v2M1 8h2m10 0h2'/>",
    ),
    (
        16,
        "<path d='M2.5 4h11M6 4V2h4v2M4 4l.6 10h6.8L12 4M6.8 7v4m2.4-4v4'/>",
    ),
    (
        16,
        "<path d='M13 5h-5L6 3H3a1 1 0 0 0-1 1v8a1 1 0 0 0 1 1h6M7 9h7m-3-3 3 3-3 3'/>",
    ),
    (16, "<path d='M8 2v8m-3-3 3 3 3-3M2 10v4h12v-4'/>"),
    (
        16,
        "<rect x='5' y='5' width='9' height='9' rx='1.5'/><path d='M11 2H3a1 1 0 0 0-1 1v8'/>",
    ),
    (
        16,
        "<rect x='1.5' y='2.5' width='13' height='11' rx='2'/><path d='m4 6 2 2-2 2m4.5 0h3'/>",
    ),
    (
        16,
        "<rect x='5.5' y='3' width='5' height='10' rx='1'/><path d='m1.5 6.7 2.5 2.6m0-2.6L1.5 9.3m10.5-2.6 2.5 2.6m0-2.6L12 9.3'/>",
    ),
    (
        16,
        "<rect x='2' y='3' width='5.5' height='10' rx='1'/><path d='m10 6 4 4m0-4-4 4'/>",
    ),
    (
        16,
        "<rect x='8.5' y='3' width='5.5' height='10' rx='1'/><path d='m2 6 4 4m0-4-4 4'/>",
    ),
    (16, "<path d='M8 10V2m-3 3 3-3 3 3M2 10v4h12v-4'/>"),
    (
        16,
        "<circle cx='4' cy='4' r='2'/><circle cx='4' cy='12' r='2'/><path d='m5.5 5.5 8 8m-8-3 8-8'/>",
    ),
    (
        16,
        "<path d='M5 3H3.5A1.5 1.5 0 0 0 2 4.5v9A1.5 1.5 0 0 0 3.5 15h9a1.5 1.5 0 0 0 1.5-1.5v-9A1.5 1.5 0 0 0 12.5 3H11M5 8h6m-6 3h6'/><rect x='5' y='1' width='6' height='4' rx='1'/>",
    ),
    (
        16,
        "<path d='M5 2H2v3m9-3h3v3m0 6v3h-3m-6 0H2v-3m3-6h6m-6 3h6m-6 3h6'/>",
    ),
    (16, "<circle cx='7' cy='7' r='4.25'/><path d='m10 10 4 4'/>"),
    (12, "<path d='M2.5 3h7M3 8.5l3-3 3 3'/>"),
    (12, "<path d='M2.5 9h7M3 3.5l3 3 3-3'/>"),
    (
        16,
        "<rect x='3' y='7' width='10' height='7' rx='1.5'/><path d='M5 7V5a3 3 0 0 1 6 0v2M8 10v1'/>",
    ),
    (
        16,
        "<rect x='3' y='7' width='10' height='7' rx='1.5'/><path d='M5 7V5a3 3 0 0 1 5.7-1.3M8 10v1'/>",
    ),
    (
        16,
        "<circle cx='8' cy='8' r='5'/><path stroke-linecap='butt' d='M8 1v4m0 6v4M1 8h4m6 0h4'/>",
    ),
    (
        16,
        "<path d='m9 1 6 6m-7-5-3 5-3 1 6 6 1-3 5-3M5 11l-4 4'/>",
    ),
    (
        16,
        "<rect x='1.5' y='2' width='13' height='12' rx='1.5'/><path d='M8 2v12'/>",
    ),
    (
        16,
        "<rect x='1.5' y='2' width='13' height='12' rx='1.5'/><path d='M1.5 8h13'/>",
    ),
    (16, "<path d='M7 3H2v11h11V9M8 8l6-6M9 2h5v5'/>"),
    (
        16,
        concat!(
            "<path stroke-width='1.4' d='",
            "M6.6 1 9.4 1 9.8 2.95A5.36 5.36 0 0 1 11.47 3.92",
            "L13.36 3.29 14.76 5.71 13.27 7.03A5.36 5.36 0 0 1 13.27 8.97",
            "L14.76 10.29 13.36 12.71 11.47 12.08A5.36 5.36 0 0 1 9.8 13.05",
            "L9.4 15 6.6 15 6.2 13.05A5.36 5.36 0 0 1 4.53 12.08",
            "L2.64 12.71 1.24 10.29 2.73 8.97A5.36 5.36 0 0 1 2.73 7.03",
            "L1.24 5.71 2.64 3.29 4.53 3.92A5.36 5.36 0 0 1 6.2 2.95",
            "Z'/><circle cx='8' cy='8' r='2.5'/>",
        ),
    ),
    #[cfg(windows)]
    (
        16,
        "<path d='M4.75 11.25h-.4a3.1 3.1 0 0 1-.15-6.2 4.3 4.3 0 0 1 8.15.95 2.63 2.63 0 0 1-.2 5.25h-.9M8 8.5V14m-1.8-1.8L8 14l1.8-1.8'/>",
    ),
    (16, "<path stroke-width='2.2' d='M4 8.6 6.9 11.5 12.5 5'/>"),
];

impl Icon {
    pub fn draw<'a>(self, color: Color) -> Svg<'a> {
        static HANDLES: OnceLock<Vec<svg::Handle>> = OnceLock::new();
        let handles = HANDLES.get_or_init(|| {
            GLYPHS.iter().map(|(size, path)| {
                let source = format!(
                    "<svg xmlns='http://www.w3.org/2000/svg' width='{size}' height='{size}' viewBox='0 0 {size} {size}' fill='none' stroke='white' stroke-width='1.6' stroke-linecap='round' stroke-linejoin='round'>{path}</svg>"
                );
                svg::Handle::from_memory(source.into_bytes())
            }).collect()
        });
        let size = f32::from(GLYPHS[self as usize].0);
        svg(handles[self as usize].clone())
            .width(size)
            .height(size)
            .style(move |_, _| svg::Style { color: Some(color) })
    }
}
