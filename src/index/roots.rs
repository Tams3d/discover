//! Volume and priority-directory discovery
//!
//! Environment lookups happen once and are cached for the process lifetime

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// A directory or volume the indexer scans
#[derive(Clone, Debug)]
pub struct ScanRoot {
    /// Absolute path of the root
    pub path: PathBuf,
    /// True when the root is a user document directory
    pub priority: bool,
    /// How the root is scanned
    pub kind: RootKind,
}

/// Scan strategy for a root
#[derive(Clone, Copy, Debug)]
pub enum RootKind {
    /// NTFS volume, indexed through the MFT
    #[cfg(windows)]
    NtfsVolume(char),
    /// Plain directory, indexed by walking it
    Directory,
}

/// Collects the volumes and directories that should be indexed
pub fn discover_roots() -> Vec<ScanRoot> {
    let mut roots = Vec::new();
    let mut seen = std::collections::HashSet::new();

    #[cfg(windows)]
    for letter in ntfs_volume_letters() {
        let path = PathBuf::from(format!("{letter}:\\"));
        push_root(
            &mut roots,
            &mut seen,
            path,
            false,
            RootKind::NtfsVolume(letter),
        );
    }

    for path in fallback_drive_roots() {
        let key = normalize_path(&path);
        if seen.contains(&key) {
            continue;
        }
        push_root(&mut roots, &mut seen, path, false, RootKind::Directory);
    }

    // Fallback: if no drives were discovered, index common user locations
    if roots.is_empty() {
        for path in priority_paths() {
            push_root(
                &mut roots,
                &mut seen,
                path.clone(),
                true,
                RootKind::Directory,
            );
        }
    }

    roots
}

fn push_root(
    roots: &mut Vec<ScanRoot>,
    seen: &mut std::collections::HashSet<String>,
    path: PathBuf,
    priority: bool,
    kind: RootKind,
) {
    if !path.exists() {
        return;
    }
    let key = normalize_path(&path);
    if !seen.insert(key) {
        return;
    }
    roots.push(ScanRoot {
        path,
        priority,
        kind,
    });
}

/// User document directories, looked up from the environment exactly once
pub fn priority_paths() -> &'static [PathBuf] {
    static PATHS: OnceLock<Vec<PathBuf>> = OnceLock::new();
    PATHS.get_or_init(collect_priority_paths)
}

fn collect_priority_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(user) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
        for name in [
            "Desktop",
            "Documents",
            "Downloads",
            "Pictures",
            "Videos",
            "Music",
            "Favorites",
            "Links",
            "Contacts",
            "Saved Games",
            "Searches",
            "3D Objects",
        ] {
            paths.push(user.join(name));
        }
    }
    if let Some(public) = std::env::var_os("PUBLIC").map(PathBuf::from) {
        for name in [
            "Desktop",
            "Documents",
            "Downloads",
            "Pictures",
            "Videos",
            "Music",
        ] {
            paths.push(public.join(name));
        }
    }
    for variable in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
        let Some(base) = std::env::var_os(variable).map(PathBuf::from) else {
            continue;
        };
        for name in [
            "Desktop",
            "Documents",
            "Downloads",
            "Pictures",
            "Videos",
            "Music",
        ] {
            paths.push(base.join(name));
        }
    }

    // Steam common locations; MFT covers them on NTFS, these help the walker
    for variable in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Some(base) = std::env::var_os(variable).map(PathBuf::from) {
            paths.push(base.join("Steam"));
        }
    }
    paths
}

/// Normalised prefixes of the priority directories
pub fn priority_prefixes() -> Vec<String> {
    priority_paths()
        .iter()
        .map(|path| normalize_path(path))
        .filter(|path| !path.is_empty())
        .collect()
}

/// Returns true when `path` is inside a priority directory
pub fn is_priority_path(path: &str, prefixes: &[String]) -> bool {
    prefixes.iter().any(|prefix| {
        starts_with_ignore_ascii_case(path, prefix)
            && (path.len() == prefix.len() || path.as_bytes().get(prefix.len()) == Some(&b'\\'))
    })
}

/// Case-insensitive ASCII prefix check
pub fn starts_with_ignore_ascii_case(value: &str, prefix: &str) -> bool {
    value.len() >= prefix.len()
        && value.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

fn normalize_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

fn fallback_drive_roots() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        drive_letters()
            .into_iter()
            .map(|letter| PathBuf::from(format!("{letter}:\\")))
            .filter(|path| path.is_dir())
            .collect()
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .into_iter()
            .collect()
    }
}

/// Local fixed, removable and RAM disks. Network drives are skipped by
/// default: crawling a share is slow and leaks directory listings off-machine
#[cfg(windows)]
fn drive_letters() -> Vec<char> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};

    // Documented GetDriveTypeW return values
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_RAMDISK: u32 = 6;
    // SAFETY: GetLogicalDrives has no pointers/aliases and returns a bitmask
    let mask = unsafe { GetLogicalDrives() };
    (0..26u32)
        .filter(|&i| (mask & (1 << i)) != 0)
        .map(|i| (b'A' + i as u8) as char)
        .filter(|&letter| {
            let root: Vec<u16> = format!("{letter}:\\\0").encode_utf16().collect();
            // SAFETY: root is a NUL-terminated UTF-16 string
            let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
            matches!(kind, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK)
        })
        .collect()
}

#[cfg(windows)]
fn ntfs_volume_letters() -> Vec<char> {
    drive_letters()
        .into_iter()
        .filter(|&letter| is_ntfs_volume(letter))
        .collect()
}

#[cfg(windows)]
fn is_ntfs_volume(letter: char) -> bool {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;

    let root: Vec<u16> = format!("{letter}:\\\0").encode_utf16().collect();
    let mut fs_name = [0u16; 32];
    // SAFETY: root is a valid NUL-terminated UTF-16 buffer; output pointers are valid
    // writable buffers with lengths matching the provided sizes, or null for unused fields
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    };
    if ok == 0 {
        return false;
    }
    let len = fs_name
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(fs_name.len());
    OsString::from_wide(&fs_name[..len])
        .to_string_lossy()
        .to_uppercase()
        == "NTFS"
}
