use std::path::PathBuf;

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
    /// Target handed to the shell when launching
    launch: String,
    /// Lowercase executable the target launches, when known
    target: Option<String>,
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
    // Packaged apps have no file to reveal, only a shell target
    let mut actions = vec![
        Action::Open(app.launch.clone()),
        Action::CopyText(app.launch.clone()),
    ];
    if !app.launch.starts_with(SHELL_PREFIX) {
        actions.insert(1, Action::RevealInFolder(PathBuf::from(&app.launch)));
    }
    Item {
        id: ItemId(format!("app:{}", app.launch)),
        title: app.name.clone(),
        subtitle: Some(app.subtitle.clone()),
        score,
        kind: Kind::App,
        actions,
    }
}

impl Provider for AppProvider {
    fn id(&self) -> &'static str {
        "apps"
    }

    fn query(&self, q: &Query, cancel: &CancelToken) -> Vec<Item> {
        if q.is_empty() {
            return Vec::new();
        }
        let needle = q.text.to_lowercase();
        let mut out = Vec::new();
        for app in &self.apps {
            if cancel.is_cancelled() {
                break;
            }
            let Some(score) = score_app(app, &needle) else {
                continue;
            };
            out.push(item(app, score));
        }
        out.sort_by(|a, b| b.score.total_cmp(&a.score));
        out
    }
}

fn score_app(app: &AppEntry, needle: &str) -> Option<f32> {
    let name = app.name_lower.as_bytes();
    let orig = app.name.as_bytes();
    let (tier, hit) = match app.name_lower.find(needle) {
        Some(hit) => (ranking::classify(name, orig, hit, needle.len()), hit),
        None if is_acronym(&app.name, needle) => (ranking::Tier::Acronym, 0),
        None if is_subsequence(&app.name_lower, needle) => (ranking::Tier::Fuzzy, 0),
        None => return None,
    };
    if !tier.is_allowed(needle.len()) {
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
                targets.insert(target.clone());
                if let Some(exe) = std::path::Path::new(target).file_name() {
                    shortcut_exes.insert(exe.to_string_lossy().to_ascii_lowercase());
                }
            }
            shortcut_names.insert(name.to_lowercase());
            let path = path.to_string_lossy().into_owned();
            // The shortcut itself is also a file hit; the app entry represents it
            targets.insert(path.to_ascii_lowercase());
            apps.push(AppEntry {
                name_lower: name.to_lowercase(),
                name,
                subtitle: path.clone(),
                launch: path,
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
            .then_with(|| {
                b.launch
                    .starts_with("shell:")
                    .cmp(&a.launch.starts_with("shell:"))
            })
            .then_with(|| a.launch.cmp(&b.launch))
    });
    apps.dedup_by(|a, b| a.name_lower == b.name_lower);
    // The same executable is often listed under several names (user and
    // machine Start Menu, the Startup folder); keep the first
    let mut seen_targets = std::collections::HashSet::new();
    apps.retain(|app| match &app.target {
        Some(target) => seen_targets.insert(target.clone()),
        None => true,
    });
    (apps, targets)
}

/// Executable an app entry launches, lowercased
fn app_target(path: &std::path::Path, ext: &str) -> Option<String> {
    #[cfg(windows)]
    {
        let target = if ext == "lnk" {
            shortcut_target(path)
        } else {
            Some(path.to_path_buf())
        };
        target.map(|target| target.to_string_lossy().to_ascii_lowercase())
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
fn shortcut_target(path: &std::path::Path) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStrExt;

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
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: wide is a NUL-terminated UTF-16 path that outlives the call
    unsafe { file.Load(PCWSTR(wide.as_ptr()), STGM_READ) }.ok()?;

    let mut buffer = [0u16; 260];
    // SAFETY: buffer is a valid writable UTF-16 buffer of the given length and
    // the find-data pointer is optional
    unsafe { link.GetPath(&mut buffer, std::ptr::null_mut(), 0) }.ok()?;
    let end = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    if end == 0 {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(&buffer[..end])))
}

#[cfg(test)]
#[path = "../../tests/apps.rs"]
mod tests;
