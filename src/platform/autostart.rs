//! Starts Discover with Windows
//!
//! The per-user Run key needs no elevation and is removed with the profile.
//! Only the installer and the tray toggle write it - the app never re-adds it
//! behind the user's back.

use crate::error::AppError;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = crate::identity::APP_NAME;

/// True when Discover is registered to start with Windows
pub fn is_enabled() -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Foundation::ERROR_SUCCESS;
        use windows_sys::Win32::System::Registry::{
            HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW,
        };

        let subkey = crate::platform::win::wide(RUN_KEY);
        let value_name = crate::platform::win::wide(VALUE_NAME);
        let mut buffer = [0u16; 512];
        let mut size = (buffer.len() * std::mem::size_of::<u16>()) as u32;
        // SAFETY: subkey and value_name are NUL-terminated UTF-16 strings;
        // buffer is a writable output buffer whose byte size is passed in
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                value_name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buffer.as_mut_ptr() as *mut _,
                &mut size,
            )
        };
        status == ERROR_SUCCESS
    }
    #[cfg(not(target_os = "windows"))]
    false
}

/// Adds or removes the startup registration
pub fn set(enabled: bool) {
    #[cfg(target_os = "windows")]
    {
        let result = if enabled { register() } else { remove() };
        if let Err(err) = result {
            tracing::error!(%err, app = crate::identity::APP_NAME, "failed to change the startup entry");
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = enabled;
}

#[cfg(target_os = "windows")]
fn remove() -> Result<(), AppError> {
    use windows_sys::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
    };
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RegDeleteKeyValueW};

    let subkey = crate::platform::win::wide(RUN_KEY);
    let value_name = crate::platform::win::wide(VALUE_NAME);
    // SAFETY: both strings are NUL-terminated UTF-16 buffers
    let status =
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, subkey.as_ptr(), value_name.as_ptr()) };
    if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
        return Ok(());
    }
    Err(AppError::Registry(format!("RegDeleteKeyValueW: {status}")))
}

#[cfg(target_os = "windows")]
fn register() -> Result<(), AppError> {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
        RegCreateKeyExW, RegSetValueExW,
    };

    let exe = std::env::current_exe()?;
    // Keep the launched path as native UTF-16 instead of a lossy display string
    let mut command = vec![u16::from(b'"')];
    command.extend(exe.as_os_str().encode_wide());
    command.extend([u16::from(b'"'), 0]);
    let command_bytes = command
        .len()
        .checked_mul(std::mem::size_of::<u16>())
        .and_then(|bytes| u32::try_from(bytes).ok())
        .ok_or_else(|| AppError::Registry("startup command is too long".to_owned()))?;
    let subkey = crate::platform::win::wide(RUN_KEY);
    let value_name = crate::platform::win::wide(VALUE_NAME);

    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: subkey is a NUL-terminated UTF-16 string; key is a valid out
    // pointer; the security attribute and disposition pointers are optional
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            std::ptr::null_mut(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(AppError::Registry(format!("RegCreateKeyExW: {status}")));
    }

    // SAFETY: key was opened above; command is a NUL-terminated UTF-16 buffer
    // whose byte length is passed explicitly
    let status = unsafe {
        RegSetValueExW(
            key,
            value_name.as_ptr(),
            0,
            REG_SZ,
            command.as_ptr() as *const u8,
            command_bytes,
        )
    };
    // SAFETY: key is owned by this function and closed exactly once
    unsafe { RegCloseKey(key) };

    if status != ERROR_SUCCESS {
        return Err(AppError::Registry(format!("RegSetValueExW: {status}")));
    }
    Ok(())
}
