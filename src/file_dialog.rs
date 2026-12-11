use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::rc::Rc;

use iced::futures::channel::oneshot;
use iced::window::raw_window_handle::RawWindowHandle;
use iced::{Task, window};
use uuid::Uuid;
use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IServiceProvider,
};
use windows::Win32::UI::Shell::{
    FDE_OVERWRITE_RESPONSE, FDE_SHAREVIOLATION_RESPONSE, FDEOR_DEFAULT, FDESVR_DEFAULT,
    FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NODEREFERENCELINKS,
    FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog,
    IFileDialog, IFileDialogControlEvents, IFileDialogControlEvents_Impl, IFileDialogCustomize,
    IFileDialogEvents, IFileDialogEvents_Impl, IFileOpenDialog, IFolderView2, IShellBrowser,
    IShellItem, IShellItemArray, SID_SCommDlgBrowser, SID_STopLevelBrowser, SIGDN_FILESYSPATH,
    SVGIO_SELECTION,
};
use windows::core::{BOOL, HRESULT, HSTRING, Interface, Ref, implement, w};

use crate::Message;
use crate::files::{DownloadDestination, valid_windows_name};

pub(crate) fn pick_download(request: Uuid, file_name: Option<Vec<u8>>) -> Task<Message> {
    pick_in_window(
        move |owner| {
            show_path(owner, file_name.as_deref(), w!("Choose download folder")).map(|path| {
                path.map(|path| {
                    if file_name.is_some() {
                        DownloadDestination::SaveAs(path)
                    } else {
                        DownloadDestination::IntoDirectory(path)
                    }
                })
            })
        },
        move |result| Message::DownloadDestinationChosen { request, result },
    )
}

pub(crate) fn pick_history_folder() -> Task<Message> {
    pick_in_window(
        |owner| {
            show_path(
                owner,
                None,
                w!("Choose a parent folder for command history"),
            )
        },
        |result| {
            Message::CommandHistory(crate::model::CommandHistoryAction::LocationChosen(result))
        },
    )
}

pub(crate) fn pick_upload(request: Uuid) -> Task<Message> {
    pick_in_window(show_upload, move |result| Message::UploadSourcesChosen {
        request,
        result,
    })
}

fn pick_in_window<T: Send + 'static>(
    show: impl Fn(isize) -> windows::core::Result<Option<T>> + Clone + Send + 'static,
    complete: impl Fn(Result<Option<T>, String>) -> Message + Copy + Send + 'static,
) -> Task<Message> {
    window::oldest()
        .then(|id| {
            let Some(id) = id else {
                return Task::done(None);
            };
            window::run(id, |window| match window.window_handle().ok()?.as_raw() {
                RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
                _ => None,
            })
        })
        .then(move |owner| {
            let Some(owner) = owner else {
                return Task::done(complete(Err(
                    "Could not open a file dialog for this window".into(),
                )));
            };
            Task::perform(pick_on_thread(owner, show.clone()), complete)
        })
}

async fn pick_on_thread<T: Send + 'static>(
    owner: isize,
    show: impl FnOnce(isize) -> windows::core::Result<Option<T>> + Send + 'static,
) -> Result<Option<T>, String> {
    let (send, receive) = oneshot::channel();
    std::thread::Builder::new()
        .name("rs-terminal-file-dialog".into())
        .spawn(move || {
            // SAFETY: This dedicated thread owns all the dialog's COM interfaces.
            let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }
                .and_then(|()| {
                    let _apartment = ComApartment;
                    show(owner)
                })
                .map_err(|error| error.to_string());
            let _ = send.send(result);
        })
        .map_err(|error| error.to_string())?;
    receive
        .await
        .map_err(|_| "The file dialog closed unexpectedly".to_owned())?
}

struct ComApartment;

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: The guard exists only after successful initialization on this thread.
        unsafe { CoUninitialize() };
    }
}

fn show_path(
    owner: isize,
    file_name: Option<&[u8]>,
    folder_title: windows::core::PCWSTR,
) -> windows::core::Result<Option<PathBuf>> {
    // SAFETY: The picker owns this thread and keeps all COM interfaces on it.
    unsafe {
        let class = if file_name.is_none() {
            &FileOpenDialog
        } else {
            &FileSaveDialog
        };
        let dialog: IFileDialog = CoCreateInstance(class, None, CLSCTX_INPROC_SERVER)?;
        let mut options = dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
        if let Some(name) = file_name {
            // Downloads reject existing files, so the picker must not offer to overwrite them.
            options &= !FOS_OVERWRITEPROMPT;
            dialog.SetFileName(&HSTRING::from(suggested_name(name)))?;
        } else {
            options |= FOS_PICKFOLDERS;
            dialog.SetTitle(folder_title)?;
        }
        dialog.SetOptions(options)?;
        match dialog.Show(Some(HWND(owner as _))) {
            Ok(()) => {}
            Err(error) if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        }
        item_path(&dialog.GetResult()?).map(Some)
    }
}

const UPLOAD_SELECTED: u32 = 1;
const UPLOAD_LABEL: &str = "Upload selected items";

fn show_upload(owner: isize) -> windows::core::Result<Option<Vec<PathBuf>>> {
    let selected = Rc::new(RefCell::new(None));
    // SAFETY: The picker and its callback run in the same COM apartment.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(
            dialog.GetOptions()?
                | FOS_FORCEFILESYSTEM
                | FOS_PATHMUSTEXIST
                | FOS_FILEMUSTEXIST
                | FOS_ALLOWMULTISELECT
                | FOS_NODEREFERENCELINKS,
        )?;
        dialog.SetTitle(w!("Choose files and folders to upload"))?;
        let controls: IFileDialogCustomize = dialog.cast()?;
        controls.AddPushButton(UPLOAD_SELECTED, &HSTRING::from(UPLOAD_LABEL))?;
        controls.MakeProminent(UPLOAD_SELECTED)?;
        let events: IFileDialogEvents = UploadSelection {
            selected: selected.clone(),
        }
        .into();
        let cookie = dialog.Advise(&events)?;
        let result = dialog.Show(Some(HWND(owner as _)));
        dialog.Unadvise(cookie)?;
        match result {
            Ok(()) => {
                if let Some(paths) = selected.take() {
                    paths.map(Some)
                } else {
                    selected_paths(&dialog.GetResults()?).map(Some)
                }
            }
            Err(error) if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

#[implement(IFileDialogEvents, IFileDialogControlEvents, Agile = false)]
struct UploadSelection {
    selected: Rc<RefCell<Option<windows::core::Result<Vec<PathBuf>>>>>,
}

impl IFileDialogControlEvents_Impl for UploadSelection_Impl {
    fn OnButtonClicked(
        &self,
        controls: Ref<IFileDialogCustomize>,
        id: u32,
    ) -> windows::core::Result<()> {
        if id != UPLOAD_SELECTED {
            return Ok(());
        }
        let dialog: IFileOpenDialog = controls.ok()?.cast()?;
        let Ok(items) = upload_selection(&dialog) else {
            return Ok(());
        };
        let paths = selected_paths(&items);
        if paths.as_ref().is_ok_and(Vec::is_empty) {
            return Ok(());
        }
        // SAFETY: This callback owns the open dialog on its COM thread.
        unsafe { dialog.Close(HRESULT(0)) }?;
        self.selected.replace(Some(paths));
        Ok(())
    }

    fn OnItemSelected(
        &self,
        _: Ref<IFileDialogCustomize>,
        _: u32,
        _: u32,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnCheckButtonToggled(
        &self,
        _: Ref<IFileDialogCustomize>,
        _: u32,
        _: BOOL,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnControlActivating(
        &self,
        _: Ref<IFileDialogCustomize>,
        _: u32,
    ) -> windows::core::Result<()> {
        Ok(())
    }
}

impl IFileDialogEvents_Impl for UploadSelection_Impl {
    fn OnFileOk(&self, dialog: Ref<IFileDialog>) -> windows::core::Result<()> {
        let dialog: IFileOpenDialog = dialog.ok()?.cast()?;
        if let Ok(Some(paths)) = complete_view_selection(&dialog) {
            self.selected.replace(Some(Ok(paths)));
        }
        Ok(())
    }
    fn OnFolderChanging(
        &self,
        _: Ref<IFileDialog>,
        _: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnFolderChange(&self, dialog: Ref<IFileDialog>) -> windows::core::Result<()> {
        update_upload_label(dialog.ok()?)
    }
    fn OnSelectionChange(&self, dialog: Ref<IFileDialog>) -> windows::core::Result<()> {
        update_upload_label(dialog.ok()?)
    }
    fn OnShareViolation(
        &self,
        _: Ref<IFileDialog>,
        _: Ref<IShellItem>,
    ) -> windows::core::Result<FDE_SHAREVIOLATION_RESPONSE> {
        Ok(FDESVR_DEFAULT)
    }
    fn OnTypeChange(&self, _: Ref<IFileDialog>) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnOverwrite(
        &self,
        _: Ref<IFileDialog>,
        _: Ref<IShellItem>,
    ) -> windows::core::Result<FDE_OVERWRITE_RESPONSE> {
        Ok(FDEOR_DEFAULT)
    }
}

fn folder_view(dialog: &IFileDialog) -> windows::core::Result<IFolderView2> {
    let services: IServiceProvider = dialog.cast()?;
    // SAFETY: The active Shell view is accessed on the dialog's COM thread.
    unsafe {
        let browser: IShellBrowser = services
            .QueryService(&SID_STopLevelBrowser)
            .or_else(|_| services.QueryService(&SID_SCommDlgBrowser))?;
        browser.QueryActiveShellView()?.cast()
    }
}

fn upload_selection(dialog: &IFileOpenDialog) -> windows::core::Result<IShellItemArray> {
    // SAFETY: Both selection APIs are called while the dialog is open on this thread.
    unsafe {
        if let Ok(view) = folder_view(dialog)
            && let Ok(items) = view.GetSelection(false)
            && items.GetCount()? > 0
        {
            return Ok(items);
        }
        dialog.GetSelectedItems()
    }
}

fn complete_view_selection(
    dialog: &IFileOpenDialog,
) -> windows::core::Result<Option<Vec<PathBuf>>> {
    // SAFETY: OnFileOk permits GetResults, and the active view is still open.
    unsafe {
        let items = folder_view(dialog)?.GetSelection(false)?;
        let accepted = dialog.GetResults()?;
        let count = accepted.GetCount()?;
        if count == 0 || items.GetCount()? <= count {
            return Ok(None);
        }

        // The default button can return only the file portion of a mixed selection.
        // Preserve explicitly typed paths if they are outside the highlighted selection.
        let paths = selected_paths(&items)?;
        let accepted = selected_paths(&accepted)?;
        let matches_highlighted_items = {
            let highlighted: HashSet<_> = paths.iter().collect();
            accepted.iter().all(|path| highlighted.contains(path))
        };
        Ok(matches_highlighted_items.then_some(paths))
    }
}

fn update_upload_label(dialog: &IFileDialog) -> windows::core::Result<()> {
    let controls: IFileDialogCustomize = dialog.cast()?;
    // SAFETY: The dialog and its controls belong to the current callback's apartment.
    unsafe {
        let count = folder_view(dialog)
            .and_then(|view| view.ItemCount(SVGIO_SELECTION))
            .unwrap_or_default();
        let label = match count {
            1 => HSTRING::from("Upload 1 item"),
            2.. => HSTRING::from(format!("Upload {count} items")),
            _ => HSTRING::from(UPLOAD_LABEL),
        };
        controls.SetControlLabel(UPLOAD_SELECTED, &label)
    }
}

fn selected_paths(items: &IShellItemArray) -> windows::core::Result<Vec<PathBuf>> {
    // SAFETY: The array and each item remain alive while their filesystem paths are read.
    unsafe {
        (0..items.GetCount()?)
            .map(|index| item_path(&items.GetItemAt(index)?))
            .collect()
    }
}

fn item_path(item: &IShellItem) -> windows::core::Result<PathBuf> {
    // SAFETY: GetDisplayName allocates a null-terminated UTF-16 string with the COM allocator.
    unsafe {
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = PathBuf::from(OsString::from_wide(raw.as_wide()));
        CoTaskMemFree(Some(raw.0.cast()));
        Ok(path)
    }
}

fn suggested_name(name: &[u8]) -> String {
    let cleaned = String::from_utf8_lossy(name).replace(
        |ch: char| ch.is_control() || "<>:\"/\\|?*".contains(ch),
        "_",
    );
    let name = cleaned.trim_end_matches([' ', '.']);
    if name.is_empty() || !valid_windows_name(name) {
        "download".into()
    } else {
        name.into()
    }
}
