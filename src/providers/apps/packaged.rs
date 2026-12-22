//! Packaged (Store/UWP) app discovery through the shell Apps folder

use super::{APPS_FOLDER, AppEntry};

/// Adds Store/UWP apps from the shell Apps folder, launched by AUMID
#[cfg(windows)]
pub(super) fn scan_packaged_apps(
    apps: &mut Vec<AppEntry>,
    shortcut_exes: &std::collections::HashSet<String>,
    shortcut_names: &std::collections::HashSet<String>,
) {
    if let Err(err) = enumerate_packaged_apps(apps, shortcut_exes, shortcut_names) {
        tracing::debug!(%err, "failed to enumerate packaged apps");
    }
}

#[cfg(windows)]
fn enumerate_packaged_apps(
    apps: &mut Vec<AppEntry>,
    shortcut_exes: &std::collections::HashSet<String>,
    shortcut_names: &std::collections::HashSet<String>,
) -> windows::core::Result<()> {
    use windows::Win32::UI::Shell::{
        BHID_SFObject, FOLDERID_AppsFolder, IEnumIDList, IShellFolder, IShellItem, KF_FLAG_DEFAULT,
        SHCONTF_FOLDERS, SHCONTF_NONFOLDERS, SHCreateItemWithParent, SHGetKnownFolderItem,
        SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
    };

    use crate::platform::win::TaskMem;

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
        if hr.is_err() {
            break;
        }
        // Own the pidl immediately so every path frees it exactly once
        let Some(pidl) = TaskMem::new(child[0]) else {
            break;
        };

        // SAFETY: the pidl is a valid child of the shell folder; the created
        // item holds its own reference
        let item: windows::core::Result<IShellItem> =
            unsafe { SHCreateItemWithParent(None, &shell_folder, pidl.as_void_ptr().cast()) };
        drop(pidl);

        let Ok(item) = item else {
            continue;
        };
        // SAFETY: the item is alive and each returned string is shell-allocated
        let name = match unsafe { item.GetDisplayName(SIGDN_NORMALDISPLAY) } {
            Ok(pointer) => TaskMem::new(pointer.0),
            Err(_) => None,
        };
        // SAFETY: the item is alive and each returned string is shell-allocated
        let aumid = match unsafe { item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING) } {
            Ok(pointer) => TaskMem::new(pointer.0),
            Err(_) => None,
        };
        let (Some(name), Some(aumid)) = (name, aumid) else {
            continue;
        };
        let name_text = name.to_wide_string_lossy();
        let aumid_text = aumid.to_wide_string_lossy();

        if name_text.is_empty() || aumid_text.is_empty() {
            continue;
        }
        // Skip apps a Start Menu shortcut already launches, matched either
        // by the executable embedded in the AUMID (Microsoft.Office.WINWORD.EXE.15)
        // or by the display name (Figma)
        let aumid_lower = aumid_text.to_ascii_lowercase();
        let name_lower = name_text.to_lowercase();
        if shortcut_names.contains(&name_lower)
            || shortcut_exes
                .iter()
                .any(|exe| aumid_lower.contains(exe.as_str()))
        {
            continue;
        }
        apps.push(AppEntry {
            name_lower,
            name: name_text,
            launch: format!("{APPS_FOLDER}{aumid_text}").into(),
            shell: true,
            target: None,
            subtitle: "Windows app".to_owned(),
        });
    }
    Ok(())
}
