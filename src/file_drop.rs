use std::cell::Cell;
use std::ffi::OsString;
use std::marker::PhantomData;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use iced::advanced::{Layout, Widget, layout, renderer, widget::Tree};
use iced::futures::channel::mpsc::{self, UnboundedSender};
use iced::window::raw_window_handle::RawWindowHandle;
use iced::{Element, Length, Point, Rectangle, Renderer, Size, Task, Theme, mouse, window};
use uuid::Uuid;
use windows::Win32::Foundation::{E_INVALIDARG, E_POINTER, HWND, POINT, POINTL};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl,
    OleInitialize, OleUninitialize, RegisterDragDrop, ReleaseStgMedium,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::core::{Error, Ref, Result, implement};

use crate::Message;
use crate::files::Listing;

pub(crate) struct OleApartment(PhantomData<Rc<()>>);

impl OleApartment {
    pub fn initialize() -> Option<Self> {
        // SAFETY: main keeps the guard on the window thread for the lifetime of the event loop.
        match unsafe { OleInitialize(None) } {
            Ok(()) => Some(Self(PhantomData)),
            Err(error) => {
                eprintln!("Could not initialize file drag and drop: {error}");
                None
            }
        }
    }
}

impl Drop for OleApartment {
    fn drop(&mut self) {
        // SAFETY: Each successful initialization is balanced on the same thread.
        unsafe { OleUninitialize() };
    }
}

#[derive(Clone, Default)]
pub(crate) struct DropArea(Arc<Mutex<Option<DropZone>>>);

impl DropArea {
    pub fn track<'a>(
        &'a self,
        target: Option<(Uuid, &'a Arc<Listing>)>,
        scale: f32,
    ) -> Element<'a, Message> {
        Element::new(AreaBounds {
            area: self,
            target,
            scale,
        })
    }

    pub fn clear(&self) {
        if let Ok(mut zone) = self.0.lock() {
            *zone = None;
        }
    }
}

#[derive(Clone)]
struct DropZone {
    bounds: Rectangle,
    tab: Uuid,
    listing: Arc<Listing>,
}

struct AreaBounds<'a> {
    area: &'a DropArea,
    target: Option<(Uuid, &'a Arc<Listing>)>,
    scale: f32,
}

impl Widget<Message, Theme, Renderer> for AreaBounds<'_> {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        layout::Node::new(limits.resolve(Length::Fill, Length::Fill, Size::ZERO))
    }

    fn draw(
        &self,
        _: &Tree,
        _: &mut Renderer,
        _: &Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let area = self.target.and_then(|(tab, listing)| {
            let bounds = layout.bounds().intersection(viewport)?;
            Some(DropZone {
                // OLE positions are converted to Windows logical pixels in zone_at.
                bounds: Rectangle {
                    x: bounds.x * self.scale,
                    y: bounds.y * self.scale,
                    width: bounds.width * self.scale,
                    height: bounds.height * self.scale,
                },
                tab,
                listing: listing.clone(),
            })
        });
        if let Ok(mut current) = self.area.0.lock() {
            *current = area;
        }
    }
}

pub(crate) fn listen(area: DropArea) -> Task<Message> {
    let (events, receiver) = mpsc::unbounded();
    let register = window::oldest().and_then(move |id| {
        let area = area.clone();
        let events = events.clone();
        window::run(id, move |window| {
            let Ok(handle) = window.window_handle() else {
                return;
            };
            let RawWindowHandle::Win32(handle) = handle.as_raw() else {
                return;
            };
            let hwnd = HWND(handle.hwnd.get() as _);
            let target: IDropTarget = FileDropTarget {
                hwnd,
                area,
                events,
                accepts_files: Cell::new(false),
            }
            .into();
            // SAFETY: Registration runs on the window's OLE thread. The window procedure
            // revokes registration on WM_DESTROY, releasing OLE's reference to the target.
            if let Err(error) = unsafe { RegisterDragDrop(hwnd, &target) } {
                eprintln!("Could not enable file drag and drop: {error}");
            }
        })
        .discard()
    });
    Task::batch([register, Task::run(receiver, |message| message)])
}

#[implement(IDropTarget, Agile = false)]
struct FileDropTarget {
    hwnd: HWND,
    area: DropArea,
    events: UnboundedSender<Message>,
    accepts_files: Cell<bool>,
}

impl FileDropTarget {
    fn zone_at(&self, point: &POINTL) -> Option<DropZone> {
        let mut point = POINT {
            x: point.x,
            y: point.y,
        };
        // SAFETY: This callback runs on the owner thread with its registered window handle.
        let dpi = unsafe {
            if !ScreenToClient(self.hwnd, &mut point).as_bool() {
                return None;
            }
            GetDpiForWindow(self.hwnd)
        };
        if dpi == 0 {
            return None;
        }
        let scale = 96.0 / dpi as f32;
        let position = Point::new(point.x as f32 * scale, point.y as f32 * scale);
        self.area
            .0
            .lock()
            .ok()?
            .as_ref()
            .filter(|zone| zone.bounds.contains(position))
            .cloned()
    }
}

impl IDropTarget_Impl for FileDropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        // SAFETY: The data object and the requested clipboard format live for the duration of the call.
        self.accepts_files.set(
            data.as_ref()
                .is_some_and(|data| unsafe { data.QueryGetData(&file_format()).is_ok() }),
        );
        copy_effect(effect, || {
            Ok(self.accepts_files.get() && self.zone_at(point).is_some())
        })
    }

    fn DragOver(
        &self,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        copy_effect(effect, || {
            Ok(self.accepts_files.get() && self.zone_at(point).is_some())
        })
    }

    fn DragLeave(&self) -> Result<()> {
        self.accepts_files.set(false);
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let accepts_files = self.accepts_files.replace(false);
        copy_effect(effect, || {
            let Some(zone) = self.zone_at(point).filter(|_| accepts_files) else {
                return Ok(false);
            };
            let sources = paths(data.ok()?)?;
            Ok(!sources.is_empty()
                && self
                    .events
                    .unbounded_send(Message::FilesDropped {
                        tab: zone.tab,
                        directory: zone.listing.path.clone(),
                        sources,
                    })
                    .is_ok())
        })
    }
}

fn copy_effect(effect: *mut DROPEFFECT, accept: impl FnOnce() -> Result<bool>) -> Result<()> {
    // SAFETY: OLE supplies a writable effect for the duration of each drag callback.
    let effect = unsafe { effect.as_mut() }.ok_or_else(|| Error::from_hresult(E_POINTER))?;
    let copy_allowed = effect.0 & DROPEFFECT_COPY.0 != 0;
    *effect = DROPEFFECT_NONE;
    if copy_allowed && accept()? {
        *effect = DROPEFFECT_COPY;
    }
    Ok(())
}

fn file_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP.0,
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
        ..FORMATETC::default()
    }
}

struct DataMedium(STGMEDIUM);

impl Drop for DataMedium {
    fn drop(&mut self) {
        // SAFETY: GetData transferred ownership of the medium to this guard.
        unsafe { ReleaseStgMedium(&mut self.0) };
    }
}

fn paths(data: &IDataObject) -> Result<Vec<PathBuf>> {
    // SAFETY: The requested HGLOBAL stays alive until the guard releases the medium.
    unsafe {
        let medium = DataMedium(data.GetData(&file_format())?);
        if medium.0.tymed != TYMED_HGLOBAL.0 as u32 || medium.0.u.hGlobal.0.is_null() {
            return Err(Error::from_hresult(E_INVALIDARG));
        }
        let drop = HDROP(medium.0.u.hGlobal.0);
        let count = DragQueryFileW(drop, u32::MAX, None);
        let mut paths = Vec::with_capacity(count as usize);
        for index in 0..count {
            let length = DragQueryFileW(drop, index, None) as usize;
            let mut name = vec![0; length + 1];
            if length == 0 || DragQueryFileW(drop, index, Some(&mut name)) as usize != length {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            paths.push(PathBuf::from(OsString::from_wide(&name[..length])));
        }
        Ok(paths)
    }
}
