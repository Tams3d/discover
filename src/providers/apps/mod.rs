use std::ffi::OsString;
use std::path::{Path, PathBuf};

mod packaged;

use super::{Action, CancelToken, Item, ItemId, Provider, Query};
use crate::ranking::{self, Features, Kind};

/// Prefix of shell namespace targets such as packaged apps
pub const SHELL_PREFIX: &str = "shell:";
/// The shell folder that lists packaged apps
pub const APPS_FOLDER: &str = "shell:AppsFolder\\";
/// Start Menu program folders, per-user and machine-wide
const START_MENU: &str = "Microsoft\\Windows\\Start Menu\\Programs";

#[derive(Clone, Debug)]
struct AppEntry {
    name: String,
    name_lower: String,
    /// Target handed to the shell when launching, kept as a native string
    launch: OsString,
    /// True when the launch target is a shell namespace path
    shell: bool,
    /// Native executable the target launches, when known
    target: Option<PathBuf>,
    /// Line shown under the name
    subtitle: String,
}

#[derive(Debug, Default)]
pub struct AppProvider {
    apps: Vec<AppEntry>,
    /// Lowercase executable paths these apps launch
    targets: std::collections::HashSet<String>,
}

impl AppProvider {
    pub fn load() -> Self {
        let (apps, targets) = scan_apps();
        Self { apps, targets }
    }

    /// Executable paths already represented by an app entry
    pub fn targets(&self) -> &std::collections::HashSet<String> {
        &self.targets
    }
}

fn item(app: &AppEntry, score: f32) -> Item {
    let launch_text = app.launch.to_string_lossy();
    // Packaged apps have no file to reveal, only a shell target
    let mut actions = vec![
        Action::Open(app.launch.clone()),
        Action::CopyText(launch_text.clone().into_owned()),
    ];
    if !app.shell {
        actions.insert(
            1,
            Action::RevealInFolder(PathBuf::from(app.launch.as_os_str())),
        );
    }
    Item {
        id: ItemId(format!("app:{launch_text}")),
        title: app.name.clone(),
        subtitle: Some(app.subtitle.clone()),
        score,
        kind: Kind::App,
        actions,
    }
}

impl Provider for AppProvider {
    fn query(&self, q: &Query, cancel: &CancelToken) -> Vec<Item> {
        if q.is_empty() {
            return Vec::new();
        }
        let needle = q.text.to_lowercase();
        let needle_chars = needle.chars().count();
        let mut out = Vec::with_capacity(self.apps.len());
        for app in &self.apps {
            if cancel.is_cancelled() {
                break;
            }
            let Some(score) = score_app(app, &needle, needle_chars) else {
                continue;
            };
            out.push(item(app, score));
        }
        out.sort_by(|a, b| b.score.total_cmp(&a.score));
        out
    }
}

fn score_app(app: &AppEntry, needle: &str, needle_chars: usize) -> Option<f32> {
    let name = app.name_lower.as_bytes();
    let orig = app.name.as_bytes();
    let needle_bytes = needle.len();
    let (tier, hit) = match app.name_lower.find(needle) {
        Some(hit) => (ranking::classify(name, orig, hit, needle_bytes), hit),
        None if is_acronym(&app.name, needle) => (ranking::Tier::Acronym, 0),
        None if is_subsequence(&app.name_lower, needle) => (ranking::Tier::Fuzzy, 0),
        None => return None,
    };
    if !tier.is_allowed(needle_chars) {
        return None;
    }
    let features = Features {
        name_len: app.name.len(),
        hit_pos: hit,
        ..Features::default()
    };
    Some(ranking::score(tier, Kind::App, &features))
}

fn is_acronym(name: &str, needle: &str) -> bool {
    let initials = name
        .split(|character: char| character.is_whitespace() || matches!(character, '-' | '_' | '.'))
        .filter_map(|word| word.chars().next())
        .collect::<String>()
        .to_lowercase();
    !needle.is_empty() && initials.starts_with(needle)
}

fn is_subsequence(name: &str, needle: &str) -> bool {
    let mut it = name.chars();
    needle
        .chars()
        .all(|wanted| it.by_ref().any(|found| found == wanted))
}

/// Collects app entries and the executables they launch
fn scan_apps() -> (Vec<AppEntry>, std::collections::HashSet<String>) {
    let mut roots = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) {
        roots.push(appdata.join(START_MENU));
    }
    if let Some(program_data) = std::env::var_os("ProgramData").map(PathBuf::from) {
        roots.push(program_data.join(START_MENU));
    }
    if let Some(user) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
        roots.push(user.join("Desktop"));
    }

    // COM is needed to resolve shortcuts and to enumerate packaged apps
    #[cfg(windows)]
    let _com = com_guard();
    let mut shortcut_exes = std::collections::HashSet::new();
    let mut shortcut_names = std::collections::HashSet::new();
    let mut targets = std::collections::HashSet::new();
    let mut apps = Vec::new();
    for root in roots {
        let walker = ignore::WalkBuilder::new(root)
            .follow_links(false)
            .max_depth(Some(5))
            // A plain directory scan: no ignore files, no hidden filtering
            .hidden(false)
            .ignore(false)
            .git_ignore(false)
            .git_global(false)
            .git_exclude(false)
            .build();
        for entry in walker {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    tracing::debug!(%err, "skipping unreadable app entry");
                    continue;
                }
            };
            let path = entry.path();
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            let ext = ext.to_ascii_lowercase();
            if ext != "lnk" && ext != "exe" {
                continue;
            }
            // Only top-level executables are apps; nested .exe files are
            // binaries shipped beside an app (helpers, uninstallers)
            if ext == "exe" && entry.depth() > 1 {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let name = stem.to_owned();
            let target = app_target(path, &ext);
            if let Some(target) = &target {
                targets.insert(target.to_string_lossy().to_ascii_lowercase());
                if let Some(exe) = target.file_name() {
                    shortcut_exes.insert(exe.to_string_lossy().to_ascii_lowercase());
                }
            }
            shortcut_names.insert(name.to_lowercase());
            let display_path = path.to_string_lossy().into_owned();
            // The shortcut itself is also a file hit; the app entry represents it
            targets.insert(display_path.to_ascii_lowercase());
            apps.push(AppEntry {
                name_lower: name.to_lowercase(),
                name,
                subtitle: display_path.clone(),
                // Launch uses the native path, not the lossy display string
                launch: path.as_os_str().to_os_string(),
                shell: false,
                target,
            });
        }
    }

    #[cfg(windows)]
    packaged::scan_packaged_apps(&mut apps, &shortcut_exes, &shortcut_names);

    // One entry per name; a real file entry wins over a shell target
    apps.sort_by(|a, b| {
        a.name_lower
            .cmp(&b.name_lower)
            .then_with(|| a.shell.cmp(&b.shell))
            .then_with(|| a.launch.cmp(&b.launch))
    });
    apps.dedup_by(|a, b| a.name_lower == b.name_lower);
    // The same executable is often listed under several names (user and
    // machine Start Menu, the Startup folder); keep the first
    let mut seen_targets = std::collections::HashSet::new();
    apps.retain(|app| match &app.target {
        Some(target) => seen_targets.insert(target.to_string_lossy().to_ascii_lowercase()),
        None => true,
    });
    (apps, targets)
}

/// Executable an app entry launches, kept as a native path
fn app_target(path: &Path, ext: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if ext == "lnk" {
            shortcut_target(path)
        } else {
            Some(path.to_path_buf())
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (path, ext);
        None
    }
}

/// Balances COM initialisation for the scanning thread
#[cfg(windows)]
struct ComGuard {
    owned: bool,
}

#[cfg(windows)]
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: balances the successful CoInitializeEx in `com_guard`
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

/// Initialises COM for the scanning thread
#[cfg(windows)]
fn com_guard() -> Option<ComGuard> {
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

    // SAFETY: initialises COM for this thread; the guard balances it
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if hr.is_err() && hr != RPC_E_CHANGED_MODE {
        tracing::debug!(?hr, "COM unavailable; skipping shell app discovery");
        return None;
    }
    // A changed mode means someone else owns the initialisation
    Some(ComGuard { owned: hr.is_ok() })
}

/// Resolves the executable a shortcut points at
#[cfg(windows)]
fn shortcut_target(path: &Path) -> Option<PathBuf> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{Interface, PCWSTR};

    // SAFETY: COM was initialised by `com_guard`; the shell link object is
    // created and released within this function
    let link: IShellLinkW =
        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let file: IPersistFile = link.cast().ok()?;
    let wide = crate::platform::win::wide_os(path.as_os_str());
    // SAFETY: wide is a NUL-terminated UTF-16 path that outlives the call
    unsafe { file.Load(PCWSTR(wide.as_ptr()), STGM_READ) }.ok()?;

    // `GetPath` has no size query: grow until the result is NUL-terminated
    // within the buffer instead of silently truncating a long target
    let mut size = 260usize;
    loop {
        let mut buffer = vec![0u16; size];
        // SAFETY: buffer is a valid writable UTF-16 buffer of the given
        // length and the find-data pointer is optional
        unsafe { link.GetPath(&mut buffer, std::ptr::null_mut(), 0) }.ok()?;
        let Some(end) = buffer.iter().position(|&unit| unit == 0) else {
            if size >= 32_768 {
                return None;
            }
            size = (size * 4).min(32_768);
            continue;
        };
        if end == 0 {
            return None;
        }
        return Some(PathBuf::from(crate::platform::win::from_wide_os(
            &buffer[..end],
        )));
    }
}

#[cfg(test)]
#[path = "../../tests/apps.rs"]
mod tests;
