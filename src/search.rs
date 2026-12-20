#[cfg(windows)]
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;

#[cfg(windows)]
use std::ffi::OsString;
#[cfg(windows)]
use std::os::windows::ffi::OsStringExt;

use crate::error::CoreError;
use crate::rules::{Attributes, Decision, Rules, RulesConfig};

const BATCH_SIZE: usize = 5_000;
const CACHE_FILE_NAME: &str = "index-cache-v4.bin";
const CACHE_MAGIC: &[u8; 8] = b"DSCVCH4\0";

/// Bit flags from the Windows file attribute set.
#[cfg(windows)]
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
#[cfg(windows)]
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
#[cfg(windows)]
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;

#[derive(Clone, Debug)]
pub struct FileEntry {
    pub name: String,
    pub name_lower: String,
    pub path: String,
}

pub enum IndexBatch {
    Priority(Vec<FileEntry>),
    Regular(Vec<FileEntry>),
}

pub enum IndexMessage {
    /// Replace the whole in-memory index (cache load / fresh reindex complete).
    Replace {
        priority: Vec<FileEntry>,
        regular: Vec<FileEntry>,
    },
    /// Incremental entries for first-run indexing (no cache yet).
    Append {
        priority: Vec<FileEntry>,
        regular: Vec<FileEntry>,
    },
}

pub fn spawn_index(tx: mpsc::Sender<IndexMessage>) {
    thread::spawn(move || run_index(tx));
}

fn run_index(tx: mpsc::Sender<IndexMessage>) {
    let rules = match Rules::new(RulesConfig::default()) {
        Ok(rules) => rules,
        Err(err) => {
            tracing::error!(%err, "invalid exclusion rules; indexing without exclusions");
            Rules::empty()
        }
    };
    let rules_hash = rules.settings_hash();
    let prefixes = priority_prefixes();
    let cached = match load_cache(rules_hash) {
        Ok(cached) => cached,
        Err(err) => {
            tracing::warn!(%err, "index cache unavailable; starting from a full scan");
            Vec::new()
        }
    };
    let had_cache = !cached.is_empty();
    if had_cache {
        let (priority, regular) = split_priority_entries(cached, &prefixes);
        if tx
            .send(IndexMessage::Replace { priority, regular })
            .is_err()
        {
            tracing::debug!("launcher closed the index channel");
            return;
        }
    }

    let Some(fresh) = collect_fresh_index(&tx, had_cache, &prefixes, &rules) else {
        return;
    };
    if fresh.is_empty() && had_cache {
        return;
    }
    if let Err(err) = save_cache(&fresh, rules_hash) {
        tracing::warn!(%err, "failed to save the index cache");
    }
    let (priority, regular) = split_priority_entries(fresh, &prefixes);
    if tx
        .send(IndexMessage::Replace { priority, regular })
        .is_err()
    {
        tracing::debug!("launcher closed the index channel");
    }
}

fn collect_fresh_index(
    tx_out: &mpsc::Sender<IndexMessage>,
    had_cache: bool,
    prefixes: &[String],
    rules: &Rules,
) -> Option<Vec<FileEntry>> {
    let mut roots = discover_roots();
    if roots.is_empty() {
        return Some(Vec::new());
    }

    roots.sort_by_key(|root| u8::from(!root.priority));

    let (tx, rx) = mpsc::channel::<IndexBatch>();
    let worker_count = thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(4)
        .clamp(2, 8);
    let roots = std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from(
        roots,
    )));

    let prefixes = prefixes.to_vec();
    let rules = rules.clone();
    let handles = (0..worker_count)
        .map(|_| {
            let roots = std::sync::Arc::clone(&roots);
            let tx = tx.clone();
            let prefixes = prefixes.clone();
            let rules = rules.clone();
            thread::spawn(move || {
                while let Some(root) = next_root(&roots) {
                    index_root(root, &tx, &prefixes, &rules);
                }
            })
        })
        .collect::<Vec<_>>();
    drop(tx);

    let mut entries = Vec::new();
    while let Ok(batch) = rx.recv() {
        let (priority, regular) = match batch {
            IndexBatch::Priority(items) => (items, Vec::new()),
            IndexBatch::Regular(items) => (Vec::new(), items),
        };

        // On first run (no cache), stream batches so search works immediately.
        if !had_cache
            && tx_out
                .send(IndexMessage::Append {
                    priority: priority.clone(),
                    regular: regular.clone(),
                })
                .is_err()
        {
            tracing::debug!("launcher closed the index channel");
        }

        entries.extend(priority);
        entries.extend(regular);
    }

    for handle in handles {
        if handle.join().is_err() {
            tracing::error!("an index worker panicked");
        }
    }
    Some(entries)
}

fn split_priority_entries(
    entries: Vec<FileEntry>,
    prefixes: &[String],
) -> (Vec<FileEntry>, Vec<FileEntry>) {
    let mut priority = Vec::new();
    let mut regular = Vec::new();
    for entry in entries {
        if is_priority_path(&entry.path, prefixes) {
            priority.push(entry);
        } else {
            regular.push(entry);
        }
    }
    (priority, regular)
}

fn cache_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("AppData").join("Local"))
        })?;
    Some(base.join("discover").join(CACHE_FILE_NAME))
}

fn load_cache(rules_hash: u64) -> Result<Vec<FileEntry>, CoreError> {
    let Some(path) = cache_path() else {
        return Ok(Vec::new());
    };
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err.into()),
    };
    if bytes.len() < CACHE_MAGIC.len() + 12 || &bytes[..CACHE_MAGIC.len()] != CACHE_MAGIC {
        return Err(CoreError::InvalidCache("bad magic"));
    }

    let mut offset = CACHE_MAGIC.len();
    let stored_hash =
        read_u64(&bytes, &mut offset).ok_or(CoreError::InvalidCache("missing rules hash"))?;
    if stored_hash != rules_hash {
        return Err(CoreError::InvalidCache("exclusion rules changed"));
    }
    let count = read_u32(&bytes, &mut offset)
        .ok_or(CoreError::InvalidCache("missing entry count"))? as usize;
    // Never trust the stored count for allocation: cap it by what the file can hold.
    let mut entries = Vec::with_capacity(count.min(bytes.len().saturating_sub(offset) / 4));
    for _ in 0..count {
        let len = read_u32(&bytes, &mut offset)
            .ok_or(CoreError::InvalidCache("truncated entry length"))? as usize;
        let end = offset
            .checked_add(len)
            .ok_or(CoreError::InvalidCache("entry length overflow"))?;
        if end > bytes.len() {
            return Err(CoreError::InvalidCache("truncated entry"));
        }
        let path = String::from_utf8_lossy(&bytes[offset..end]).into_owned();
        offset = end;
        if path.is_empty() {
            continue;
        }
        let Some(name) = Path::new(&path).file_name() else {
            continue;
        };
        let name = name.to_string_lossy().into_owned();
        let name_lower = name.to_lowercase();
        entries.push(FileEntry {
            name,
            name_lower,
            path,
        });
    }
    Ok(entries)
}

fn save_cache(entries: &[FileEntry], rules_hash: u64) -> Result<(), CoreError> {
    let Some(path) = cache_path() else {
        return Ok(());
    };
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(parent)?;

    let mut out = Vec::with_capacity(entries.len().saturating_mul(72) + 20);
    out.extend_from_slice(CACHE_MAGIC);
    out.extend_from_slice(&rules_hash.to_le_bytes());
    out.extend_from_slice(&(entries.len().min(u32::MAX as usize) as u32).to_le_bytes());
    for entry in entries.iter().take(u32::MAX as usize) {
        let bytes = entry.path.as_bytes();
        out.extend_from_slice(&(bytes.len().min(u32::MAX as usize) as u32).to_le_bytes());
        out.extend_from_slice(&bytes[..bytes.len().min(u32::MAX as usize)]);
    }

    let tmp = path.with_extension("bin.tmp");
    std::fs::write(&tmp, out)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn read_u32(bytes: &[u8], offset: &mut usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let chunk = bytes.get(*offset..end)?;
    *offset = end;
    Some(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
}

fn read_u64(bytes: &[u8], offset: &mut usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let chunk = bytes.get(*offset..end)?;
    *offset = end;
    Some(u64::from_le_bytes([
        chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
    ]))
}

#[derive(Clone)]
struct ScanRoot {
    path: PathBuf,
    priority: bool,
    kind: RootKind,
}

#[derive(Clone, Copy)]
enum RootKind {
    #[cfg(windows)]
    NtfsVolume(char),
    Directory,
}

fn next_root(queue: &std::sync::Mutex<std::collections::VecDeque<ScanRoot>>) -> Option<ScanRoot> {
    let mut queue = queue
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    queue.pop_front()
}

fn discover_roots() -> Vec<ScanRoot> {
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

    // Fallback: if no drives were discovered, index common user locations.
    if roots.is_empty() {
        for path in priority_paths() {
            push_root(&mut roots, &mut seen, path, true, RootKind::Directory);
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

fn index_root(
    root: ScanRoot,
    tx: &mpsc::Sender<IndexBatch>,
    priority_prefixes: &[String],
    rules: &Rules,
) {
    #[cfg(not(windows))]
    let _ = priority_prefixes;
    match root.kind {
        #[cfg(windows)]
        RootKind::NtfsVolume(letter) => {
            match index_volume_mft(letter, priority_prefixes, tx, rules) {
                Ok(()) => return,
                Err(err) => {
                    tracing::warn!(
                        volume = %letter,
                        %err,
                        "MFT enumeration unavailable; falling back to a directory walk"
                    );
                }
            }
            index_directory(&root.path, root.priority, tx, priority_prefixes, rules);
        }
        RootKind::Directory => {
            index_directory(&root.path, root.priority, tx, priority_prefixes, rules)
        }
    }
}

fn send_batch(
    tx: &mpsc::Sender<IndexBatch>,
    priority: bool,
    entries: Vec<FileEntry>,
) -> Result<(), mpsc::SendError<IndexBatch>> {
    let batch = if priority {
        IndexBatch::Priority(entries)
    } else {
        IndexBatch::Regular(entries)
    };
    tx.send(batch)
}

fn priority_prefixes() -> Vec<String> {
    priority_paths()
        .into_iter()
        .map(|p| normalize_path(&p))
        .filter(|p| !p.is_empty())
        .collect()
}

fn is_priority_path(path: &str, prefixes: &[String]) -> bool {
    prefixes.iter().any(|prefix| {
        starts_with_ignore_ascii_case(path, prefix)
            && (path.len() == prefix.len() || path.as_bytes().get(prefix.len()) == Some(&b'\\'))
    })
}

fn starts_with_ignore_ascii_case(value: &str, prefix: &str) -> bool {
    value.len() >= prefix.len()
        && value.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    haystack.len() >= needle.len()
        && haystack
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

fn index_directory(
    path: &Path,
    root_priority: bool,
    tx: &mpsc::Sender<IndexBatch>,
    priority_prefixes: &[String],
    rules: &Rules,
) {
    let kept_rows = std::sync::Arc::new(std::sync::Mutex::new(Vec::<FileEntry>::new()));
    let filter_rows = std::sync::Arc::clone(&kept_rows);
    let filter_rules = rules.clone();
    let filter_prefixes = priority_prefixes.to_vec();

    let walker = ignore::WalkBuilder::new(path)
        .follow_links(false)
        .hidden(false)
        .require_git(false)
        .filter_entry(move |entry| {
            if entry.depth() == 0 {
                return true;
            }
            let path = entry.path().to_string_lossy().into_owned();
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
            let attributes = entry_attributes(entry);
            let priority = root_priority || is_priority_path(&path, &filter_prefixes);
            match filter_rules.decide(&path, &name, is_dir, attributes, priority) {
                Decision::Keep => true,
                Decision::Prune => {
                    // Keep the directory row itself, skip everything below it.
                    filter_rows
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(FileEntry {
                            name_lower: name.to_lowercase(),
                            name,
                            path,
                        });
                    false
                }
                Decision::Drop => false,
            }
        })
        .build();

    let mut priority_batch = Vec::with_capacity(BATCH_SIZE);
    let mut regular_batch = Vec::with_capacity(BATCH_SIZE);

    for item in walker {
        let item = match item {
            Ok(item) => item,
            Err(err) => {
                tracing::debug!(%err, "skipping unreadable index entry");
                continue;
            }
        };
        if item.depth() == 0 {
            continue;
        }
        let Some(name) = item.path().file_name().map(|name| name.to_string_lossy()) else {
            continue;
        };
        let path = item.path().to_string_lossy().into_owned();
        let priority = root_priority || is_priority_path(&path, priority_prefixes);
        let batch = if priority {
            &mut priority_batch
        } else {
            &mut regular_batch
        };
        batch.push(FileEntry {
            name_lower: name.to_lowercase(),
            name: name.into_owned(),
            path,
        });

        if batch.len() >= BATCH_SIZE {
            let out = std::mem::replace(batch, Vec::with_capacity(BATCH_SIZE));
            if let Err(err) = send_batch(tx, priority, out) {
                tracing::debug!(%err, "index consumer closed; stopping scan");
                return;
            }
        }
    }

    let kept_rows = kept_rows
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for row in kept_rows.iter() {
        let priority = root_priority || is_priority_path(&row.path, priority_prefixes);
        let batch = if priority {
            &mut priority_batch
        } else {
            &mut regular_batch
        };
        batch.push(row.clone());
        if batch.len() >= BATCH_SIZE {
            let out = std::mem::replace(batch, Vec::with_capacity(BATCH_SIZE));
            if let Err(err) = send_batch(tx, priority, out) {
                tracing::debug!(%err, "index consumer closed; stopping scan");
                return;
            }
        }
    }
    drop(kept_rows);

    for (priority, batch) in [(true, priority_batch), (false, regular_batch)] {
        if !batch.is_empty()
            && let Err(err) = send_batch(tx, priority, batch)
        {
            tracing::debug!(%err, "index consumer closed");
        }
    }
}

#[cfg(windows)]
fn entry_attributes(entry: &ignore::DirEntry) -> Attributes {
    use std::os::windows::fs::MetadataExt;
    match entry.metadata() {
        Ok(meta) => {
            let attributes = meta.file_attributes();
            Attributes {
                hidden: attributes & FILE_ATTRIBUTE_HIDDEN != 0,
                system: attributes & FILE_ATTRIBUTE_SYSTEM != 0,
            }
        }
        Err(err) => {
            tracing::debug!(%err, path = %entry.path().display(), "failed to read entry attributes");
            Attributes::default()
        }
    }
}

#[cfg(not(windows))]
fn entry_attributes(_entry: &ignore::DirEntry) -> Attributes {
    Attributes::default()
}

#[cfg(test)]
pub fn search(
    priority_entries: &[FileEntry],
    entries: &[FileEntry],
    query: &str,
    limit: usize,
) -> Vec<FileEntry> {
    search_stream(priority_entries, entries, query, limit, None, |_| {})
}

pub fn search_stream<F>(
    priority_entries: &[FileEntry],
    entries: &[FileEntry],
    query: &str,
    limit: usize,
    cancel: Option<(&std::sync::atomic::AtomicU64, u64)>,
    mut on_update: F,
) -> Vec<FileEntry>
where
    F: FnMut(&[FileEntry]),
{
    let query = query.trim();
    if query.is_empty() || limit == 0 {
        return Vec::new();
    }

    let query_lower = query.to_lowercase();
    let mut best: Vec<(u8, usize, usize, &FileEntry)> = Vec::with_capacity(limit);

    for (index, entry) in priority_entries.iter().chain(entries.iter()).enumerate() {
        if index % 4096 == 0
            && let Some((current, generation)) = cancel
            && current.load(std::sync::atomic::Ordering::Relaxed) != generation
        {
            break;
        }
        let Some(score) = match_score(entry, &query_lower) else {
            continue;
        };
        let name_len = entry.name.len();
        let path_len = entry.path.len();
        let worst = (score, name_len, path_len);
        let is_full = best.len() == limit;
        let mut changed = false;
        if is_full {
            let Some((idx, _)) = best
                .iter()
                .enumerate()
                .max_by_key(|(_, (s, n, p, _))| (*s, *n, *p))
            else {
                continue;
            };
            if worst < (best[idx].0, best[idx].1, best[idx].2) {
                best[idx] = (score, name_len, path_len, entry);
                changed = true;
            }
        } else {
            best.push((score, name_len, path_len, entry));
            changed = true;
        }

        if changed {
            let mut snapshot = best.clone();
            snapshot.sort_by_key(|a| (a.0, a.1, a.2));
            let partial = snapshot
                .into_iter()
                .map(|(_, _, _, entry)| entry.clone())
                .collect::<Vec<_>>();
            on_update(&partial);
            // keep original `best` unsorted for replacement logic; it's small (<=8)
        }
    }

    best.sort_by_key(|a| (a.0, a.1, a.2));
    best.into_iter()
        .map(|(_, _, _, entry)| entry.clone())
        .collect()
}

fn match_score(entry: &FileEntry, query_lower: &str) -> Option<u8> {
    let name = entry.name_lower.as_str();
    if !name.contains(query_lower) {
        return None;
    }
    if name == query_lower {
        return Some(0);
    }
    if name.starts_with(query_lower) {
        return Some(1);
    }
    let path = entry.path.as_str();
    if contains_ignore_ascii_case(path, "\\users\\")
        || contains_ignore_ascii_case(path, "\\desktop\\")
        || contains_ignore_ascii_case(path, "\\downloads\\")
        || contains_ignore_ascii_case(path, "\\documents\\")
        || contains_ignore_ascii_case(path, "\\videos\\")
        || contains_ignore_ascii_case(path, "\\pictures\\")
        || contains_ignore_ascii_case(path, "\\steam")
    {
        return Some(2);
    }
    Some(3)
}

fn priority_paths() -> Vec<PathBuf> {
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

    // Steam common locations/libraries are on drives too; MFT will cover them, but include as roots for non-NTFS fallback discovery.
    for variable in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Some(base) = std::env::var_os(variable).map(PathBuf::from) {
            paths.push(base.join("Steam"));
        }
    }
    paths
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

fn normalize_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

#[cfg(windows)]
fn drive_letters() -> Vec<char> {
    use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;
    // SAFETY: GetLogicalDrives has no pointers/aliases and returns a bitmask.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u32)
        .filter(|&i| (mask & (1 << i)) != 0)
        .map(|i| (b'A' + i as u8) as char)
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
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;

    let root: Vec<u16> = format!("{letter}:\\\0").encode_utf16().collect();
    let mut fs_name = [0u16; 32];
    // SAFETY: root is a valid NUL-terminated UTF-16 buffer; output pointers are valid
    // writable buffers with lengths matching the provided sizes, or null for unused fields.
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
    let fs = OsString::from_wide(&fs_name[..len])
        .to_string_lossy()
        .to_uppercase();
    fs == "NTFS"
}

#[cfg(windows)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
struct FileId(u64, u64);

#[cfg(windows)]
#[derive(Clone)]
struct MftNode {
    parent: FileId,
    name: String,
    is_dir: bool,
    hidden: bool,
    system: bool,
}

/// Outcome of resolving an MFT record to a path.
#[cfg(windows)]
#[derive(Clone)]
enum ResolvedPath {
    /// The entry is included.
    Path(String),
    /// The directory row is included, but nothing below it.
    PrunedRow(String),
    /// The entry or one of its ancestors is excluded.
    Pruned,
    /// The record (or a parent) is missing from the enumeration.
    Missing,
}

#[cfg(windows)]
fn index_volume_mft(
    letter: char,
    priority_prefixes: &[String],
    tx: &mpsc::Sender<IndexBatch>,
    rules: &Rules,
) -> Result<(), CoreError> {
    use std::collections::HashSet;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{FSCTL_ENUM_USN_DATA, MFT_ENUM_DATA_V0, USN_RECORD_V2};

    let volume_path: Vec<u16> = format!("\\\\.\\{letter}:\0").encode_utf16().collect();
    // SAFETY: volume_path is a NUL-terminated UTF-16 string; other pointers are null/unused.
    let handle = unsafe {
        CreateFileW(
            volume_path.as_ptr(),
            0x80000000, // GENERIC_READ
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        let err = std::io::Error::last_os_error();
        return Err(CoreError::Mft(format!(
            "failed to open volume {letter}: {err}"
        )));
    }

    struct HandleGuard(windows_sys::Win32::Foundation::HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            // SAFETY: handle was returned by CreateFileW and is owned by this guard.
            if unsafe { CloseHandle(self.0) } == 0 {
                // Drop cannot propagate errors, so log the failure instead.
                tracing::warn!(
                    error = %std::io::Error::last_os_error(),
                    "failed to close the volume handle"
                );
            }
        }
    }
    let _guard = HandleGuard(handle);

    let mut nodes: HashMap<FileId, MftNode> = HashMap::with_capacity(256_000);
    let mut data = MFT_ENUM_DATA_V0 {
        StartFileReferenceNumber: 0,
        LowUsn: 0,
        HighUsn: i64::MAX,
    };
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut bytes_returned: u32 = 0;

    loop {
        // SAFETY: handle is valid; input/output buffers are valid for the sizes passed.
        let ok = unsafe {
            DeviceIoControl(
                handle,
                FSCTL_ENUM_USN_DATA,
                &mut data as *mut _ as *mut _,
                std::mem::size_of::<MFT_ENUM_DATA_V0>() as u32,
                buffer.as_mut_ptr() as *mut _,
                buffer.len() as u32,
                &mut bytes_returned,
                std::ptr::null_mut(),
            )
        };

        if ok == 0 || bytes_returned < 8 {
            if ok == 0 {
                let err = std::io::Error::last_os_error();
                // ERROR_NO_MORE_FILES (18) and ERROR_HANDLE_EOF (38) are the normal end.
                if !matches!(err.raw_os_error(), Some(18) | Some(38)) {
                    tracing::warn!(%err, "FSCTL_ENUM_USN_DATA stopped early");
                }
            }
            break;
        }

        // First 8 bytes are next FRN.
        let next_frn = u64::from_le_bytes(buffer[0..8].try_into().unwrap_or([0; 8]));
        let mut offset = 8usize;
        let end = bytes_returned as usize;

        while offset + std::mem::size_of::<USN_RECORD_V2>() <= end {
            // SAFETY: offset is bounds-checked against bytes_returned/end before dereference.
            let record_ptr = unsafe { buffer.as_ptr().add(offset) };
            // SAFETY: record_ptr points to at least sizeof(USN_RECORD_V2) bytes within buffer.
            let record_length =
                unsafe { std::ptr::read_unaligned(record_ptr as *const u32) } as usize;
            if record_length < std::mem::size_of::<USN_RECORD_V2>() || offset + record_length > end
            {
                break;
            }

            // SAFETY: major version field is within the checked record bounds.
            let major = unsafe { std::ptr::read_unaligned(record_ptr.add(4) as *const u16) };
            if major == 2 {
                // SAFETY: V2 record layout fits within the checked record bounds.
                let record =
                    unsafe { std::ptr::read_unaligned(record_ptr as *const USN_RECORD_V2) };
                let name_offset = record.FileNameOffset as usize;
                let name_len = record.FileNameLength as usize;
                if name_offset + name_len <= record_length && name_len.is_multiple_of(2) {
                    let name_start = offset + name_offset;
                    // SAFETY: name range is bounds-checked and points to UTF-16LE file name bytes.
                    let name_u16 = unsafe {
                        std::slice::from_raw_parts(
                            buffer.as_ptr().add(name_start) as *const u16,
                            name_len / 2,
                        )
                    };
                    let name = OsString::from_wide(name_u16).to_string_lossy().into_owned();
                    nodes.insert(
                        FileId(0, record.FileReferenceNumber),
                        MftNode {
                            parent: FileId(0, record.ParentFileReferenceNumber),
                            name,
                            is_dir: record.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0,
                            hidden: record.FileAttributes & FILE_ATTRIBUTE_HIDDEN != 0,
                            system: record.FileAttributes & FILE_ATTRIBUTE_SYSTEM != 0,
                        },
                    );
                }
            } else if major == 3 {
                // USN_RECORD_V3 has 128-bit file IDs.
                #[repr(C)]
                #[derive(Clone, Copy)]
                struct UsnRecordV3Min {
                    record_length: u32,
                    major_version: u16,
                    minor_version: u16,
                    file_reference_number: [u64; 2],
                    parent_file_reference_number: [u64; 2],
                    _usn: i64,
                    _timestamp: i64,
                    _reason: u32,
                    _source_info: u32,
                    _security_id: u32,
                    file_attributes: u32,
                    file_name_length: u16,
                    file_name_offset: u16,
                }
                // SAFETY: V3 minimum header fits within the checked record bounds.
                let rec = unsafe { std::ptr::read_unaligned(record_ptr as *const UsnRecordV3Min) };
                let name_offset = rec.file_name_offset as usize;
                let name_len = rec.file_name_length as usize;
                if rec.major_version == 3
                    && name_offset + name_len <= record_length
                    && name_len.is_multiple_of(2)
                {
                    let name_start = offset + name_offset;
                    // SAFETY: name range is bounds-checked and points to UTF-16LE file name bytes.
                    // SAFETY: name range is bounds-checked and points to UTF-16LE file name bytes.
                    let name_u16 = unsafe {
                        std::slice::from_raw_parts(
                            buffer.as_ptr().add(name_start) as *const u16,
                            name_len / 2,
                        )
                    };
                    let name = OsString::from_wide(name_u16).to_string_lossy().into_owned();
                    nodes.insert(
                        FileId(rec.file_reference_number[0], rec.file_reference_number[1]),
                        MftNode {
                            parent: FileId(
                                rec.parent_file_reference_number[0],
                                rec.parent_file_reference_number[1],
                            ),
                            name,
                            is_dir: rec.file_attributes & FILE_ATTRIBUTE_DIRECTORY != 0,
                            hidden: rec.file_attributes & FILE_ATTRIBUTE_HIDDEN != 0,
                            system: rec.file_attributes & FILE_ATTRIBUTE_SYSTEM != 0,
                        },
                    );
                }
            }
            // unknown major version: skip safely

            offset += record_length;
        }

        if next_frn == data.StartFileReferenceNumber {
            break;
        }
        data.StartFileReferenceNumber = next_frn;
    }

    // Ensure root exists.
    let root_id = FileId(0, 5);
    nodes.entry(root_id).or_insert(MftNode {
        parent: root_id,
        name: format!("{letter}:"),
        is_dir: true,
        hidden: false,
        system: false,
    });

    let mut cache: HashMap<FileId, ResolvedPath> = HashMap::with_capacity(nodes.len());
    cache.insert(root_id, ResolvedPath::Path(format!("{letter}:\\")));
    let mut visiting: HashSet<FileId> = HashSet::new();
    let gitignore = collect_gitignore_rules(&nodes, &mut cache, letter, rules, priority_prefixes);
    let mut priority_batch = Vec::with_capacity(BATCH_SIZE);
    let mut regular_batch = Vec::with_capacity(BATCH_SIZE);

    let ids = nodes.keys().copied().collect::<Vec<_>>();
    for id in ids {
        // Skip volume root itself.
        if id == root_id {
            continue;
        }
        let is_dir = nodes.get(&id).is_some_and(|node| node.is_dir);
        let full_path = match resolve_path(
            id,
            &nodes,
            &mut cache,
            &mut visiting,
            letter,
            rules,
            priority_prefixes,
        ) {
            ResolvedPath::Path(path) | ResolvedPath::PrunedRow(path) => path,
            ResolvedPath::Pruned | ResolvedPath::Missing => continue,
        };
        let Some(node) = nodes.get(&id) else { continue };
        if gitignore.is_ignored(&full_path, is_dir) {
            continue;
        }
        let is_priority = is_priority_path(&full_path, priority_prefixes);
        // Records arrive in arbitrary order, so each class needs its own buffer.
        let batch = if is_priority {
            &mut priority_batch
        } else {
            &mut regular_batch
        };
        batch.push(FileEntry {
            name_lower: node.name.to_lowercase(),
            name: node.name.clone(),
            path: full_path,
        });
        if batch.len() >= BATCH_SIZE {
            let out = std::mem::replace(batch, Vec::with_capacity(BATCH_SIZE));
            if let Err(err) = send_batch(tx, is_priority, out) {
                tracing::debug!(%err, "index consumer closed; stopping MFT scan");
                return Ok(());
            }
        }
    }

    for (is_priority, batch) in [(true, priority_batch), (false, regular_batch)] {
        if batch.is_empty() {
            continue;
        }
        if let Err(err) = send_batch(tx, is_priority, batch) {
            tracing::debug!(%err, "index consumer closed");
        }
    }

    Ok(())
}

#[cfg(windows)]
fn resolve_path(
    id: FileId,
    nodes: &HashMap<FileId, MftNode>,
    cache: &mut HashMap<FileId, ResolvedPath>,
    visiting: &mut std::collections::HashSet<FileId>,
    letter: char,
    rules: &Rules,
    priority_prefixes: &[String],
) -> ResolvedPath {
    if let Some(cached) = cache.get(&id) {
        return cached.clone();
    }
    if !visiting.insert(id) {
        return ResolvedPath::Missing;
    }

    let result = (|| {
        let Some(node) = nodes.get(&id) else {
            return ResolvedPath::Missing;
        };
        if id.0 == 0 && id.1 == 5 {
            return ResolvedPath::Path(format!("{letter}:\\"));
        }
        let parent = node.parent;
        let parent_path = if parent == id {
            format!("{letter}:\\")
        } else {
            match resolve_path(
                parent,
                nodes,
                cache,
                visiting,
                letter,
                rules,
                priority_prefixes,
            ) {
                ResolvedPath::Path(path) => path,
                // The parent kept only its row: nothing below it is indexed.
                ResolvedPath::PrunedRow(_) | ResolvedPath::Pruned => {
                    return ResolvedPath::Pruned;
                }
                // Orphaned record: keep it reachable from the volume root.
                ResolvedPath::Missing => format!("{letter}:\\"),
            }
        };
        let separator = if parent_path.ends_with('\\') {
            ""
        } else {
            "\\"
        };
        let full_path = format!("{parent_path}{separator}{}", node.name);
        let priority = is_priority_path(&full_path, priority_prefixes);
        let attributes = Attributes {
            hidden: node.hidden,
            system: node.system,
        };
        match rules.decide(&full_path, &node.name, node.is_dir, attributes, priority) {
            Decision::Keep => ResolvedPath::Path(full_path),
            Decision::Prune if node.is_dir => ResolvedPath::PrunedRow(full_path),
            Decision::Prune | Decision::Drop => ResolvedPath::Pruned,
        }
    })();

    visiting.remove(&id);
    cache.insert(id, result.clone());
    result
}

/// `.gitignore` matchers keyed by the directory that contains each file.
#[cfg(windows)]
struct GitignoreRules {
    matchers: HashMap<String, ignore::gitignore::Gitignore>,
}

#[cfg(windows)]
impl GitignoreRules {
    fn is_ignored(&self, path: &str, is_dir: bool) -> bool {
        if self.matchers.is_empty() {
            return false;
        }
        let mut end = path.len();
        while let Some(separator) = path[..end].rfind('\\') {
            let directory = &path[..separator];
            if let Some(matcher) = self.matchers.get(directory) {
                match matcher.matched_path_or_any_parents(path, is_dir) {
                    ignore::Match::Ignore(_) => return true,
                    ignore::Match::Whitelist(_) => return false,
                    ignore::Match::None => {}
                }
            }
            if separator == 0 {
                break;
            }
            end = separator;
        }
        false
    }
}

/// Reads every `.gitignore` found on the volume and turns it into matchers.
/// Paths come from the same MFT records, so exact-case keys match consistently.
#[cfg(windows)]
fn collect_gitignore_rules(
    nodes: &HashMap<FileId, MftNode>,
    cache: &mut HashMap<FileId, ResolvedPath>,
    letter: char,
    rules: &Rules,
    priority_prefixes: &[String],
) -> GitignoreRules {
    let mut matchers = HashMap::new();
    let mut visiting = std::collections::HashSet::new();
    for (id, node) in nodes {
        if !node.name.eq_ignore_ascii_case(".gitignore") {
            continue;
        }
        let ResolvedPath::Path(path) = resolve_path(
            *id,
            nodes,
            cache,
            &mut visiting,
            letter,
            rules,
            priority_prefixes,
        ) else {
            continue;
        };
        let Some((directory, _)) = path.rsplit_once('\\') else {
            continue;
        };
        let mut builder = ignore::gitignore::GitignoreBuilder::new(directory);
        if builder.add(&path).is_some() {
            continue;
        }
        let Ok(matcher) = builder.build() else {
            continue;
        };
        matchers.insert(directory.to_owned(), matcher);
    }
    GitignoreRules { matchers }
}

#[cfg(test)]
#[path = "tests/search.rs"]
mod tests;
