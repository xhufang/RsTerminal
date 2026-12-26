use iced::{Task, clipboard};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::core::w;

use super::{Detail, SettingsTask, Workspace, scroll_to_top};
use crate::i18n::tr;
use crate::{Message, file_dialog, storage, update};

#[derive(Debug, Clone, Copy)]
pub(crate) enum Action {
    Releases,
    Repository,
    ConfigFolder,
    Diagnostics,
    Copy,
    Export,
}

fn finished(result: Result<Option<&'static str>, String>) -> Message {
    Message::Settings(super::Action::AboutFinished(result))
}

impl Workspace {
    pub(super) fn about_action(&mut self, action: Action) -> Task<Message> {
        let Some(dialog) = &mut self.settings_dialog else {
            return Task::none();
        };
        dialog.error = None;
        match action {
            Action::Releases | Action::Repository => {
                let suffix = if matches!(action, Action::Releases) {
                    "/releases"
                } else {
                    ""
                };
                let url = format!("https://github.com/{}{suffix}", update::REPOSITORY);
                dialog.settings_task = Some(SettingsTask::About("Opening browser…"));
                Task::perform(file_dialog::open_url(url), |opened| {
                    finished(
                        opened
                            .then_some(None)
                            .ok_or_else(|| tr("Could not open the browser.").into()),
                    )
                })
            }
            Action::ConfigFolder => {
                dialog.settings_task = Some(SettingsTask::About("Opening configuration folder…"));
                Task::perform(
                    async {
                        let folder = storage::config_dir()?;
                        std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
                        file_dialog::open_folder(folder)
                            .await
                            .then_some(None)
                            .ok_or_else(|| tr("Could not open the configuration folder.").into())
                    },
                    finished,
                )
            }
            Action::Diagnostics => {
                let report = diagnostics(self);
                self.settings_dialog.as_mut().unwrap().detail = Some(Detail::Diagnostics(report));
                scroll_to_top()
            }
            Action::Copy | Action::Export => {
                let Some(Detail::Diagnostics(report)) = &dialog.detail else {
                    return Task::none();
                };
                if matches!(action, Action::Copy) {
                    return clipboard::write(report.clone());
                }
                dialog.settings_task = Some(SettingsTask::About("Exporting diagnostics…"));
                file_dialog::save_diagnostics(report.clone(), finished)
            }
        }
    }
}

// Preview, clipboard and file share this exact allowlist. Do not serialize the
// workspace, configuration, environment or raw errors, which may contain secrets.
fn diagnostics(state: &Workspace) -> String {
    let appearance = state.current_appearance_settings();
    let build = windows_build().map_or_else(|| "unknown".into(), |build| build.to_string());
    format!(
        "RsTerminal {}\n\
         Windows build: {build}\n\
         Native architecture: {}\n\
         Application architecture: {}\n\
         Renderer: wgpu\n\
         Language: {:?}\n\
         Theme: {:?}\n\
         Interface scale: {}%\n\
         Terminal font size: {}\n\
         Configuration loaded: {}\n\
         SSH runtime initialized: {}\n\
         Concurrent transfer limit: {}\n",
        update::CURRENT_VERSION,
        update::native_architecture().unwrap_or("unknown"),
        std::env::consts::ARCH,
        appearance.language,
        appearance.theme,
        appearance.interface_scale,
        appearance.font_size,
        state.store.is_some(),
        state.ssh.is_some(),
        state.sftp_settings.max_concurrent,
    )
}

fn windows_build() -> Option<u32> {
    let mut value = [0u16; 32];
    let mut size = std::mem::size_of_val(&value) as u32;
    // SAFETY: The buffer remains writable for the full byte count passed to Windows.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(value.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    String::from_utf16_lossy(&value)
        .trim_end_matches('\0')
        .parse()
        .ok()
}
