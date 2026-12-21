//! Packaged (Store/UWP) app discovery through the shell Apps folder

use super::AppEntry;

/// Adds Store/UWP apps from the shell Apps folder, launched by AUMID
#[cfg(windows)]
pub(super) fn scan_packaged_apps(apps: &mut Vec<AppEntry>) {
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

    // SAFETY: COM is initialised for this thread here and balanced below
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if hr.is_err() && hr != RPC_E_CHANGED_MODE {
        tracing::debug!(?hr, "COM unavailable; skipping packaged apps");
        return;
    }

    if let Err(err) = enumerate_packaged_apps(apps) {
        tracing::debug!(%err, "failed to enumerate packaged apps");
    }

    // SAFETY: balances the successful CoInitializeEx above
    unsafe { CoUninitialize() };
}

#[cfg(windows)]
fn enumerate_packaged_apps(apps: &mut Vec<AppEntry>) -> windows::core::Result<()> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{
        BHID_SFObject, FOLDERID_AppsFolder, IEnumIDList, IShellFolder, IShellItem, KF_FLAG_DEFAULT,
        SHCONTF_FOLDERS, SHCONTF_NONFOLDERS, SHCreateItemWithParent, SHGetKnownFolderItem,
        SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
    };

    // SAFETY: COM was initialised by the caller
    let folder: IShellItem =
        unsafe { SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)? };
    // SAFETY: the item is alive and the shell handler is requested
    let shell_folder: IShellFolder =
        unsafe { folder.BindToHandler(None, &BHID_SFObject as *const _)? };

    let mut enumerator: Option<IEnumIDList> = None;
    // SAFETY: no owner window and a valid out slot for the enumerator
    let hr = unsafe {
        shell_folder.EnumObjects(
            windows::Win32::Foundation::HWND(std::ptr::null_mut()),
            (SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0) as u32,
            &mut enumerator,
        )
    };
    hr.ok()?;
    let Some(enumerator) = enumerator else {
        return Ok(());
    };

    loop {
        let mut child = [std::ptr::null_mut()];
        // SAFETY: one item out slot; the shell allocates the returned pidl
        let hr = unsafe { enumerator.Next(&mut child, None) };
        let pidl = child[0];
        if hr.is_err() || pidl.is_null() {
            break;
        }

        // SAFETY: the pidl is a valid child of the shell folder; the created
        // item holds its own reference
        let item: windows::core::Result<IShellItem> =
            unsafe { SHCreateItemWithParent(None, &shell_folder, pidl) };
        // SAFETY: the pidl was allocated by the shell for this call
        unsafe { CoTaskMemFree(Some(pidl as *const _)) };

        let Ok(item) = item else {
            continue;
        };
        // SAFETY: the item is alive; both strings are shell-allocated
        let (name, aumid) = unsafe {
            (
                item.GetDisplayName(SIGDN_NORMALDISPLAY),
                item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING),
            )
        };
        let (Ok(name), Ok(aumid)) = (name, aumid) else {
            continue;
        };
        // SAFETY: both pointers are NUL-terminated UTF-16 strings returned by
        // the shell
        let (name_text, aumid_text) = unsafe {
            (
                String::from_utf16_lossy(name.as_wide()),
                String::from_utf16_lossy(aumid.as_wide()),
            )
        };
        // SAFETY: both buffers were allocated by the shell with CoTaskMemAlloc
        unsafe {
            CoTaskMemFree(Some(name.0 as *const _));
            CoTaskMemFree(Some(aumid.0 as *const _));
        }

        if name_text.is_empty() || aumid_text.is_empty() {
            continue;
        }
        apps.push(AppEntry {
            name_lower: name_text.to_lowercase(),
            name: name_text,
            launch: format!("shell:AppsFolder\\{aumid_text}"),
            subtitle: "Windows app".to_owned(),
        });
    }
    Ok(())
}
