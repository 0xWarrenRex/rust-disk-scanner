use rayon::prelude::*;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::fs::MetadataExt;

const TOP_FILES_LIMIT: usize = 200;

/// Compact node stored in a flat Vec arena for cache locality and minimal heap overhead.
#[derive(Debug, Clone)]
pub struct FileNode {
    pub name: Box<str>,
    pub size: u64,
    pub file_count: u64,
    pub dir_count: u64,
    pub is_dir: bool,
    pub parent: Option<u32>,
    pub children: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct TopFile {
    pub size: u64,
    pub path: PathBuf,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct ExtStat {
    pub ext: String,
    pub total_size: u64,
    pub file_count: u64,
}

/// Complete scan result ready for instant interactive browsing.
#[derive(Debug)]
pub struct ScanTree {
    pub root_path: PathBuf,
    pub nodes: Vec<FileNode>,
    pub root_id: u32,
    pub elapsed: Duration,
    pub error_count: u64,
    pub cancelled: bool,
    pub top_files: Vec<TopFile>,
    pub ext_stats: Vec<ExtStat>,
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
                // Fallback: match against full path when query contains path separators or multi-segment terms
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
    pub errors: AtomicU64,
    pub cancel: AtomicBool,
    pub started_at: Instant,
}

impl ScanProgress {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            scanned_files: AtomicU64::new(0),
            scanned_dirs: AtomicU64::new(0),
            scanned_bytes: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            cancel: AtomicBool::new(false),
            started_at: Instant::now(),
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
    is_dir: bool,
    children: Vec<RawNode>,
}

/// Perform a lock-free multi-threaded parallel scan of `root_path`.
pub fn scan_directory(root_path: PathBuf, progress: Arc<ScanProgress>) -> ScanTree {
    let start = Instant::now();

    let root_name: Box<str> = root_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned().into_boxed_str())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| root_path.to_string_lossy().into_owned().into_boxed_str());

    let raw_root = scan_dir_parallel(&root_path, root_name, &progress);

    // Flatten RawNode tree into a cache-friendly Vec<FileNode> arena and collect stats.
    let estimated_nodes = (raw_root.file_count + raw_root.dir_count + 1) as usize;
    let mut nodes = Vec::with_capacity(estimated_nodes.min(2_000_000));
    let mut top_heap: BinaryHeap<Reverse<(u64, u32)>> = BinaryHeap::with_capacity(TOP_FILES_LIMIT + 1);
    let mut ext_map: HashMap<String, (u64, u64)> = HashMap::with_capacity(256);

    let root_id = flatten_raw(
        raw_root,
        None,
        &mut nodes,
        &mut top_heap,
        &mut ext_map,
    );

    let cancelled = progress.is_cancelled();
    let error_count = progress.errors.load(Ordering::Relaxed);
    let elapsed = start.elapsed();

    let mut tree = ScanTree {
        root_path,
        nodes,
        root_id,
        elapsed,
        error_count,
        cancelled,
        top_files: Vec::new(),
        ext_stats: Vec::new(),
    };

    // Build sorted top-N largest files list
    let mut top_pairs: Vec<(u64, u32)> = top_heap.into_iter().map(|Reverse(v)| v).collect();
    top_pairs.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    tree.top_files = top_pairs
        .into_iter()
        .map(|(size, node_id)| {
            let name = tree.nodes[node_id as usize].name.to_string();
            let path = tree.full_path(node_id);
            TopFile {
                size,
                path,
                name,
            }
        })
        .collect();

    // Build sorted extension statistics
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

fn scan_dir_parallel(path: &Path, name: Box<str>, progress: &ScanProgress) -> RawNode {
    if progress.is_cancelled() {
        return RawNode {
            name,
            size: 0,
            file_count: 0,
            dir_count: 0,
            is_dir: true,
            children: Vec::new(),
        };
    }

    progress.scanned_dirs.fetch_add(1, Ordering::Relaxed);

    let read_dir = match fs::read_dir(path) {
        Ok(rd) => rd,
        Err(_) => {
            progress.errors.fetch_add(1, Ordering::Relaxed);
            return RawNode {
                name,
                size: 0,
                file_count: 0,
                dir_count: 0,
                is_dir: true,
                children: Vec::new(),
            };
        }
    };

    let mut subdirs: Vec<(PathBuf, Box<str>)> = Vec::new();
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

        // On Windows, DirEntry::metadata() reuses WIN32_FIND_DATA without extra syscalls.
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => {
                progress.errors.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };

        // Skip symlinks and Windows reparse points (junctions/mount points) to avoid loops & double counting.
        if is_reparse_or_symlink(&meta) {
            continue;
        }

        let child_name: Box<str> = entry
            .file_name()
            .to_string_lossy()
            .into_owned()
            .into_boxed_str();

        if meta.is_dir() {
            subdirs.push((entry.path(), child_name));
        } else {
            let size = meta.len();
            local_file_bytes = local_file_bytes.saturating_add(size);
            local_file_count += 1;
            files.push(RawNode {
                name: child_name,
                size,
                file_count: 1,
                dir_count: 0,
                is_dir: false,
                children: Vec::new(),
            });
        }
    }

    // Batch-update atomic progress counters once per directory to minimize cache-line contention.
    if local_file_count > 0 {
        progress
            .scanned_files
            .fetch_add(local_file_count, Ordering::Relaxed);
        progress
            .scanned_bytes
            .fetch_add(local_file_bytes, Ordering::Relaxed);
    }

    // Recursively scan subdirectories in parallel using Rayon's work-stealing pool.
    let mut child_dirs: Vec<RawNode> = if subdirs.len() >= 2 {
        subdirs
            .into_par_iter()
            .map(|(sub_path, sub_name)| scan_dir_parallel(&sub_path, sub_name, progress))
            .collect()
    } else {
        subdirs
            .into_iter()
            .map(|(sub_path, sub_name)| scan_dir_parallel(&sub_path, sub_name, progress))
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
    // Pre-sort children by size descending so UI rendering & treemap layout are instant.
    child_dirs.sort_unstable_by(|a, b| b.size.cmp(&a.size));

    RawNode {
        name,
        size: total_size,
        file_count: total_files,
        dir_count: total_dirs,
        is_dir: true,
        children: child_dirs,
    }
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
        // Track top largest files using a min-heap of size TOP_FILES_LIMIT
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

        // Accumulate extension stats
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
