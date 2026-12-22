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
pub(crate) fn open_path(path: &str) {
    let path = path.to_owned();
    // ShellExecuteW may pump the shell's message loop. Doing that inside a GPUI
    // event handler re-enters the app while it is borrowed, which aborts the
    // process. Hand the call to a worker thread instead
    std::thread::spawn(move || shell_open(&path));
}

#[cfg(target_os = "windows")]
fn shell_open(path: &str) {
    use std::os::windows::ffi::OsStrExt;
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

    let op: Vec<u16> = std::ffi::OsStr::new("open")
        .encode_wide()
        .chain(Some(0))
        .collect();
    let path_w: Vec<u16> = std::ffi::OsStr::new(path)
        .encode_wide()
        .chain(Some(0))
        .collect();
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
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".lnk") || lower.ends_with(".url") {
        match std::process::Command::new(explorer_path())
            .arg(path)
            .spawn()
        {
            Ok(_) => return,
            Err(err) => tracing::error!(%err, path, "Explorer fallback failed"),
        }
    }
    let err = AppError::Shell(code as i32);
    tracing::error!(%err, path, "failed to open path");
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

/// Absolute Explorer path, never resolved through PATH
#[cfg(target_os = "windows")]
fn explorer_path() -> std::path::PathBuf {
    std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join("explorer.exe")
}

#[cfg(target_os = "windows")]
pub(super) fn reveal_in_folder(path: &std::path::Path) {
    use std::os::windows::process::CommandExt;

    let arg = format!("/select,\"{}\"", path.display());
    if let Err(err) = std::process::Command::new(explorer_path())
        .raw_arg(arg)
        .spawn()
    {
        tracing::error!(%err, path = %path.display(), "failed to reveal path in Explorer");
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn open_path(_path: &str) {}

#[cfg(not(target_os = "windows"))]
fn reveal_in_folder(_path: &std::path::Path) {}
