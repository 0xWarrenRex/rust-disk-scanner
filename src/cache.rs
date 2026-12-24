use crate::scanner::ScanTree;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const CACHE_VERSION: u32 = 1;
/// Cached scan snapshots remain valid for 3 days; expired entries are automatically purged.
pub const CACHE_TTL_SECS: u64 = 3 * 24 * 60 * 60;

#[inline]
pub fn is_expired(saved_at_unix: u64) -> bool {
    now_unix_secs().saturating_sub(saved_at_unix) > CACHE_TTL_SECS
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheMeta {
    pub version: u32,
    pub root_path: PathBuf,
    pub total_size: u64,
    pub file_count: u64,
    pub dir_count: u64,
    pub saved_at_unix: u64,
}

#[derive(Serialize, Deserialize)]
struct CachedPayload {
    version: u32,
    tree: ScanTree,
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Cross-platform cache directory for RustDisk scan snapshots.
pub fn cache_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|p| p.join("RustDisk").join("cache"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|p| p.join("Library").join("Caches").join("RustDisk"))
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .map(|p| p.join(".cache"))
            })
            .map(|p| p.join("rustdisk"))
    }
}

fn cache_key(path: &Path) -> String {
    let mut normalized = path.to_string_lossy().to_string();
    #[cfg(windows)]
    {
        normalized = normalized.to_ascii_uppercase();
    }
    // FNV-1a 64-bit hash
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in normalized.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("scan_{:016x}", hash)
}

fn data_file_for(path: &Path) -> Option<PathBuf> {
    Some(cache_dir()?.join(format!("{}.bin.gz", cache_key(path))))
}

fn meta_file_for(path: &Path) -> Option<PathBuf> {
    Some(cache_dir()?.join(format!("{}.meta", cache_key(path))))
}

fn last_opened_file() -> Option<PathBuf> {
    Some(cache_dir()?.join("last_path.txt"))
}

pub fn save_last_opened(path: &Path) {
    if let Some(dir) = cache_dir() {
        let _ = fs::create_dir_all(&dir);
    }
    if let Some(f) = last_opened_file() {
        let _ = fs::write(f, path.to_string_lossy().as_bytes());
    }
}

pub fn load_last_opened() -> Option<PathBuf> {
    let f = last_opened_file()?;
    let s = fs::read_to_string(f).ok()?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

/// Save a completed ScanTree to compressed disk cache (atomic write via temp file).
pub fn save_tree(tree: &ScanTree) -> std::io::Result<()> {
    let Some(dir) = cache_dir() else {
        return Ok(());
    };
    fs::create_dir_all(&dir)?;

    let Some(data_path) = data_file_for(&tree.root_path) else {
        return Ok(());
    };
    let Some(meta_path) = meta_file_for(&tree.root_path) else {
        return Ok(());
    };

    let tmp_data = data_path.with_extension("tmp");
    {
        let file = File::create(&tmp_data)?;
        let buf = BufWriter::new(file);
        let mut encoder = GzEncoder::new(buf, Compression::fast());
        let payload = CachedPayload {
            version: CACHE_VERSION,
            tree: tree.clone(),
        };
        bincode::serialize_into(&mut encoder, &payload)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        encoder.finish()?;
    }
    let _ = fs::remove_file(&data_path);
    fs::rename(&tmp_data, &data_path)?;

    let root = tree.root();
    let meta = CacheMeta {
        version: CACHE_VERSION,
        root_path: tree.root_path.clone(),
        total_size: root.size,
        file_count: root.file_count,
        dir_count: root.dir_count,
        saved_at_unix: tree.scanned_at_unix,
    };
    let tmp_meta = meta_path.with_extension("tmp");
    {
        let file = File::create(&tmp_meta)?;
        let buf = BufWriter::new(file);
        bincode::serialize_into(buf, &meta)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    }
    let _ = fs::remove_file(&meta_path);
    fs::rename(&tmp_meta, &meta_path)?;

    save_last_opened(&tree.root_path);
    Ok(())
}

/// Remove cached data and metadata files for a specific path.
pub fn remove_cache(path: &Path) {
    if let Some(p) = data_file_for(path) {
        let _ = fs::remove_file(p);
    }
    if let Some(p) = meta_file_for(path) {
        let _ = fs::remove_file(p);
    }
}

/// Purge all expired (> 3 days) or corrupted cache files in the cache directory.
pub fn cleanup_expired_caches() {
    let Some(dir) = cache_dir() else {
        return;
    };
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("meta") {
            continue;
        }
        let expired_or_bad = match File::open(&path)
            .ok()
            .and_then(|f| bincode::deserialize_from::<_, CacheMeta>(BufReader::new(f)).ok())
        {
            Some(meta) => meta.version != CACHE_VERSION || is_expired(meta.saved_at_unix),
            None => true,
        };

        if expired_or_bad {
            let _ = fs::remove_file(&path);
            let data_path = path.with_extension("bin.gz");
            let _ = fs::remove_file(&data_path);
        }
    }

    // Clear last_path pointer if its target cache no longer exists or expired
    if let Some(last_path) = load_last_opened() {
        if load_meta(&last_path).is_none() {
            if let Some(f) = last_opened_file() {
                let _ = fs::remove_file(f);
            }
        }
    }
}

/// Read tiny cache metadata for a disk/folder (sub-millisecond).
/// Automatically removes and ignores snapshots older than 3 days.
pub fn load_meta(path: &Path) -> Option<CacheMeta> {
    let meta_path = meta_file_for(path)?;
    let file = File::open(&meta_path).ok()?;
    let meta: CacheMeta = bincode::deserialize_from(BufReader::new(file)).ok()?;
    if meta.version != CACHE_VERSION || is_expired(meta.saved_at_unix) {
        remove_cache(path);
        return None;
    }
    Some(meta)
}

/// Load a full cached ScanTree from disk.
/// Automatically removes and ignores snapshots older than 3 days.
pub fn load_tree(path: &Path) -> Option<ScanTree> {
    let data_path = data_file_for(path)?;
    let file = File::open(data_path).ok()?;
    let decoder = GzDecoder::new(BufReader::new(file));
    let mut payload: CachedPayload = bincode::deserialize_from(decoder).ok()?;
    if payload.version != CACHE_VERSION || is_expired(payload.tree.scanned_at_unix) {
        remove_cache(path);
        return None;
    }
    payload.tree.from_cache = true;
    Some(payload.tree)
}

/// Format relative age of a cached timestamp (e.g., "刚刚", "5 分钟前", "2 小时前").
pub fn format_relative_age(saved_at_unix: u64) -> String {
    let now = now_unix_secs();
    let diff = now.saturating_sub(saved_at_unix);
    if diff < 60 {
        "刚刚".to_string()
    } else if diff < 3600 {
        format!("{} 分钟前", diff / 60)
    } else if diff < 86400 {
        format!("{} 小时前", diff / 3600)
    } else {
        format!("{} 天前", diff / 86400)
    }
}
