//! Cross-platform, race-free file scanning and change detection for `rune dev`.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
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
        let meta = fs::metadata(path)?;
        Ok(Self::from_meta(&meta))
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

/// Caches file metadata stamps + contents so unchanged files are not re-read on every poll.
#[derive(Debug, Default)]
pub struct FileCache {
    entries: BTreeMap<String, (FileStamp, Vec<u8>)>,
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

/// Computes the exact set of added, removed, and modified keys between two snapshots.
pub fn diff_snapshots(before: &Snapshot, after: &Snapshot) -> SnapshotDiff {
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut modified = Vec::new();

    for (k, after_bytes) in after {
        match before.get(k) {
            None => added.push(k.clone()),
            Some(before_bytes) if before_bytes != after_bytes => modified.push(k.clone()),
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

/// Returns `true` if a file path should be ignored for security or build-noise reasons
/// (`.git` pointer files, `.env*`, and `*.pem` / `*.key`).
pub fn is_ignored_file(path: &Path) -> bool {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if name == ".git" || name.starts_with(".env") {
        return true;
    }
    matches!(
        path.extension().and_then(|s| s.to_str()),
        Some("pem" | "key")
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
            let name = entry.file_name();
            if name.to_str().is_some_and(|n| SKIP_DIRS.contains(&n)) {
                continue;
            }
            walk_recursive(root, &entry.path(), out);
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

/// Scans `sources` (`(key, host_path)` pairs), reading bytes only when metadata changed.
/// If any file changes while being read, returns `Err` without mutating `cache`.
pub fn scan_sources(
    cache: &mut FileCache,
    sources: &[(String, PathBuf)],
) -> io::Result<Snapshot> {
    let mut next_entries: BTreeMap<String, (FileStamp, Vec<u8>)> = BTreeMap::new();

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
            next_entries.insert(key.clone(), (before, cached_bytes.clone()));
            continue;
        }

        let data = fs::read(path)?;
        let after = FileStamp::from_path(path)?;
        if after != before {
            return Err(io::Error::other(format!(
                "input changed while reading: {key}"
            )));
        }
        next_entries.insert(key.clone(), (before, data));
    }

    let snapshot = next_entries
        .iter()
        .map(|(k, (_, bytes))| (k.clone(), bytes.clone()))
        .collect();
    cache.entries = next_entries;
    Ok(snapshot)
}


/// Quiet write-settle window after the first filesystem event before scanning, coalescing
/// editor temp-file + rename bursts into a single reload.
pub const SETTLE_WINDOW: Duration = Duration::from_millis(8);

/// Maximum time a continuous burst of filesystem events may defer a reload.
pub const MAX_COALESCE: Duration = Duration::from_millis(60);

/// Fast adaptive poll interval used when an OS file watcher cannot watch every root or emits a
/// rescan/overflow error.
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
            std::path::Component::Normal(name)
                if name.to_str().is_some_and(|s| SKIP_DIRS.contains(&s))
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchSignal {
    Event,
    FallbackToPoll,
}

enum WatchBackend {
    Notify {
        _watcher: notify::RecommendedWatcher,
        rx: Receiver<WatchSignal>,
    },
    Polling,
}

/// Event-driven filesystem watcher with an 8 ms write-settle coalesce window and an automatic
/// 15 ms polling fallback when any watch root fails to register or the backend reports an error
/// or rescan condition (`Flag::Rescan` / `EventKind::Other`).
pub struct FileWatcher {
    backend: WatchBackend,
    fallback_polling: AtomicBool,
}

impl FileWatcher {
    /// Starts watching `recursive_roots` recursively and `non_recursive_roots` at top level.
    ///
    /// Callers should construct `FileWatcher` BEFORE capturing the initial baseline snapshot so
    /// edits arriving during startup are buffered and reconciled immediately. Falls back cleanly
    /// to [`FALLBACK_POLL_INTERVAL`] polling if the OS watcher cannot be initialized or if any
    /// existing root fails to register.
    pub fn from_roots(recursive_roots: &[PathBuf], non_recursive_roots: &[PathBuf]) -> Self {
        let recursive = dedup_watch_roots(recursive_roots);
        let non_recursive: Vec<PathBuf> = non_recursive_roots
            .iter()
            .filter(|dir| !recursive.iter().any(|r| dir.starts_with(r)))
            .cloned()
            .collect();

        if recursive.is_empty() && non_recursive.is_empty() {
            return Self::polling();
        }

        let mut all_roots = Vec::with_capacity(recursive.len() + non_recursive.len());
        all_roots.extend(recursive.iter().cloned());
        all_roots.extend(non_recursive.iter().cloned());

        let (tx, rx) = mpsc::channel::<WatchSignal>();
        let filter_roots = all_roots;
        let watcher_res =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                let Ok(event) = event else {
                    tx.send(WatchSignal::FallbackToPoll).ok();
                    return;
                };
                if event.need_rescan() || event.kind.is_other() {
                    tx.send(WatchSignal::FallbackToPoll).ok();
                    return;
                }
                if !event.kind.is_modify() && !event.kind.is_create() && !event.kind.is_remove() {
                    return;
                }
                if !event.paths.is_empty()
                    && event
                        .paths
                        .iter()
                        .all(|p| is_ignored_event_path(p, &filter_roots))
                {
                    return;
                }
                tx.send(WatchSignal::Event).ok();
            });

        let Ok(mut watcher) = watcher_res else {
            return Self::polling();
        };

        let mut watched_any = false;
        for dir in &recursive {
            if !dir.is_dir() {
                continue;
            }
            if watcher.watch(dir, RecursiveMode::Recursive).is_err() {
                // Partial watch failure: fall back to polling so no directory goes blind.
                return Self::polling();
            }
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
                _watcher: watcher,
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

    /// Returns `true` when backed by a healthy OS event watcher rather than the polling fallback.
    pub fn is_event_driven(&self) -> bool {
        matches!(self.backend, WatchBackend::Notify { .. })
            && !self.fallback_polling.load(Ordering::Acquire)
    }

    /// Waits up to `max_wait` for a filesystem event. When an event arrives, drains subsequent
    /// burst events until [`SETTLE_WINDOW`] of quiet elapses (capped at [`MAX_COALESCE`]).
    pub fn wait_for_change(&self, max_wait: Duration) -> WatchWait {
        if self.fallback_polling.load(Ordering::Acquire) {
            std::thread::sleep(max_wait.min(FALLBACK_POLL_INTERVAL));
            return WatchWait::Changed;
        }
        match &self.backend {
            WatchBackend::Notify { rx, .. } => match rx.recv_timeout(max_wait) {
                Ok(WatchSignal::FallbackToPoll) => {
                    self.fallback_polling.store(true, Ordering::Release);
                    WatchWait::Changed
                }
                Ok(WatchSignal::Event) => {
                    let burst_start = monotonic_now();
                    loop {
                        let remaining = MAX_COALESCE.saturating_sub(burst_start.elapsed());
                        if remaining.is_zero() {
                            break;
                        }
                        match rx.recv_timeout(SETTLE_WINDOW.min(remaining)) {
                            Ok(WatchSignal::Event) => continue,
                            Ok(WatchSignal::FallbackToPoll) => {
                                self.fallback_polling.store(true, Ordering::Release);
                                break;
                            }
                            Err(RecvTimeoutError::Timeout) => break,
                            Err(RecvTimeoutError::Disconnected) => {
                                self.fallback_polling.store(true, Ordering::Release);
                                break;
                            }
                        }
                    }
                    WatchWait::Changed
                }
                Err(RecvTimeoutError::Timeout) => WatchWait::Timeout,
                Err(RecvTimeoutError::Disconnected) => {
                    self.fallback_polling.store(true, Ordering::Release);
                    std::thread::sleep(max_wait.min(FALLBACK_POLL_INTERVAL));
                    WatchWait::Changed
                }
            },
            WatchBackend::Polling => {
                std::thread::sleep(max_wait.min(FALLBACK_POLL_INTERVAL));
                WatchWait::Changed
            }
        }
    }
}
#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
