mod browser;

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
use windows::Win32::Foundation::{ERROR_CANCELLED, HANDLE, HWND};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IServiceProvider,
};
use windows::Win32::UI::Shell::{
    FDE_OVERWRITE_RESPONSE, FDE_SHAREVIOLATION_RESPONSE, FDEOR_DEFAULT, FDESVR_DEFAULT,
    FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NODEREFERENCELINKS,
    FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog,
    IFileDialog, IFileDialogControlEvents, IFileDialogControlEvents_Impl, IFileDialogCustomize,
    IFileDialogEvents, IFileDialogEvents_Impl, IFileOpenDialog, IFolderView2, ILCreateFromPathW,
    ILFree, IShellBrowser, IShellItem, IShellItemArray, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
    SHELLEXECUTEINFOW, SHOpenFolderAndSelectItems, SID_SCommDlgBrowser, SID_STopLevelBrowser,
    SIGDN_FILESYSPATH, SVGIO_SELECTION, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{BOOL, HRESULT, HSTRING, Interface, Owned, PCWSTR, Ref, implement, w};

use crate::Message;
use crate::files::{DownloadDestination, valid_windows_name};
use crate::i18n::{tr, tr_format};

pub(crate) fn pick_download(
    request: Uuid,
    file_name: Option<Vec<u8>>,
    preferred: Option<PathBuf>,
) -> Task<Message> {
    pick_in_window(
        move |owner| {
            // Probe removable and network folders off the UI thread. Fall back
            // to Save As when a single remote name cannot be used on Windows.
            if let Some(folder) = &preferred
                && file_name
                    .as_deref()
                    .is_none_or(|name| std::str::from_utf8(name).is_ok_and(valid_windows_name))
                && folder.is_dir()
            {
                return Ok(Some(DownloadDestination::IntoDirectory(folder.clone())));
            }
            let choice = match file_name.as_deref() {
                Some(name) => PathChoice::Download(name),
                None => PathChoice::Folder(tr("Choose download folder")),
            };
            show_path(owner, choice).map(|path| {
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

#[derive(Clone, Copy, Debug)]
pub(crate) enum SettingsFolder {
    CommandHistory,
    Downloads,
}

pub(crate) fn pick_settings_folder(
    folder: SettingsFolder,
    complete: fn(Result<Option<PathBuf>, String>) -> Message,
) -> Task<Message> {
    pick_in_window(
        move |owner| {
            let title = match folder {
                SettingsFolder::Downloads => tr("Choose the default download folder"),
                SettingsFolder::CommandHistory => tr("Choose a parent folder for command history"),
            };
            show_path(owner, PathChoice::Folder(title))
        },
        complete,
    )
}

pub(crate) fn save_diagnostics(
    report: String,
    complete: fn(Result<Option<&'static str>, String>) -> Message,
) -> Task<Message> {
    pick_in_window(
        move |owner| {
            let Some(path) = show_path(owner, PathChoice::Diagnostics)? else {
                return Ok(None);
            };
            crate::storage::replace(&path, report.as_bytes())?;
            Ok(Some("Diagnostics exported."))
        },
        complete,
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
                return Task::done(complete(Err(tr(
                    "Could not open a file dialog for this window",
                )
                .into())));
            };
            let show = show.clone();
            Task::perform(on_shell_thread(move || show(owner)), complete)
        })
}

async fn on_shell_thread<T: Send + 'static>(
    show: impl FnOnce() -> windows::core::Result<T> + Send + 'static,
) -> Result<T, String> {
    let (send, receive) = oneshot::channel();
    std::thread::Builder::new()
        .name("rs-terminal-shell".into())
        .spawn(move || {
            // SAFETY: This dedicated thread owns all the shell's COM interfaces.
            let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }
                .and_then(|()| {
                    let _apartment = ComApartment;
                    show()
                })
                .map_err(|error| error.to_string());
            let _ = send.send(result);
        })
        .map_err(|error| error.to_string())?;
    receive
        .await
        .map_err(|_| tr("The Windows shell operation ended unexpectedly").to_owned())?
}

pub(crate) async fn open_url(url: String) -> bool {
    on_shell_thread(move || browser::open(&url)).await.is_ok()
}

// Only open a configured or user-selected directory here. Paths printed by a
// terminal still go through the drive-only checks in reveal_path.
pub(crate) async fn open_folder(folder: PathBuf) -> bool {
    on_shell_thread(move || {
        use std::path::{Component, Prefix};
        let Some(Component::Prefix(prefix)) = folder.components().next() else {
            return Err(windows::Win32::Foundation::E_INVALIDARG.into());
        };
        let allowed = match prefix.kind() {
            Prefix::Disk(_) => true,
            Prefix::UNC(server, share) => !server.is_empty() && !share.is_empty(),
            _ => false,
        };
        if !allowed || !folder.is_absolute() || !folder.metadata()?.is_dir() {
            return Err(windows::Win32::Foundation::E_INVALIDARG.into());
        }
        let name = HSTRING::from(folder.as_os_str());
        shell_open(HWND::default(), w!("explore"), &name).map(drop)
    })
    .await
    .is_ok()
}

pub(crate) async fn reveal_path(path: PathBuf) -> bool {
    on_shell_thread(move || {
        use std::path::{Component, Prefix};
        if !matches!(path.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
            || !path.is_absolute() {
            return Err(windows::Win32::Foundation::E_INVALIDARG.into());
        }
        let path = std::path::absolute(path)?;
        let metadata = path.metadata()?;
        let name = HSTRING::from(path.as_os_str());
        if metadata.is_dir() {
            return shell_open(HWND::default(), w!("explore"), &name).map(drop);
        }
        // Select files in Explorer. Never invoke the default verb of a file printed by a shell.
        // SAFETY: The absolute PIDL is owned by this thread until the shell call returns.
        unsafe {
            let item = ILCreateFromPathW(&name);
            if item.is_null() {
                return Err(windows::core::Error::from_thread());
            }
            let result = SHOpenFolderAndSelectItems(item, None, 0);
            ILFree(Some(item));
            result
        }
    }).await.is_ok()
}

fn shell_open(
    owner: HWND,
    verb: PCWSTR,
    target: &HSTRING,
) -> windows::core::Result<Option<Owned<HANDLE>>> {
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        hwnd: owner,
        lpVerb: verb,
        lpFile: PCWSTR(target.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    if !owner.is_invalid() {
        launch.fMask |= SEE_MASK_NOCLOSEPROCESS;
    }
    // SAFETY: Both strings stay live through the call. Any returned process handle
    // belongs to us, including when a browser starts a short-lived launcher.
    unsafe {
        ShellExecuteExW(&mut launch)?;
        Ok((!launch.hProcess.is_invalid()).then(|| Owned::new(launch.hProcess)))
    }
}

struct ComApartment;

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: The guard exists only after successful initialization on this thread.
        unsafe { CoUninitialize() };
    }
}

enum PathChoice<'a> {
    Folder(&'a str),
    Download(&'a [u8]),
    Diagnostics,
}

fn show_path(owner: isize, choice: PathChoice<'_>) -> windows::core::Result<Option<PathBuf>> {
    // SAFETY: The picker owns this thread and keeps all COM interfaces on it.
    unsafe {
        let class = if matches!(choice, PathChoice::Folder(_)) {
            &FileOpenDialog
        } else {
            &FileSaveDialog
        };
        let dialog: IFileDialog = CoCreateInstance(class, None, CLSCTX_INPROC_SERVER)?;
        let mut options = dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
        match choice {
            PathChoice::Folder(title) => {
                options |= FOS_PICKFOLDERS;
                dialog.SetTitle(&HSTRING::from(title))?;
            }
            PathChoice::Download(name) => {
                // The transfer center handles conflicts, including Skip and Keep both.
                options |= FOS_NODEREFERENCELINKS;
                options &= !FOS_OVERWRITEPROMPT;
                dialog.SetFileName(&HSTRING::from(suggested_name(name)))?;
            }
            PathChoice::Diagnostics => {
                options |= FOS_NODEREFERENCELINKS | FOS_OVERWRITEPROMPT;
                dialog.SetTitle(&HSTRING::from(tr("Export diagnostics")))?;
                dialog.SetFileName(w!("RsTerminal-diagnostics.txt"))?;
                dialog.SetDefaultExtension(w!("txt"))?;
            }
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
        dialog.SetTitle(&HSTRING::from(tr("Choose files and folders to upload")))?;
        let controls: IFileDialogCustomize = dialog.cast()?;
        controls.AddPushButton(UPLOAD_SELECTED, &HSTRING::from(tr(UPLOAD_LABEL)))?;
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
            1 => HSTRING::from(tr("Upload 1 item")),
            2.. => HSTRING::from(tr_format!("Upload {count} items", "上传 {count} 项")),
            _ => HSTRING::from(tr(UPLOAD_LABEL)),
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
