use crate::cache::now_unix_secs;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

#[cfg(windows)]
use std::os::windows::fs::MetadataExt;

const TOP_FILES_LIMIT: usize = 200;

/// Compact node stored in a flat Vec arena for cache locality and minimal heap overhead.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileNode {
    pub name: Box<str>,
    pub size: u64,
    pub file_count: u64,
    pub dir_count: u64,
    pub modified: u64,
    pub is_dir: bool,
    pub parent: Option<u32>,
    pub children: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopFile {
    pub size: u64,
    pub path: PathBuf,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtStat {
    pub ext: String,
    pub total_size: u64,
    pub file_count: u64,
}

/// Complete scan result ready for instant interactive browsing and binary caching.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanTree {
    pub root_path: PathBuf,
    pub nodes: Vec<FileNode>,
    pub root_id: u32,
    pub elapsed: Duration,
    pub error_count: u64,
    pub cancelled: bool,
    pub top_files: Vec<TopFile>,
    pub ext_stats: Vec<ExtStat>,
    pub scanned_at_unix: u64,
    pub reused_dirs: u64,
    pub rescanned_dirs: u64,
    #[serde(skip)]
    pub from_cache: bool,
}

impl ScanTree {
    pub fn root(&self) -> &FileNode {
        &self.nodes[self.root_id as usize]
    }

    pub fn node(&self, id: u32) -> &FileNode {
        &self.nodes[id as usize]
    }

    /// Reconstruct the full filesystem path of any node by walking parent pointers.
    pub fn full_path(&self, id: u32) -> PathBuf {
        if id == self.root_id {
            return self.root_path.clone();
        }
        let mut segments = Vec::new();
        let mut cur = id;
        while cur != self.root_id {
            let node = &self.nodes[cur as usize];
            segments.push(&*node.name);
            match node.parent {
                Some(p) => cur = p,
                None => break,
            }
        }
        let mut path = self.root_path.clone();
        for seg in segments.into_iter().rev() {
            path.push(seg);
        }
        path
    }

    /// Return breadcrumb chain from root_id down to target_id.
    pub fn ancestors(&self, id: u32) -> Vec<u32> {
        let mut chain = Vec::new();
        let mut cur = Some(id);
        while let Some(nid) = cur {
            chain.push(nid);
            cur = self.nodes[nid as usize].parent;
        }
        chain.reverse();
        chain
    }

    /// Ultra-fast parallel full-tree search across all scanned files and folders.
    /// Supports space-separated keywords (all must match), type filter, and minimum size.
    pub fn global_search(
        &self,
        query: &str,
        include_files: bool,
        include_dirs: bool,
        min_size_bytes: u64,
        max_results: usize,
    ) -> (Vec<u32>, usize) {
        let terms: Vec<String> = query
            .split_whitespace()
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        if terms.is_empty() && min_size_bytes == 0 {
            return (Vec::new(), 0);
        }

        let mut matches: Vec<u32> = (0..self.nodes.len() as u32)
            .into_par_iter()
            .filter(|&id| {
                if id == self.root_id {
                    return false;
                }
                let node = &self.nodes[id as usize];
                if node.is_dir && !include_dirs {
                    return false;
                }
                if !node.is_dir && !include_files {
                    return false;
                }
                if node.size < min_size_bytes {
                    return false;
                }
                if terms.is_empty() {
                    return true;
                }
                let name_lower = node.name.to_ascii_lowercase();
                if terms.iter().all(|t| name_lower.contains(t.as_str())) {
                    return true;
                }
                if terms.len() > 1 || query.contains('\\') || query.contains('/') {
                    let path_lower = self.full_path(id).to_string_lossy().to_ascii_lowercase();
                    return terms.iter().all(|t| path_lower.contains(t.as_str()));
                }
                false
            })
            .collect();

        let total_matches = matches.len();
        matches.par_sort_unstable_by(|&a, &b| {
            self.nodes[b as usize]
                .size
                .cmp(&self.nodes[a as usize].size)
        });
        if matches.len() > max_results {
            matches.truncate(max_results);
        }
        (matches, total_matches)
    }
}

/// Lock-free atomic progress shared between worker threads and the UI thread.
pub struct ScanProgress {
    pub scanned_files: AtomicU64,
    pub scanned_dirs: AtomicU64,
    pub scanned_bytes: AtomicU64,
    pub reused_dirs: AtomicU64,
    pub rescanned_dirs: AtomicU64,
    pub errors: AtomicU64,
    pub cancel: AtomicBool,
    pub started_at: Instant,
    pub is_incremental: bool,
}

impl ScanProgress {
    pub fn new(is_incremental: bool) -> Arc<Self> {
        Arc::new(Self {
            scanned_files: AtomicU64::new(0),
            scanned_dirs: AtomicU64::new(0),
            scanned_bytes: AtomicU64::new(0),
            reused_dirs: AtomicU64::new(0),
            rescanned_dirs: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            cancel: AtomicBool::new(false),
            started_at: Instant::now(),
            is_incremental,
        })
    }

    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// Intermediate lock-free tree built in parallel across Rayon worker threads.
struct RawNode {
    name: Box<str>,
    size: u64,
    file_count: u64,
    dir_count: u64,
    modified: u64,
    is_dir: bool,
    children: Vec<RawNode>,
}

/// Perform a full lock-free multi-threaded parallel scan of `root_path`.
pub fn scan_directory(root_path: PathBuf, progress: Arc<ScanProgress>) -> ScanTree {
    scan_directory_with_cache(root_path, None, progress)
}

/// Perform an incremental scan when `prev_tree` is provided:
/// directories whose modification timestamp hasn't changed reuse cached direct file entries
/// without calling `read_dir`, while subdirectories are still checked in parallel.
pub fn scan_directory_with_cache(
    root_path: PathBuf,
    prev_tree: Option<Arc<ScanTree>>,
    progress: Arc<ScanProgress>,
) -> ScanTree {
    let start = Instant::now();

    let root_name: Box<str> = root_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned().into_boxed_str())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| root_path.to_string_lossy().into_owned().into_boxed_str());

    let root_mtime = fs::metadata(&root_path).map(|m| meta_mtime(&m)).unwrap_or(0);
    let prev_ref = prev_tree.as_deref();
    let prev_root_id = prev_ref.map(|t| t.root_id);

    let raw_root = scan_dir_parallel(
        &root_path,
        root_name,
        root_mtime,
        prev_ref,
        prev_root_id,
        &progress,
    );

    finalize_tree(root_path, raw_root, &progress, start.elapsed())
}

fn finalize_tree(
    root_path: PathBuf,
    raw_root: RawNode,
    progress: &ScanProgress,
    elapsed: Duration,
) -> ScanTree {
    let estimated_nodes = (raw_root.file_count + raw_root.dir_count + 1) as usize;
    let mut nodes = Vec::with_capacity(estimated_nodes.min(2_000_000));
    let mut top_heap: BinaryHeap<Reverse<(u64, u32)>> =
        BinaryHeap::with_capacity(TOP_FILES_LIMIT + 1);
    let mut ext_map: HashMap<String, (u64, u64)> = HashMap::with_capacity(256);

    let root_id = flatten_raw(raw_root, None, &mut nodes, &mut top_heap, &mut ext_map);

    let cancelled = progress.is_cancelled();
    let error_count = progress.errors.load(Ordering::Relaxed);
    let reused_dirs = progress.reused_dirs.load(Ordering::Relaxed);
    let rescanned_dirs = progress.rescanned_dirs.load(Ordering::Relaxed);

    let mut tree = ScanTree {
        root_path,
        nodes,
        root_id,
        elapsed,
        error_count,
        cancelled,
        top_files: Vec::new(),
        ext_stats: Vec::new(),
        scanned_at_unix: now_unix_secs(),
        reused_dirs,
        rescanned_dirs,
        from_cache: false,
    };

    let mut top_pairs: Vec<(u64, u32)> = top_heap.into_iter().map(|Reverse(v)| v).collect();
    top_pairs.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    tree.top_files = top_pairs
        .into_iter()
        .map(|(size, node_id)| {
            let name = tree.nodes[node_id as usize].name.to_string();
            let path = tree.full_path(node_id);
            TopFile { size, path, name }
        })
        .collect();

    let mut ext_stats: Vec<ExtStat> = ext_map
        .into_iter()
        .map(|(ext, (total_size, file_count))| ExtStat {
            ext,
            total_size,
            file_count,
        })
        .collect();
    ext_stats.sort_unstable_by(|a, b| b.total_size.cmp(&a.total_size));
    tree.ext_stats = ext_stats;

    tree
}

fn scan_dir_parallel(
    path: &Path,
    name: Box<str>,
    dir_mtime: u64,
    prev_tree: Option<&ScanTree>,
    prev_id: Option<u32>,
    progress: &ScanProgress,
) -> RawNode {
    if progress.is_cancelled() {
        return RawNode {
            name,
            size: 0,
            file_count: 0,
            dir_count: 0,
            modified: dir_mtime,
            is_dir: true,
            children: Vec::new(),
        };
    }

    progress.scanned_dirs.fetch_add(1, Ordering::Relaxed);

    // Fast path: if this directory's modification timestamp matches the cached snapshot,
    // its direct entries were not added/removed/renamed — reuse cached files directly
    // and only check cached subdirectories via lightweight metadata calls!
    if let (Some(pt), Some(pid)) = (prev_tree, prev_id) {
        let pnode = pt.node(pid);
        if pnode.is_dir && pnode.modified != 0 && dir_mtime != 0 && pnode.modified == dir_mtime {
            progress.reused_dirs.fetch_add(1, Ordering::Relaxed);

            let mut files: Vec<RawNode> = Vec::new();
            let mut cached_subdirs: Vec<(PathBuf, Box<str>, u32)> = Vec::new();
            let mut local_file_bytes: u64 = 0;
            let mut local_file_count: u64 = 0;

            for &cid in &pnode.children {
                let cnode = pt.node(cid);
                if cnode.is_dir {
                    cached_subdirs.push((path.join(&*cnode.name), cnode.name.clone(), cid));
                } else {
                    local_file_bytes = local_file_bytes.saturating_add(cnode.size);
                    local_file_count += 1;
                    files.push(RawNode {
                        name: cnode.name.clone(),
                        size: cnode.size,
                        file_count: 1,
                        dir_count: 0,
                        modified: cnode.modified,
                        is_dir: false,
                        children: Vec::new(),
                    });
                }
            }

            if local_file_count > 0 {
                progress
                    .scanned_files
                    .fetch_add(local_file_count, Ordering::Relaxed);
                progress
                    .scanned_bytes
                    .fetch_add(local_file_bytes, Ordering::Relaxed);
            }

            let mut child_dirs: Vec<RawNode> = if cached_subdirs.len() >= 2 {
                cached_subdirs
                    .into_par_iter()
                    .filter_map(|(sub_path, sub_name, sub_pid)| {
                        let meta = fs::metadata(&sub_path).ok()?;
                        if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                            return None;
                        }
                        let sub_mtime = meta_mtime(&meta);
                        Some(scan_dir_parallel(
                            &sub_path,
                            sub_name,
                            sub_mtime,
                            Some(pt),
                            Some(sub_pid),
                            progress,
                        ))
                    })
                    .collect()
            } else {
                cached_subdirs
                    .into_iter()
                    .filter_map(|(sub_path, sub_name, sub_pid)| {
                        let meta = fs::metadata(&sub_path).ok()?;
                        if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                            return None;
                        }
                        let sub_mtime = meta_mtime(&meta);
                        Some(scan_dir_parallel(
                            &sub_path,
                            sub_name,
                            sub_mtime,
                            Some(pt),
                            Some(sub_pid),
                            progress,
                        ))
                    })
                    .collect()
            };

            let mut total_size = local_file_bytes;
            let mut total_files = local_file_count;
            let mut total_dirs = child_dirs.len() as u64;

            for d in &child_dirs {
                total_size = total_size.saturating_add(d.size);
                total_files = total_files.saturating_add(d.file_count);
                total_dirs = total_dirs.saturating_add(d.dir_count);
            }

            child_dirs.append(&mut files);
            child_dirs.sort_unstable_by(|a, b| b.size.cmp(&a.size));

            return RawNode {
                name,
                size: total_size,
                file_count: total_files,
                dir_count: total_dirs,
                modified: dir_mtime,
                is_dir: true,
                children: child_dirs,
            };
        }
    }

    progress.rescanned_dirs.fetch_add(1, Ordering::Relaxed);

    // Build lookup map of cached child directories by name so unchanged children
    // underneath a modified parent can still take the fast path.
    let cached_child_dirs: Option<HashMap<&str, u32>> = match (prev_tree, prev_id) {
        (Some(pt), Some(pid)) => {
            let pnode = pt.node(pid);
            let mut map = HashMap::new();
            for &cid in &pnode.children {
                let cnode = pt.node(cid);
                if cnode.is_dir {
                    map.insert(&*cnode.name, cid);
                }
            }
            if map.is_empty() { None } else { Some(map) }
        }
        _ => None,
    };

    let read_dir = match fs::read_dir(path) {
        Ok(rd) => rd,
        Err(_) => {
            progress.errors.fetch_add(1, Ordering::Relaxed);
            return RawNode {
                name,
                size: 0,
                file_count: 0,
                dir_count: 0,
                modified: dir_mtime,
                is_dir: true,
                children: Vec::new(),
            };
        }
    };

    let mut subdirs: Vec<(PathBuf, Box<str>, u64, Option<u32>)> = Vec::new();
    let mut files: Vec<RawNode> = Vec::new();
    let mut local_file_bytes: u64 = 0;
    let mut local_file_count: u64 = 0;

    for entry_res in read_dir {
        if progress.is_cancelled() {
            break;
        }
        let entry = match entry_res {
            Ok(e) => e,
            Err(_) => {
                progress.errors.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };

        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => {
                progress.errors.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };

        if is_reparse_or_symlink(&meta) {
            continue;
        }

        let child_name: Box<str> = entry
            .file_name()
            .to_string_lossy()
            .into_owned()
            .into_boxed_str();
        let child_mtime = meta_mtime(&meta);

        if meta.is_dir() {
            let prev_cid = cached_child_dirs
                .as_ref()
                .and_then(|m| m.get(&*child_name).copied());
            subdirs.push((entry.path(), child_name, child_mtime, prev_cid));
        } else {
            let size = meta.len();
            local_file_bytes = local_file_bytes.saturating_add(size);
            local_file_count += 1;
            files.push(RawNode {
                name: child_name,
                size,
                file_count: 1,
                dir_count: 0,
                modified: child_mtime,
                is_dir: false,
                children: Vec::new(),
            });
        }
    }

    if local_file_count > 0 {
        progress
            .scanned_files
            .fetch_add(local_file_count, Ordering::Relaxed);
        progress
            .scanned_bytes
            .fetch_add(local_file_bytes, Ordering::Relaxed);
    }

    let mut child_dirs: Vec<RawNode> = if subdirs.len() >= 2 {
        subdirs
            .into_par_iter()
            .map(|(sub_path, sub_name, sub_mtime, prev_cid)| {
                scan_dir_parallel(&sub_path, sub_name, sub_mtime, prev_tree, prev_cid, progress)
            })
            .collect()
    } else {
        subdirs
            .into_iter()
            .map(|(sub_path, sub_name, sub_mtime, prev_cid)| {
                scan_dir_parallel(&sub_path, sub_name, sub_mtime, prev_tree, prev_cid, progress)
            })
            .collect()
    };

    let mut total_size = local_file_bytes;
    let mut total_files = local_file_count;
    let mut total_dirs = child_dirs.len() as u64;

    for d in &child_dirs {
        total_size = total_size.saturating_add(d.size);
        total_files = total_files.saturating_add(d.file_count);
        total_dirs = total_dirs.saturating_add(d.dir_count);
    }

    child_dirs.append(&mut files);
    child_dirs.sort_unstable_by(|a, b| b.size.cmp(&a.size));

    RawNode {
        name,
        size: total_size,
        file_count: total_files,
        dir_count: total_dirs,
        modified: dir_mtime,
        is_dir: true,
        children: child_dirs,
    }
}

#[inline]
fn meta_mtime(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[inline]
fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

fn flatten_raw(
    raw: RawNode,
    parent: Option<u32>,
    nodes: &mut Vec<FileNode>,
    top_heap: &mut BinaryHeap<Reverse<(u64, u32)>>,
    ext_map: &mut HashMap<String, (u64, u64)>,
) -> u32 {
    let my_id = nodes.len() as u32;
    let is_dir = raw.is_dir;
    let size = raw.size;

    if !is_dir {
        if size > 0 {
            if top_heap.len() < TOP_FILES_LIMIT {
                top_heap.push(Reverse((size, my_id)));
            } else if let Some(&Reverse((min_size, _))) = top_heap.peek() {
                if size > min_size {
                    top_heap.pop();
                    top_heap.push(Reverse((size, my_id)));
                }
            }
        }

        let ext = extract_ext(&raw.name);
        let entry = ext_map.entry(ext).or_insert((0, 0));
        entry.0 = entry.0.saturating_add(size);
        entry.1 += 1;
    }

    nodes.push(FileNode {
        name: raw.name,
        size: raw.size,
        file_count: raw.file_count,
        dir_count: raw.dir_count,
        modified: raw.modified,
        is_dir,
        parent,
        children: Vec::with_capacity(raw.children.len()),
    });

    if !raw.children.is_empty() {
        let mut child_ids = Vec::with_capacity(raw.children.len());
        for child in raw.children {
            let cid = flatten_raw(child, Some(my_id), nodes, top_heap, ext_map);
            child_ids.push(cid);
        }
        nodes[my_id as usize].children = child_ids;
    }

    my_id
}

fn extract_ext(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && ext.len() <= 12 => {
            format!(".{}", ext.to_ascii_lowercase())
        }
        _ => "(无扩展名)".to_string(),
    }
}
