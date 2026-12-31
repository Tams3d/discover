//! Starts Discover with Windows
//!
//! The per-user Run key needs no elevation and is removed with the profile.
//! Only the installer and the tray toggle write it - the app never re-adds it
//! behind the user's back.

use crate::error::AppError;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = crate::identity::APP_NAME;

/// Upper bound accepted for the startup command value
///
/// Well above any real Run entry, while capping the buffer allocated for
/// corrupted or tampered registry data
#[cfg(target_os = "windows")]
const MAX_AUTOSTART_VALUE_BYTES: u32 = 64 * 1024;

/// NTFS verbatim path prefix used by some startup entries
#[cfg(target_os = "windows")]
const VERBATIM_PREFIX: &str = r"\\?\";

/// True when Discover is registered to start with Windows
pub fn is_enabled() -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
        use windows_sys::Win32::System::Registry::{
            HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW,
        };

        let subkey = crate::platform::win::wide(RUN_KEY);
        let value_name = crate::platform::win::wide(VALUE_NAME);
        let mut size: u32 = 0;
        // SAFETY: subkey and value_name are NUL-terminated UTF-16 strings and
        // a null data pointer asks for the required byte size
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                value_name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if (status != ERROR_SUCCESS && status != ERROR_MORE_DATA)
            || size == 0
            || size > MAX_AUTOSTART_VALUE_BYTES
        {
            return false;
        }
        let units = (size as usize).div_ceil(std::mem::size_of::<u16>()).max(1);
        let mut buffer = vec![0u16; units];
        let mut size = (units * std::mem::size_of::<u16>()) as u32;
        // SAFETY: buffer is a writable UTF-16 buffer whose byte capacity is
        // passed in; it can hold the size reported by the first call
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
        if status != ERROR_SUCCESS {
            return false;
        }
        let end = buffer
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(buffer.len());
        let command = String::from_utf16_lossy(&buffer[..end]);
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        command_matches_exe(&command, &exe)
    }
    #[cfg(not(target_os = "windows"))]
    false
}

/// True when the registry command launches the given executable
///
/// Handles quoted and unquoted commands, slash direction and verbatim paths
#[cfg(target_os = "windows")]
fn command_matches_exe(command: &str, exe: &std::path::Path) -> bool {
    let command = command.trim();
    let target = if let Some(rest) = command.strip_prefix('"') {
        match rest.find('"') {
            Some(end) => &rest[..end],
            None => return false,
        }
    } else {
        command.split_whitespace().next().unwrap_or_default()
    };
    let target = target.replace('/', "\\");
    let target = target.strip_prefix(VERBATIM_PREFIX).unwrap_or(&target);
    let exe_text = exe.to_string_lossy();
    let exe_path = exe_text
        .as_ref()
        .strip_prefix(VERBATIM_PREFIX)
        .unwrap_or(exe_text.as_ref());
    let exe_path = exe_path.replace('/', "\\");
    target.eq_ignore_ascii_case(&exe_path)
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

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::command_matches_exe;
    use std::path::Path;

    #[test]
    fn matches_only_the_current_executable() {
        let exe = Path::new(r"C:\Apps\Discover.exe");

        assert!(command_matches_exe(r#""C:\Apps\Discover.exe""#, exe));
        assert!(command_matches_exe(
            r#""c:\apps\discover.EXE" --background"#,
            exe
        ));
        assert!(command_matches_exe(r"\\?\C:\Apps\Discover.exe", exe));
        assert!(!command_matches_exe(r#""C:\Old\Discover.exe""#, exe));
        assert!(!command_matches_exe("", exe));
    }
}
