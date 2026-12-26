use crate::i18n::tr_format;

use std::io;
use std::os::windows::ffi::OsStrExt;

use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows_core::{PCWSTR, w};

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const NAME: PCWSTR = w!("RsTerminal");

fn startup_command() -> Result<Vec<u16>, String> {
    let exe = std::env::current_exe().map_err(|error| {
        tr_format!(
            "Could not locate RsTerminal: {error}",
            "无法定位 RsTerminal：{error}"
        )
    })?;
    let quote = u16::from(b'"');
    Ok(std::iter::once(quote)
        .chain(exe.as_os_str().encode_wide())
        .chain([quote, 0])
        .collect())
}

pub(crate) fn enabled() -> Result<bool, String> {
    let command = startup_command()?;
    let mut value = vec![0u16; command.len()];
    let mut size = std::mem::size_of_val(value.as_slice()) as u32;
    // SAFETY: The buffer is writable for the requested byte count. A longer value
    // cannot match the current executable (e.g. a different installation).
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN,
            NAME,
            RRF_RT_REG_SZ,
            None,
            Some(value.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    match status {
        ERROR_SUCCESS => Ok(value == command),
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_MORE_DATA => Ok(false),
        error => Err(tr_format!(
            "Could not read the Windows startup entry: {}",
            "无法读取 Windows 启动项：{}",
            io::Error::from_raw_os_error(error.0 as i32)
        )),
    }
}

pub(crate) fn set_enabled(enable: bool) -> Result<(), String> {
    let status = if enable {
        let command = startup_command()?;
        // SAFETY: The quoted path includes a terminating NUL and stays live for the call.
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN,
                NAME,
                REG_SZ.0,
                Some(command.as_ptr().cast()),
                std::mem::size_of_val(command.as_slice()) as u32,
            )
        }
    } else {
        if !enabled()? {
            return Ok(());
        }
        // SAFETY: Only the current user's named RsTerminal value is removed.
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME) }
    };
    match status {
        ERROR_SUCCESS => Ok(()),
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND if !enable => Ok(()),
        error => Err(tr_format!(
            "Could not change the Windows startup entry: {}",
            "无法更改 Windows 启动项：{}",
            io::Error::from_raw_os_error(error.0 as i32)
        )),
    }
}
