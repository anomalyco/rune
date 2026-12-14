//! Cross-platform, race-free file scanning and change detection for `rune dev`.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use notify::{RecursiveMode, Watcher};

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
        all.sort_unstable();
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
    out.sort_unstable();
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
/// only when metadata changed and reusing shared `Arc` buffers for unchanged files.
/// If any file changes while being read, returns `Err` without mutating `cache`.
pub fn scan_sources_arc(
    cache: &mut FileCache,
    sources: &[(String, PathBuf)],
) -> io::Result<ArcSnapshot> {
    let mut next_entries: BTreeMap<String, (FileStamp, Arc<[u8]>)> = BTreeMap::new();
    for (key, path) in sources {
        if is_ignored_file(path) {
            continue;
        }
        let before = match FileStamp::from_path(path) {
            Ok(s) => s,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        if let Some((cached_stamp, cached_bytes)) = cache.entries.get(key)
            && *cached_stamp == before
        {
            next_entries.insert(key.clone(), (before, Arc::clone(cached_bytes)));
            continue;
        }
        let data: Arc<[u8]> = fs::read(path)?.into();
        if FileStamp::from_path(path)? != before {
            return Err(io::Error::other(format!(
                "input changed while reading: {key}"
            )));
        }
        next_entries.insert(key.clone(), (before, data));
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
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                ops.push(PendingOp::Remove(key.clone()));
                continue;
            }
            Err(err) => return Err(err),
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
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

/// Quiet write-settle window after the first filesystem event before scanning, coalescing
/// editor temp-file + rename bursts into a single reload.
pub const SETTLE_WINDOW: Duration = Duration::from_millis(8);

/// Maximum time a continuous burst of filesystem events may defer a reload.
pub const MAX_COALESCE: Duration = Duration::from_millis(60);

/// Fast adaptive poll interval used when an OS file watcher cannot watch every root or emits a
/// fatal watcher error.
pub const FALLBACK_POLL_INTERVAL: Duration = Duration::from_millis(15);

/// Blocking wait slice used while idle so dev loops can check child process liveness without
/// walking directories or statting files.
pub const IDLE_LIVENESS_INTERVAL: Duration = Duration::from_millis(50);

/// Host-only monotonic clock helper (`rune-cli` does not depend on `rune-core`).
#[allow(clippy::disallowed_methods)]
fn monotonic_now() -> Instant {
    Instant::now()
}

/// Outcome of waiting for filesystem changes via [`FileWatcher::wait_for_change`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchWait {
    /// At least one relevant filesystem event arrived (or the polling fallback slice elapsed).
    Changed,
    /// No relevant filesystem event arrived before the wait deadline expired.
    Timeout,
}

/// Detailed outcome of waiting for filesystem events via [`FileWatcher::wait_for_events`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    /// No relevant filesystem event arrived before the wait deadline expired.
    Timeout,
    /// Specific non-ignored paths changed; callers can stat/read only these paths.
    Paths(Vec<PathBuf>),
    /// A one-shot full directory scan is required (`need_rescan()`, polling fallback, or a
    /// structural directory change).
    FullRescan,
}

/// Returns `true` when an OS filesystem event path points inside a skipped build/VCS directory
/// (`target`, `.git`, `__pycache__`, `node_modules`) relative to `roots`, or matches
/// [`is_ignored_file`].
pub fn is_ignored_event_path(path: &Path, roots: &[PathBuf]) -> bool {
    if is_ignored_file(path) {
        return true;
    }
    let rel = roots
        .iter()
        .find_map(|root| path.strip_prefix(root).ok())
        .unwrap_or(path);
    rel.components().any(|comp| {
        matches!(
            comp,
            std::path::Component::Normal(name) if is_skip_dir_name(name)
        )
    })
}

/// Deduplicates recursive watch roots by dropping paths already covered by an ancestor root.
pub fn dedup_watch_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut unique: Vec<PathBuf> = Vec::with_capacity(roots.len());
    for root in roots {
        if !unique.contains(root) {
            unique.push(root.clone());
        }
    }
    unique.sort_by_key(|p| p.components().count());
    let mut kept: Vec<PathBuf> = Vec::with_capacity(unique.len());
    for root in unique {
        if !kept.iter().any(|ancestor| root.starts_with(ancestor)) {
            kept.push(root);
        }
    }
    kept
}

/// Appends direct non-symlink, non-`SKIP_DIRS` child directories of `dir` into `out` in
/// deterministic sorted order.
pub(crate) fn collect_watchable_child_dirs(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_symlink() && file_type.is_dir() && !is_skip_dir_name(&entry.file_name()) {
            children.push(entry.path());
        }
    }
    children.sort();
    for child in children {
        if !out.contains(&child) {
            out.push(child);
        }
    }
}

fn should_split_recursive_root(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        name == OsStr::new("Cargo.toml") || is_skip_dir_name(&name)
    })
}

/// Plans `(recursive_dirs, non_recursive_dirs)` for OS watch registration so project roots are
/// watched `NonRecursive` and `SKIP_DIRS` (`target`, `.git`, `__pycache__`, `node_modules`) are
/// never registered for recursive watches.
pub fn plan_watch_roots(
    recursive_roots: &[PathBuf],
    non_recursive_roots: &[PathBuf],
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut final_rec: Vec<PathBuf> = Vec::new();
    let mut final_non_rec: Vec<PathBuf> = Vec::new();
    for dir in dedup_watch_roots(recursive_roots) {
        if !dir.is_dir() {
            continue;
        }
        if should_split_recursive_root(&dir) {
            if !final_non_rec.contains(&dir) {
                final_non_rec.push(dir.clone());
            }
            collect_watchable_child_dirs(&dir, &mut final_rec);
        } else if !final_rec.contains(&dir) {
            final_rec.push(dir);
        }
    }
    let final_rec = dedup_watch_roots(&final_rec);
    for dir in non_recursive_roots {
        if dir.is_dir()
            && !final_rec.iter().any(|r| dir.starts_with(r))
            && !final_non_rec.contains(dir)
        {
            final_non_rec.push(dir.clone());
        }
    }
    (final_rec, final_non_rec)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WatchSignal {
    Paths(Vec<PathBuf>),
    Rescan,
    FallbackToPoll,
}

struct NotifyState {
    watcher: notify::RecommendedWatcher,
    watched_recursive: Vec<PathBuf>,
}

enum WatchBackend {
    Notify {
        state: Mutex<NotifyState>,
        non_recursive: Vec<PathBuf>,
        rx: Receiver<WatchSignal>,
    },
    #[cfg(test)]
    TestChannel {
        rx: Receiver<WatchSignal>,
    },
    Polling,
}

/// Event-driven filesystem watcher with an 8 ms write-settle coalesce window, path-targeted
/// incremental change reporting, non-recursive project roots (excluding `target/` and `.git/`),
/// and one-shot `need_rescan()` recovery without permanently latching polling fallback.
pub struct FileWatcher {
    backend: WatchBackend,
    fallback_polling: AtomicBool,
}

impl FileWatcher {
    /// Starts watching `recursive_roots` and `non_recursive_roots`, splitting project roots that
    /// contain `Cargo.toml` or `SKIP_DIRS` into `NonRecursive` root watches plus `Recursive`
    /// watches on non-skipped child directories.
    pub fn from_roots(recursive_roots: &[PathBuf], non_recursive_roots: &[PathBuf]) -> Self {
        let (recursive, non_recursive) = plan_watch_roots(recursive_roots, non_recursive_roots);
        if recursive.is_empty() && non_recursive.is_empty() {
            return Self::polling();
        }

        let mut filter_roots =
            Vec::with_capacity(recursive.len() + non_recursive.len() + recursive_roots.len());
        filter_roots.extend(recursive.iter().cloned());
        filter_roots.extend(non_recursive.iter().cloned());
        for root in recursive_roots {
            if !filter_roots.contains(root) {
                filter_roots.push(root.clone());
            }
        }

        let (tx, rx) = mpsc::channel::<WatchSignal>();
        let watcher_res =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                let Ok(event) = event else {
                    tx.send(WatchSignal::FallbackToPoll).ok();
                    return;
                };
                if event.need_rescan() || event.kind.is_other() {
                    tx.send(WatchSignal::Rescan).ok();
                    return;
                }
                if !event.kind.is_modify() && !event.kind.is_create() && !event.kind.is_remove() {
                    return;
                }
                if event.paths.is_empty() {
                    tx.send(WatchSignal::Rescan).ok();
                    return;
                }
                let kept: Vec<PathBuf> = event
                    .paths
                    .into_iter()
                    .filter(|p| !is_ignored_event_path(p, &filter_roots))
                    .collect();
                if !kept.is_empty() {
                    tx.send(WatchSignal::Paths(kept)).ok();
                }
            });

        let Ok(mut watcher) = watcher_res else {
            return Self::polling();
        };

        let mut watched_any = false;
        let mut watched_recursive = Vec::with_capacity(recursive.len());
        for dir in &recursive {
            if !dir.is_dir() {
                continue;
            }
            if watcher.watch(dir, RecursiveMode::Recursive).is_err() {
                return Self::polling();
            }
            watched_recursive.push(dir.clone());
            watched_any = true;
        }
        for dir in &non_recursive {
            if !dir.is_dir() {
                continue;
            }
            if watcher.watch(dir, RecursiveMode::NonRecursive).is_err() {
                return Self::polling();
            }
            watched_any = true;
        }

        if !watched_any {
            return Self::polling();
        }
        Self {
            backend: WatchBackend::Notify {
                state: Mutex::new(NotifyState {
                    watcher,
                    watched_recursive,
                }),
                non_recursive,
                rx,
            },
            fallback_polling: AtomicBool::new(false),
        }
    }

    fn polling() -> Self {
        Self {
            backend: WatchBackend::Polling,
            fallback_polling: AtomicBool::new(true),
        }
    }

    #[cfg(test)]
    fn from_test_channel(rx: Receiver<WatchSignal>) -> Self {
        Self {
            backend: WatchBackend::TestChannel { rx },
            fallback_polling: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    fn registered_roots(&self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        match &self.backend {
            WatchBackend::Notify {
                state,
                non_recursive,
                ..
            } => {
                let rec = state
                    .lock()
                    .map(|g| g.watched_recursive.clone())
                    .unwrap_or_default();
                (rec, non_recursive.clone())
            }
            WatchBackend::TestChannel { .. } | WatchBackend::Polling => (Vec::new(), Vec::new()),
        }
    }

    /// Returns `true` when backed by a healthy OS event watcher rather than the polling fallback.
    pub fn is_event_driven(&self) -> bool {
        let has_backend = match &self.backend {
            WatchBackend::Notify { .. } => true,
            #[cfg(test)]
            WatchBackend::TestChannel { .. } => true,
            WatchBackend::Polling => false,
        };
        has_backend && !self.fallback_polling.load(Ordering::Acquire)
    }

    fn maybe_watch_new_child_dir(&self, path: &Path) {
        let WatchBackend::Notify {
            state,
            non_recursive,
            ..
        } = &self.backend
        else {
            return;
        };
        if path.file_name().is_some_and(is_skip_dir_name) {
            return;
        }
        let is_direct_child = path
            .parent()
            .is_some_and(|parent| non_recursive.iter().any(|nr| nr.as_path() == parent));
        if !is_direct_child
            || !fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
        {
            return;
        }
        let guard = state.lock();
        let Ok(mut guard) = guard else {
            return;
        };
        if guard.watched_recursive.iter().any(|w| w.as_path() == path) {
            return;
        }
        if guard.watcher.watch(path, RecursiveMode::Recursive).is_ok() {
            guard.watched_recursive.push(path.to_path_buf());
        } else {
            self.fallback_polling.store(true, Ordering::Release);
        }
    }

    /// Waits up to `max_wait` for filesystem events, coalescing rapid bursts over
    /// [`SETTLE_WINDOW`] (capped at [`MAX_COALESCE`]) and returning either the exact touched paths
    /// or [`WatchEvent::FullRescan`] on `need_rescan()`, polling fallback, or directory changes.
    pub fn wait_for_events(&self, max_wait: Duration) -> WatchEvent {
        if self.fallback_polling.load(Ordering::Acquire) {
            std::thread::sleep(max_wait.min(FALLBACK_POLL_INTERVAL));
            return WatchEvent::FullRescan;
        }
        let rx = match &self.backend {
            WatchBackend::Notify { rx, .. } => rx,
            #[cfg(test)]
            WatchBackend::TestChannel { rx } => rx,
            WatchBackend::Polling => {
                std::thread::sleep(max_wait.min(FALLBACK_POLL_INTERVAL));
                return WatchEvent::FullRescan;
            }
        };

        let mut paths: Vec<PathBuf> = Vec::new();
        let mut needs_rescan = false;
        match rx.recv_timeout(max_wait) {
            Ok(WatchSignal::Paths(initial)) => paths.extend(initial),
            Ok(WatchSignal::Rescan) => needs_rescan = true,
            Ok(WatchSignal::FallbackToPoll) => {
                self.fallback_polling.store(true, Ordering::Release);
                return WatchEvent::FullRescan;
            }
            Err(RecvTimeoutError::Timeout) => return WatchEvent::Timeout,
            Err(RecvTimeoutError::Disconnected) => {
                self.fallback_polling.store(true, Ordering::Release);
                std::thread::sleep(max_wait.min(FALLBACK_POLL_INTERVAL));
                return WatchEvent::FullRescan;
            }
        }

        let burst_start = monotonic_now();
        loop {
            let remaining = MAX_COALESCE.saturating_sub(burst_start.elapsed());
            if remaining.is_zero() {
                break;
            }
            match rx.recv_timeout(SETTLE_WINDOW.min(remaining)) {
                Ok(WatchSignal::Paths(more)) => paths.extend(more),
                Ok(WatchSignal::Rescan) => needs_rescan = true,
                Ok(WatchSignal::FallbackToPoll) => {
                    self.fallback_polling.store(true, Ordering::Release);
                    needs_rescan = true;
                    break;
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    self.fallback_polling.store(true, Ordering::Release);
                    needs_rescan = true;
                    break;
                }
            }
        }

        let mut deduped: Vec<PathBuf> = Vec::with_capacity(paths.len());
        for path in paths {
            if !deduped.contains(&path) {
                if path.is_dir() {
                    self.maybe_watch_new_child_dir(&path);
                    needs_rescan = true;
                }
                deduped.push(path);
            }
        }

        if needs_rescan || deduped.is_empty() {
            WatchEvent::FullRescan
        } else {
            WatchEvent::Paths(deduped)
        }
    }

    /// Waits up to `max_wait` for a filesystem event. When an event arrives, drains subsequent
    /// burst events until [`SETTLE_WINDOW`] of quiet elapses (capped at [`MAX_COALESCE`]).
    pub fn wait_for_change(&self, max_wait: Duration) -> WatchWait {
        match self.wait_for_events(max_wait) {
            WatchEvent::Timeout => WatchWait::Timeout,
            WatchEvent::Paths(_) | WatchEvent::FullRescan => WatchWait::Changed,
        }
    }
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
