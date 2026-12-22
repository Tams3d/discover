//! Shell actions for launcher results

use gpui_kit::App;

use crate::error::AppError;
use crate::providers::{Action, Item};

pub(super) fn open_item(item: &Item, cx: &mut App) {
    let Some(action) = item.actions.first() else {
        return;
    };
    dispatch_action(action, cx);
}

fn dispatch_action(action: &Action, cx: &mut App) {
    match action {
        Action::Open(path) => open_path(path),
        Action::RevealInFolder(path) => reveal_in_folder(path),
        Action::CopyText(text) => {
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.clone()));
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn open_path(path: &std::ffi::OsStr) {
    let path = path.to_os_string();
    // ShellExecuteW may pump the shell's message loop. Doing that inside a GPUI
    // event handler re-enters the app while it is borrowed, which aborts the
    // process. Hand the call to a worker thread instead
    std::thread::spawn(move || shell_open(&path));
}

#[cfg(target_os = "windows")]
fn shell_open(path: &std::ffi::OsStr) {
    use std::path::Path;

    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    // SAFETY: COM is initialised once on this worker thread and balanced below
    let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    if hr < 0 {
        tracing::warn!(hr, "failed to initialize COM before opening a path");
    }

    let op = crate::platform::win::wide("open");
    let path_w = crate::platform::win::wide_os(path);
    // SAFETY: all strings are NUL-terminated UTF-16 buffers that outlive the call
    let code = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            path_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    } as isize;

    // S_FALSE (1) still requires a matching CoUninitialize
    if hr >= 0 {
        // SAFETY: balances the successful CoInitializeEx above
        unsafe { CoUninitialize() };
    }

    if code > 32 {
        return;
    }

    // Explorer resolves shortcuts natively; the direct shell call can be
    // denied for them (observed for Start Menu .lnk files)
    let shortcut = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("lnk") || extension.eq_ignore_ascii_case("url")
        });
    if shortcut {
        match std::process::Command::new(explorer_path())
            .arg(path)
            .spawn()
        {
            Ok(_) => return,
            Err(err) => {
                tracing::error!(%err, path = %Path::new(path).display(), "Explorer fallback failed")
            }
        }
    }
    let err = AppError::shell(code as i32, path.to_string_lossy());
    tracing::error!(%err, path = %Path::new(path).display(), "failed to open path");
}

/// Opens a folder in the file manager
pub(crate) fn open_folder(directory: &std::path::Path) {
    #[cfg(target_os = "windows")]
    let command = explorer_path();
    #[cfg(not(target_os = "windows"))]
    let command = std::path::PathBuf::from("xdg-open");

    if let Err(err) = std::process::Command::new(command).arg(directory).spawn() {
        tracing::error!(%err, path = %directory.display(), "failed to open the folder");
    }
}

/// Absolute Explorer path from the Windows directory, never resolved through
/// PATH or an environment variable
#[cfg(target_os = "windows")]
fn explorer_path() -> std::path::PathBuf {
    use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;

    let fallback = || std::path::PathBuf::from(r"C:\Windows");
    let mut size = 260usize;
    let windows = loop {
        let mut buffer = vec![0u16; size];
        // SAFETY: buffer is writable for `size` UTF-16 units
        let len = unsafe { GetWindowsDirectoryW(buffer.as_mut_ptr(), size as u32) };
        if len == 0 {
            break fallback();
        }
        let len = len as usize;
        if len < size {
            break std::path::PathBuf::from(crate::platform::win::from_wide_os(&buffer));
        }
        if len >= 32_768 {
            break fallback();
        }
        size = len + 1;
    };
    windows.join("explorer.exe")
}

#[cfg(target_os = "windows")]
pub(super) fn reveal_in_folder(path: &std::path::Path) {
    use std::os::windows::process::CommandExt;

    let mut arg = std::ffi::OsString::from("/select,\"");
    arg.push(path.as_os_str());
    arg.push("\"");
    if let Err(err) = std::process::Command::new(explorer_path())
        .raw_arg(arg)
        .spawn()
    {
        tracing::error!(%err, path = %path.display(), "failed to reveal path in Explorer");
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn open_path(_path: &std::ffi::OsStr) {}

#[cfg(not(target_os = "windows"))]
fn reveal_in_folder(_path: &std::path::Path) {}
