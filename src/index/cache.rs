//! On-disk index cache
//!
//! The cache stores segments column-wise and never stores full paths. Only
//! the original-case name arena is written; the lowercase arena is rebuilt in
//! parallel on load. The header carries the exclusion rules hash and the
//! journal position, and a CRC32 trailer covers the whole file, so a corrupt
//! or stale file is rejected instead of producing a broken index

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::error::CoreError;
use crate::index::{RowFlags, RowId, Segment, Snapshot, lock};

/// Format marker; the version byte that follows is the only version
const MAGIC: &[u8; 8] = b"DSCVCH\0\0";
const VERSION: u8 = 5;
/// Magic, version, rules hash, journal count and segment count
const HEADER_BYTES: usize = MAGIC.len() + 1 + 8 + 4 + 4;

/// Hard caps applied to the untrusted cache file and its parsed structures
const MAX_CACHE_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_SEGMENTS: usize = 10_000;
const MAX_ROWS_PER_SEGMENT: usize = 25_000_000;
const MAX_TOTAL_ROWS: usize = 50_000_000;
const MAX_JOURNALS: usize = 64;

/// Serialises file replacement and removal inside this process
fn io_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    lock(LOCK.get_or_init(|| Mutex::new(())))
}

/// Where the USN journal of a volume stood when the cache was written
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct JournalState {
    /// Journal id reported by the volume
    pub journal_id: u64,
    /// Next USN to replay from
    pub next_usn: i64,
}

/// Journal position of one volume
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VolumeJournal {
    /// Drive letter
    pub letter: char,
    /// Journal id and next USN
    pub state: JournalState,
}

/// Absolute path of the cache file
pub fn cache_path() -> Option<PathBuf> {
    crate::identity::local_data_dir().map(|dir| dir.join(crate::identity::CACHE_FILE))
}

/// Loads the cached snapshot when it matches `rules_hash`
pub fn load(rules_hash: u64) -> Result<Option<(Snapshot, Vec<VolumeJournal>)>, CoreError> {
    let Some(path) = cache_path() else {
        return Ok(None);
    };
    load_from(&path, rules_hash)
}

/// Saves the snapshot atomically under `rules_hash`
pub fn save(
    snapshot: &Snapshot,
    rules_hash: u64,
    journals: &[VolumeJournal],
) -> Result<(), CoreError> {
    let Some(path) = cache_path() else {
        return Ok(());
    };
    // Deltas are folded in so the cache always holds a compact base
    let compacted = snapshot.compacted();
    save_to(&path, &compacted, rules_hash, journals)
}

/// Deletes the cached index files
pub fn clear() -> Result<(), CoreError> {
    let Some(path) = cache_path() else {
        return Ok(());
    };
    let _guard = io_lock();
    let temporary = path.with_extension("bin.tmp");
    for target in [path, temporary] {
        match std::fs::remove_file(&target) {
            Ok(()) => tracing::info!(path = %target.display(), "removed a cached index file"),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

fn load_from(
    path: &Path,
    rules_hash: u64,
) -> Result<Option<(Snapshot, Vec<VolumeJournal>)>, CoreError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let metadata = file.metadata()?;
    if metadata.len() > MAX_CACHE_BYTES {
        return Err(CoreError::InvalidCache("file too large"));
    }
    let capacity = usize::try_from(metadata.len()).unwrap_or(0);
    let mut bytes = Vec::with_capacity(capacity);
    file.take(MAX_CACHE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CACHE_BYTES {
        return Err(CoreError::InvalidCache("file too large"));
    }
    if bytes.len() < HEADER_BYTES + 4 {
        return Err(CoreError::InvalidCache("file too short"));
    }
    if &bytes[..MAGIC.len()] != MAGIC {
        return Err(CoreError::InvalidCache("bad magic"));
    }

    // The CRC covers everything before the trailer
    let (payload, trailer) = bytes.split_at(bytes.len() - 4);
    let stored_crc = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
    let actual_crc = crc32fast::hash(payload);
    if stored_crc != actual_crc {
        return Err(CoreError::InvalidCache("checksum mismatch"));
    }

    let mut reader = Reader::new(payload);
    reader
        .bytes(MAGIC.len())
        .ok_or(CoreError::InvalidCache("missing magic"))?;
    let version = reader
        .u8()
        .ok_or(CoreError::InvalidCache("missing version"))?;
    if version != VERSION {
        return Err(CoreError::InvalidCache("unsupported version"));
    }
    let stored_hash = reader
        .u64()
        .ok_or(CoreError::InvalidCache("missing rules hash"))?;
    if stored_hash != rules_hash {
        return Err(CoreError::InvalidCache("exclusion rules changed"));
    }
    let journal_count = reader
        .u32()
        .ok_or(CoreError::InvalidCache("missing journal count"))? as usize;
    if journal_count > MAX_JOURNALS {
        return Err(CoreError::InvalidCache("too many journal entries"));
    }
    let mut journals = Vec::with_capacity(journal_count);
    for _ in 0..journal_count {
        let letter = reader
            .u16()
            .and_then(|code| char::from_u32(u32::from(code)))
            .ok_or(CoreError::InvalidCache("invalid journal letter"))?;
        let journal_id = reader
            .u64()
            .ok_or(CoreError::InvalidCache("missing journal id"))?;
        let next_usn = reader
            .i64()
            .ok_or(CoreError::InvalidCache("missing next usn"))?;
        journals.push(VolumeJournal {
            letter,
            state: JournalState {
                journal_id,
                next_usn,
            },
        });
    }
    let segment_count = reader
        .u32()
        .ok_or(CoreError::InvalidCache("missing segment count"))? as usize;
    if segment_count > MAX_SEGMENTS {
        return Err(CoreError::InvalidCache("too many segments"));
    }

    let mut parts = Vec::with_capacity(segment_count.min(payload.len() / 16));
    let mut total_rows = 0usize;
    for _ in 0..segment_count {
        let part = read_segment(&mut reader).ok_or(CoreError::InvalidCache("truncated segment"))?;
        total_rows = total_rows.saturating_add(part.keys.len());
        if total_rows > MAX_TOTAL_ROWS {
            return Err(CoreError::InvalidCache("too many rows"));
        }
        parts.push(part);
    }

    if reader.offset != payload.len() {
        return Err(CoreError::InvalidCache("trailing data"));
    }

    let mut snapshot = Snapshot::default();
    for part in parts {
        let segment = Segment::from_parts(
            part.keys,
            part.parents,
            part.flags,
            part.sources,
            part.volumes,
            part.names,
            part.name_offsets,
        )
        .map_err(CoreError::InvalidCache)?;
        snapshot.push(std::sync::Arc::new(segment));
    }
    validate_snapshot(&snapshot)?;
    Ok(Some((snapshot, journals)))
}

fn validate_snapshot(snapshot: &Snapshot) -> Result<(), CoreError> {
    let mut rows = 0usize;
    for segment in snapshot.segments() {
        rows = rows
            .checked_add(segment.len())
            .ok_or(CoreError::InvalidCache("too many rows"))?;
    }
    if rows > MAX_TOTAL_ROWS {
        return Err(CoreError::InvalidCache("too many rows"));
    }
    // Keys are strictly increasing inside each segment, so a single segment
    // cannot repeat an id; across segments check the union
    if snapshot.segments().len() > 1 {
        let mut seen = HashSet::with_capacity(rows);
        for segment in snapshot.segments() {
            for row in segment.rows() {
                if !seen.insert(row.id()) {
                    return Err(CoreError::InvalidCache("duplicate row id"));
                }
            }
        }
    }
    // Walk state is kept only for rows that take part in a parent chain:
    // 0 = unvisited, 1 = on the current chain, 2 = validated
    let mut states: HashMap<RowId, u8> = HashMap::new();
    for segment in snapshot.segments() {
        for row in segment.rows() {
            let parent = row.parent();
            if parent == 0 {
                continue;
            }
            let id = row.id();
            if states.get(&id).copied() == Some(2) {
                continue;
            }
            let mut chain = Vec::new();
            let mut current = id;
            let mut next = parent;
            loop {
                match states.get(&current).copied() {
                    None | Some(0) => {
                        states.insert(current, 1);
                        chain.push(current);
                    }
                    Some(1) => return Err(CoreError::InvalidCache("parent cycle")),
                    Some(2) => break,
                    Some(_) => return Err(CoreError::InvalidCache("invalid parent graph")),
                }
                if next == 0 {
                    break;
                }
                current = next;
                match states.get(&current).copied() {
                    None | Some(0) => {
                        let Some(node) = snapshot.row(current) else {
                            return Err(CoreError::InvalidCache("missing parent row"));
                        };
                        next = node.parent();
                    }
                    Some(1) => return Err(CoreError::InvalidCache("parent cycle")),
                    Some(2) => break,
                    Some(_) => return Err(CoreError::InvalidCache("invalid parent graph")),
                }
            }
            for key in chain {
                states.insert(key, 2);
            }
        }
    }
    Ok(())
}

fn save_to(
    path: &Path,
    snapshot: &Snapshot,
    rules_hash: u64,
    journals: &[VolumeJournal],
) -> Result<(), CoreError> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(parent)?;
    if journals.len() > MAX_JOURNALS {
        return Err(CoreError::InvalidCache("too many journal entries"));
    }
    if snapshot.segments().len() > MAX_SEGMENTS || snapshot.segments().len() > u32::MAX as usize {
        return Err(CoreError::InvalidCache("too many segments"));
    }
    let _guard = io_lock();
    let tmp = path.with_extension("bin.tmp");
    let result = write_cache_file(&tmp, snapshot, rules_hash, journals);
    if let Err(err) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

fn write_cache_file(
    path: &Path,
    snapshot: &Snapshot,
    rules_hash: u64,
    journals: &[VolumeJournal],
) -> Result<(), CoreError> {
    let file = File::create(path)?;
    let mut out = CrcWriter::new(BufWriter::new(file));
    out.write_all(MAGIC)?;
    out.write_all(&[VERSION])?;
    out.write_all(&rules_hash.to_le_bytes())?;
    let journal_count = u32::try_from(journals.len())
        .map_err(|_| CoreError::InvalidCache("too many journal entries"))?;
    out.write_all(&journal_count.to_le_bytes())?;
    for journal in journals {
        out.write_all(&(journal.letter as u16).to_le_bytes())?;
        out.write_all(&journal.state.journal_id.to_le_bytes())?;
        out.write_all(&journal.state.next_usn.to_le_bytes())?;
    }
    let segment_count = snapshot
        .segments()
        .iter()
        .filter(|segment| !segment.is_empty())
        .count();
    let segment_count =
        u32::try_from(segment_count).map_err(|_| CoreError::InvalidCache("too many segments"))?;
    out.write_all(&segment_count.to_le_bytes())?;
    let mut total_rows = 0usize;
    for segment in snapshot.segments() {
        if segment.is_empty() {
            continue;
        }
        total_rows = total_rows
            .checked_add(segment.len())
            .ok_or(CoreError::InvalidCache("too many rows"))?;
        if total_rows > MAX_TOTAL_ROWS {
            return Err(CoreError::InvalidCache("too many rows"));
        }
        write_segment(&mut out, segment)?;
    }
    let (mut writer, crc) = out.finish();
    writer.write_all(&crc.to_le_bytes())?;
    writer.flush()?;
    Ok(())
}

struct CrcWriter<W: Write> {
    inner: W,
    hasher: crc32fast::Hasher,
}

impl<W: Write> CrcWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            hasher: crc32fast::Hasher::new(),
        }
    }

    fn finish(self) -> (W, u32) {
        (self.inner, self.hasher.finalize())
    }
}

impl<W: Write> Write for CrcWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.hasher.update(&buf[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn write_segment<W: Write>(out: &mut CrcWriter<W>, segment: &Segment) -> Result<(), CoreError> {
    if segment.len() > MAX_ROWS_PER_SEGMENT || segment.len() > u32::MAX as usize {
        return Err(CoreError::InvalidCache("too many rows in a segment"));
    }
    let count = u32::try_from(segment.len())
        .map_err(|_| CoreError::InvalidCache("too many rows in a segment"))?;
    out.write_all(&count.to_le_bytes())?;
    for key in segment.keys() {
        out.write_all(&key.to_le_bytes())?;
    }
    for parent in segment.parents() {
        out.write_all(&parent.to_le_bytes())?;
    }
    for flags in segment.flags() {
        out.write_all(&[flags.bits()])?;
    }
    for source in segment.sources() {
        out.write_all(&source.to_le_bytes())?;
    }
    out.write_all(segment.volumes())?;
    let names_len = u32::try_from(segment.names().len())
        .map_err(|_| CoreError::InvalidCache("name arena exceeds 4 GiB"))?;
    out.write_all(&names_len.to_le_bytes())?;
    out.write_all(segment.names())?;
    let offsets_len = u32::try_from(segment.name_offsets().len())
        .map_err(|_| CoreError::InvalidCache("too many name offsets"))?;
    out.write_all(&offsets_len.to_le_bytes())?;
    for offset in segment.name_offsets() {
        out.write_all(&offset.to_le_bytes())?;
    }
    Ok(())
}

fn read_segment(reader: &mut Reader<'_>) -> Option<SegmentParts> {
    let count = reader.u32()? as usize;
    if count == 0 || count > MAX_ROWS_PER_SEGMENT {
        return None;
    }
    let keys = read_u64_vec(reader, count)?;
    // Keys are binary-searched at query time, so the order is a hard requirement
    if keys.windows(2).any(|pair| pair[0] >= pair[1]) {
        return None;
    }
    let parents = read_u64_vec(reader, count)?;
    let flags = read_u8_vec(reader, count)?;
    if flags.iter().any(|bits| bits & !0b111 != 0) {
        return None;
    }
    let sources = read_u64_vec(reader, count)?;
    let volumes = read_u8_vec(reader, count)?;

    let names_len = reader.u32()? as usize;
    let names = reader.bytes(names_len)?.to_vec();
    // Cached names must be valid UTF-8; accepting invalid bytes would turn
    // them into silently empty names at lookup time
    let names_text = std::str::from_utf8(&names).ok()?;

    let offsets_len = reader.u32()? as usize;
    if offsets_len != count + 1 {
        return None;
    }
    let name_offsets = read_u32_vec(reader, offsets_len)?;
    let names_len = u32::try_from(names.len()).ok()?;
    if name_offsets.first().copied() != Some(0)
        || name_offsets.last().copied() != Some(names_len)
        || name_offsets.windows(2).any(|pair| pair[0] > pair[1])
        || name_offsets.windows(2).any(|pair| pair[0] == pair[1])
    {
        return None;
    }
    // Every offset must lie on a UTF-8 character boundary
    if name_offsets
        .iter()
        .any(|&offset| !names_text.is_char_boundary(offset as usize))
    {
        return None;
    }

    Some(SegmentParts {
        keys,
        parents,
        flags: flags.into_iter().map(RowFlags::from_bits).collect(),
        sources,
        volumes,
        names,
        name_offsets,
    })
}

struct SegmentParts {
    keys: Vec<RowId>,
    parents: Vec<RowId>,
    flags: Vec<RowFlags>,
    sources: Vec<u64>,
    volumes: Vec<u8>,
    names: Vec<u8>,
    name_offsets: Vec<u32>,
}

/// Bounds-checked reader over an untrusted cache file
struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.offset.checked_add(len)?;
        let chunk = self.bytes.get(self.offset..end)?;
        self.offset = end;
        Some(chunk)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(*self.bytes(1)?.first()?)
    }

    fn u16(&mut self) -> Option<u16> {
        let chunk = self.bytes(2)?;
        Some(u16::from_le_bytes([chunk[0], chunk[1]]))
    }

    fn u32(&mut self) -> Option<u32> {
        let chunk = self.bytes(4)?;
        Some(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
    }

    fn u64(&mut self) -> Option<u64> {
        let chunk = self.bytes(8)?;
        Some(u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]))
    }

    fn i64(&mut self) -> Option<i64> {
        self.u64().map(|value| value as i64)
    }
}

fn read_u8_vec(reader: &mut Reader<'_>, count: usize) -> Option<Vec<u8>> {
    reader.bytes(count).map(<[u8]>::to_vec)
}

fn read_u32_vec(reader: &mut Reader<'_>, count: usize) -> Option<Vec<u32>> {
    let bytes = reader.bytes(count.checked_mul(4)?)?;
    Some(
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| u32::from_le_bytes(*chunk))
            .collect(),
    )
}

fn read_u64_vec(reader: &mut Reader<'_>, count: usize) -> Option<Vec<u64>> {
    let bytes = reader.bytes(count.checked_mul(8)?)?;
    Some(
        bytes
            .as_chunks::<8>()
            .0
            .iter()
            .map(|chunk| u64::from_le_bytes(*chunk))
            .collect(),
    )
}

#[cfg(test)]
#[path = "../tests/cache.rs"]
mod tests;
