//! Starts Discover with Windows
//!
//! The per-user Run key needs no elevation and is removed with the profile
//! Debug builds are skipped so `cargo run` never registers a target
//! directory binary as a startup app

use crate::error::AppError;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = crate::identity::APP_NAME;

/// Ensures Discover launches at sign-in. Safe to call on every start
pub fn ensure_enabled() {
    if cfg!(debug_assertions) {
        tracing::debug!("skipping startup registration in a debug build");
        return;
    }
    #[cfg(target_os = "windows")]
    if let Err(err) = register() {
        tracing::error!(%err, app = crate::identity::APP_NAME, "failed to register for startup");
    }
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
    let subkey = crate::win::wide(RUN_KEY);
    let value_name = crate::win::wide(VALUE_NAME);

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
