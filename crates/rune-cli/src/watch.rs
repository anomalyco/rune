//! Cross-platform, race-free file scanning and change detection for `rune dev`.

mod watcher;

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

#[cfg(test)]
use watcher::WatchSignal;
pub(crate) use watcher::collect_watchable_child_dirs;
pub use watcher::{
    FALLBACK_POLL_INTERVAL, FileWatcher, IDLE_LIVENESS_INTERVAL, MAX_COALESCE, SETTLE_WINDOW,
    WatchEvent, WatchWait, dedup_watch_roots, is_ignored_event_path, plan_watch_roots,
};

const SKIP_DIRS: &[&str] = &["target", ".git", "__pycache__", "node_modules"];

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
}

impl FileStamp {
    fn from_path(path: &Path) -> io::Result<Self> {
        Ok(Self::from_meta(&fs::metadata(path)?))
    }

    fn from_meta(meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                len: meta.len(),
                modified: meta.modified().ok(),
                dev: meta.dev(),
                ino: meta.ino(),
                ctime: meta.ctime(),
                ctime_nsec: meta.ctime_nsec(),
            }
        }
        #[cfg(not(unix))]
        {
            Self {
                len: meta.len(),
                modified: meta.modified().ok(),
            }
        }
    }
}

/// A deterministic snapshot mapping normalized POSIX keys to file bytes.
pub type Snapshot = BTreeMap<String, Vec<u8>>;

/// Shared-bytes snapshot mapping normalized POSIX keys to immutable `Arc<[u8]>` buffers so
/// unchanged files require only an `Arc::clone` instead of copying file contents.
pub type ArcSnapshot = BTreeMap<String, Arc<[u8]>>;

/// Caches file metadata stamps + shared contents so unchanged files are not re-read or copied
/// on every scan.
#[derive(Debug, Default)]
pub struct FileCache {
    entries: BTreeMap<String, (FileStamp, Arc<[u8]>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub modified: Vec<String>,
}

impl SnapshotDiff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.modified.is_empty()
    }

    pub fn all_changed(&self) -> Vec<String> {
        let mut all =
            Vec::with_capacity(self.added.len() + self.removed.len() + self.modified.len());
        all.extend(
            self.added
                .iter()
                .chain(self.removed.iter())
                .chain(self.modified.iter())
                .cloned(),
        );
        rune_core::sort::small_sort_unstable_by(&mut all, |a, b| a < b);
        all.dedup();
        all
    }
}

fn diff_maps<V>(
    before: &BTreeMap<String, V>,
    after: &BTreeMap<String, V>,
    same: impl Fn(&V, &V) -> bool,
) -> SnapshotDiff {
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut modified = Vec::new();
    for (k, after_val) in after {
        match before.get(k) {
            None => added.push(k.clone()),
            Some(before_val) if !same(before_val, after_val) => modified.push(k.clone()),
            Some(_) => {}
        }
    }
    for k in before.keys() {
        if !after.contains_key(k) {
            removed.push(k.clone());
        }
    }
    SnapshotDiff {
        added,
        removed,
        modified,
    }
}

/// Computes the exact set of added, removed, and modified keys between two snapshots.
pub fn diff_snapshots(before: &Snapshot, after: &Snapshot) -> SnapshotDiff {
    diff_maps(before, after, |a, b| a == b)
}

/// Computes the exact set of added, removed, and modified keys between two `Arc`-backed snapshots,
/// short-circuiting unchanged files via `Arc::ptr_eq`.
pub fn diff_arc_snapshots(before: &ArcSnapshot, after: &ArcSnapshot) -> SnapshotDiff {
    diff_maps(before, after, |a, b| {
        Arc::ptr_eq(a, b) || a.as_ref() == b.as_ref()
    })
}

/// Returns `true` when `name` matches one of the skipped build/VCS directory names.
pub(crate) fn is_skip_dir_name(name: &OsStr) -> bool {
    name.to_str().is_some_and(|n| SKIP_DIRS.contains(&n))
}

fn is_jetbrains_temp_name(name: &str) -> bool {
    name.find("___jb_")
        .is_some_and(|idx| name[idx + "___jb_".len()..].ends_with("___"))
}

/// Returns `true` if a file path should be ignored for security or editor/build-noise reasons
/// (`.git` pointer files, `.env*`, `*.pem` / `*.key`, and editor swap/temp/backup files such as
/// `*.swp`, `*.swx`, `*.tmp`, `*.bak`, `*~`, `.#*`, `#*#`, `*___jb_*___`, and Vim `4913`).
pub fn is_ignored_file(path: &Path) -> bool {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if name == ".git"
        || name.starts_with(".env")
        || name == "4913"
        || name.ends_with('~')
        || name.starts_with(".#")
        || (name.len() >= 2 && name.starts_with('#') && name.ends_with('#'))
        || is_jetbrains_temp_name(name)
    {
        return true;
    }
    matches!(
        path.extension().and_then(|s| s.to_str()),
        Some("pem" | "key" | "swp" | "swx" | "tmp" | "bak")
    )
}

/// Walks `root` recursively, collecting relative POSIX paths for every non-ignored file while
/// skipping `target`, `.git` (directories and submodule/worktree pointer files), `__pycache__`,
/// and `node_modules`.
pub fn walk_files(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    walk_recursive(root, root, &mut out);
    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| a < b);
    out
}

fn walk_recursive(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        // Build the joined `PathBuf` only for entries that are walked or kept. A non-UTF-8 name
        // never equals an ASCII skip name, so `to_str` matches the lossy comparison.
        if file_type.is_dir() {
            if !is_skip_dir_name(&entry.file_name()) {
                walk_recursive(root, &entry.path(), out);
            }
        } else if file_type.is_file() {
            let path = entry.path();
            if !is_ignored_file(&path)
                && let Ok(rel) = path.strip_prefix(root)
            {
                let posix = crate::glob::normalize_rel(&rel.to_string_lossy());
                if !posix.is_empty() {
                    out.push(posix);
                }
            }
        }
    }
}

/// Scans `sources` (`(key, host_path)` pairs) into an `Arc<[u8]>`-backed snapshot, reading bytes
/// only when metadata changed and reusing shared `Arc` buffers and cached `String` keys for
/// surviving files. If any file fails to read or changes while being read, returns `Err` without
/// mutating `cache`.
pub fn scan_sources_arc(
    cache: &mut FileCache,
    sources: &[(String, PathBuf)],
) -> io::Result<ArcSnapshot> {
    enum PlannedEntry<'a> {
        Reuse(&'a str),
        Replace,
    }

    // Phase 1: stat and read all changed inputs before mutating `cache.entries` so any mid-scan
    // error leaves existing cached entries, keys, and `Arc` buffers untouched.
    let mut planned: Vec<PlannedEntry<'_>> = Vec::with_capacity(sources.len());
    let mut updated: Vec<(&str, FileStamp, Arc<[u8]>)> = Vec::new();
    for (key, path) in sources {
        if is_ignored_file(path) {
            continue;
        }
        let before = match FileStamp::from_path(path) {
            Ok(s) => s,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        if let Some((cached_stamp, _)) = cache.entries.get(key)
            && *cached_stamp == before
        {
            planned.push(PlannedEntry::Reuse(key.as_str()));
            continue;
        }
        let data: Arc<[u8]> = fs::read(path)?.into();
        if FileStamp::from_path(path)? != before {
            return Err(io::Error::other(format!(
                "input changed while reading: {key}"
            )));
        }
        updated.push((key.as_str(), before, data));
        planned.push(PlannedEntry::Replace);
    }

    // Phase 2: move surviving keys (and unchanged `(FileStamp, Arc<[u8]>)` values) out of
    // `cache.entries` without cloning `String` keys. Walking in reverse preserves last-writer-wins
    // semantics if `sources` contains duplicate keys.
    let mut next_entries: BTreeMap<String, (FileStamp, Arc<[u8]>)> = BTreeMap::new();
    let mut updated_iter = updated.into_iter();
    for entry in planned.into_iter().rev() {
        match entry {
            PlannedEntry::Reuse(key) => {
                if !next_entries.contains_key(key)
                    && let Some((cached_key, cached_val)) = cache.entries.remove_entry(key)
                {
                    next_entries.insert(cached_key, cached_val);
                }
            }
            PlannedEntry::Replace => {
                if let Some((key, stamp, data)) = updated_iter.next_back()
                    && !next_entries.contains_key(key)
                {
                    let owned_key = cache
                        .entries
                        .remove_entry(key)
                        .map_or_else(|| key.to_owned(), |(cached_key, _)| cached_key);
                    next_entries.insert(owned_key, (stamp, data));
                }
            }
        }
    }
    let snapshot = next_entries
        .iter()
        .map(|(k, (_, bytes))| (k.clone(), Arc::clone(bytes)))
        .collect();
    cache.entries = next_entries;
    Ok(snapshot)
}

/// Scans `sources` (`(key, host_path)` pairs), reading bytes only when metadata changed.
/// If any file changes while being read, returns `Err` without mutating `cache`.
pub fn scan_sources(cache: &mut FileCache, sources: &[(String, PathBuf)]) -> io::Result<Snapshot> {
    Ok(scan_sources_arc(cache, sources)?
        .into_iter()
        .map(|(k, bytes)| (k, bytes.to_vec()))
        .collect())
}

/// Incrementally stats and reads only the specific `(key, host_path)` candidates reported by the
/// OS watcher, updating `cache` and `baseline` in place and returning the exact [`SnapshotDiff`]
/// without walking any directories.
///
/// If any candidate file changes while being read (editor mid-save), returns `Err` without
/// mutating `cache` or `baseline`.
pub fn scan_incremental_paths(
    cache: &mut FileCache,
    baseline: &mut ArcSnapshot,
    candidates: &[(String, PathBuf)],
) -> io::Result<SnapshotDiff> {
    enum PendingOp {
        Remove(String),
        Upsert {
            key: String,
            stamp: FileStamp,
            data: Arc<[u8]>,
        },
    }

    let mut ops: Vec<PendingOp> = Vec::with_capacity(candidates.len());
    let mut seen_keys: Vec<&str> = Vec::with_capacity(candidates.len());
    for (key, path) in candidates {
        if seen_keys.contains(&key.as_str()) {
            continue;
        }
        seen_keys.push(key.as_str());
        if is_ignored_file(path) {
            continue;
        }
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                ops.push(PendingOp::Remove(key.clone()));
                continue;
            }
            Err(err) => return Err(err),
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            if baseline.contains_key(key) || cache.entries.contains_key(key) {
                ops.push(PendingOp::Remove(key.clone()));
            }
            continue;
        }
        let before = FileStamp::from_meta(&meta);
        if let Some((cached_stamp, cached_bytes)) = cache.entries.get(key)
            && *cached_stamp == before
        {
            if !baseline.contains_key(key) {
                ops.push(PendingOp::Upsert {
                    key: key.clone(),
                    stamp: before,
                    data: Arc::clone(cached_bytes),
                });
            }
            continue;
        }
        let data: Arc<[u8]> = fs::read(path)?.into();
        if FileStamp::from_path(path)? != before {
            return Err(io::Error::other(format!(
                "input changed while reading: {key}"
            )));
        }
        ops.push(PendingOp::Upsert {
            key: key.clone(),
            stamp: before,
            data,
        });
    }

    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut modified = Vec::new();
    for op in ops {
        match op {
            PendingOp::Remove(key) => {
                cache.entries.remove(&key);
                if baseline.remove(&key).is_some() {
                    removed.push(key);
                }
            }
            PendingOp::Upsert { key, stamp, data } => {
                cache
                    .entries
                    .insert(key.clone(), (stamp, Arc::clone(&data)));
                match baseline.get(&key) {
                    None => {
                        baseline.insert(key.clone(), data);
                        added.push(key);
                    }
                    Some(prev) if prev.as_ref() != data.as_ref() => {
                        baseline.insert(key.clone(), data);
                        modified.push(key);
                    }
                    Some(_) => {}
                }
            }
        }
    }
    Ok(SnapshotDiff {
        added,
        removed,
        modified,
    })
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
