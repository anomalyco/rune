//! Event-driven OS file watcher with non-recursive project roots, dynamic directory watch
//! reconciliation, one-shot `need_rescan()` recovery, and clean polling fallback teardown.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use rune_fs_watch::RecursiveMode;

use super::{is_ignored_file, is_skip_dir_name};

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
    rune_core::sort::sort_by_u64_key_stable(&mut unique, |p| p.components().count() as u64);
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
    rune_core::sort::small_sort_unstable_by(&mut children, |a, b| a < b);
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
pub(super) enum WatchSignal {
    Paths(Vec<PathBuf>),
    Rescan,
    FallbackToPoll,
}

struct NotifyState {
    watcher: Option<rune_fs_watch::RecommendedWatcher>,
    watched_recursive: Vec<PathBuf>,
    watched_non_recursive: Vec<PathBuf>,
    /// Original arguments passed to [`FileWatcher::from_roots`] so `reconcile_watches` can
    /// recompute active recursive child watches after `need_rescan()` or directory recreation.
    initial_recursive: Vec<PathBuf>,
    initial_non_recursive: Vec<PathBuf>,
    /// Non-recursive parent roots whose direct non-skipped child directories should be watched
    /// recursively (package/project roots, excluding pure workspace top-file parents).
    expandable_parents: Vec<PathBuf>,
}

enum WatchBackend {
    Notify {
        state: Mutex<NotifyState>,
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
/// and one-shot `need_rescan()` recovery with automatic watch reconciliation.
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

        let expandable_parents =
            compute_expandable_parents(recursive_roots, &recursive, &non_recursive);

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
            rune_fs_watch::recommended_watcher(move |event: rune_fs_watch::Result<rune_fs_watch::Event>| {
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
        let mut watched_non_recursive = Vec::with_capacity(non_recursive.len());
        for dir in &non_recursive {
            if !dir.is_dir() {
                continue;
            }
            if watcher.watch(dir, RecursiveMode::NonRecursive).is_err() {
                return Self::polling();
            }
            watched_non_recursive.push(dir.clone());
            watched_any = true;
        }

        if !watched_any {
            return Self::polling();
        }
        Self {
            backend: WatchBackend::Notify {
                state: Mutex::new(NotifyState {
                    watcher: Some(watcher),
                    watched_recursive,
                    watched_non_recursive,
                    initial_recursive: recursive_roots.to_vec(),
                    initial_non_recursive: non_recursive_roots.to_vec(),
                    expandable_parents,
                }),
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
    pub(super) fn from_test_channel(rx: Receiver<WatchSignal>) -> Self {
        Self {
            backend: WatchBackend::TestChannel { rx },
            fallback_polling: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    pub(super) fn registered_roots(&self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        match &self.backend {
            WatchBackend::Notify { state, .. } => state
                .lock()
                .map(|g| (g.watched_recursive.clone(), g.watched_non_recursive.clone()))
                .unwrap_or_default(),
            WatchBackend::TestChannel { .. } | WatchBackend::Polling => (Vec::new(), Vec::new()),
        }
    }

    #[cfg(test)]
    pub(super) fn has_live_watcher(&self) -> bool {
        match &self.backend {
            WatchBackend::Notify { state, .. } => {
                state.lock().map(|g| g.watcher.is_some()).unwrap_or(false)
            }
            WatchBackend::TestChannel { .. } | WatchBackend::Polling => false,
        }
    }

    #[cfg(test)]
    pub(super) fn force_reconcile_for_test(&self) {
        self.reconcile_watches();
    }

    #[cfg(test)]
    pub(super) fn force_polling_fallback_for_test(&self) {
        self.enter_polling_fallback();
    }

    /// Returns `true` when backed by a healthy native OS event watcher (`inotify` on Linux or
    /// `ReadDirectoryChangesW` on Windows) rather than polling (including macOS, where
    /// `rune-fs-watch` currently uses its 200 ms poll watcher).
    pub fn is_event_driven(&self) -> bool {
        if self.fallback_polling.load(Ordering::Acquire) {
            return false;
        }
        match &self.backend {
            WatchBackend::Notify { state, .. } => state.lock().ok().is_some_and(|g| {
                g.watcher
                    .as_ref()
                    .is_some_and(rune_fs_watch::Watcher::is_event_driven)
            }),
            #[cfg(test)]
            WatchBackend::TestChannel { .. } => true,
            WatchBackend::Polling => false,
        }
    }

    /// Permanently transitions to polling fallback and drops the live `rune-fs-watch` backend handle so
    /// its background thread stops pushing events into the channel.
    fn enter_polling_fallback(&self) {
        self.fallback_polling.store(true, Ordering::Release);
        if let WatchBackend::Notify { state, .. } = &self.backend {
            let guard = state.lock();
            if let Ok(mut guard) = guard {
                guard.watcher = None;
                guard.watched_recursive.clear();
                guard.watched_non_recursive.clear();
            }
        }
    }

    /// Removes missing/deleted directories from `watched_recursive` and returns `true` if `path`
    /// matched a previously watched recursive directory (signaling a structural rescan).
    fn prune_missing_watched_dir(&self, path: &Path) -> bool {
        let WatchBackend::Notify { state, .. } = &self.backend else {
            return false;
        };
        let guard = state.lock();
        let Ok(mut guard) = guard else {
            return false;
        };
        let mut removed_target = false;
        let mut stale: Vec<PathBuf> = Vec::new();
        guard.watched_recursive.retain(|w| {
            let is_target = w.as_path() == path || w.starts_with(path);
            if is_target {
                removed_target = true;
            }
            if is_target || !w.is_dir() {
                stale.push(w.clone());
                false
            } else {
                true
            }
        });
        if let Some(watcher) = guard.watcher.as_mut() {
            for old in stale {
                watcher.unwatch(&old).ok();
            }
        }
        removed_target
    }

    /// Registers (or re-registers after delete+recreate) a recursive watch on a direct child
    /// directory of any expandable non-recursive parent root.
    fn ensure_watch_child_dir(&self, path: &Path) {
        let WatchBackend::Notify { state, .. } = &self.backend else {
            return;
        };
        if path.file_name().is_some_and(is_skip_dir_name) {
            return;
        }
        if !fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir()) {
            return;
        }
        let guard = state.lock();
        let Ok(mut guard) = guard else {
            return;
        };
        let is_direct_child = path.parent().is_some_and(|parent| {
            guard
                .expandable_parents
                .iter()
                .any(|nr| nr.as_path() == parent)
        });
        if !is_direct_child {
            return;
        }
        let Some(watcher) = guard.watcher.as_mut() else {
            return;
        };
        // Unconditionally unwatch + re-watch so a directory deleted and recreated with the same
        // path (new inode on Linux inotify) never stays bound to a dead watch descriptor.
        watcher.unwatch(path).ok();
        if watcher.watch(path, RecursiveMode::Recursive).is_ok() {
            if !guard.watched_recursive.iter().any(|w| w.as_path() == path) {
                guard.watched_recursive.push(path.to_path_buf());
            }
        } else if path.is_dir() {
            drop(guard);
            self.enter_polling_fallback();
        }
    }

    /// Reconciles live recursive and non-recursive watch registrations against the current
    /// filesystem tree so directories created or recreated during a `need_rescan()` overflow are
    /// always watched and removed directories are pruned.
    fn reconcile_watches(&self) {
        if self.fallback_polling.load(Ordering::Acquire) {
            return;
        }
        let WatchBackend::Notify { state, .. } = &self.backend else {
            return;
        };
        let guard = state.lock();
        let Ok(mut guard) = guard else {
            return;
        };
        if guard.watcher.is_none() {
            return;
        }

        let (mut desired_rec, desired_non_rec) =
            plan_watch_roots(&guard.initial_recursive, &guard.initial_non_recursive);
        for parent in &guard.expandable_parents {
            if parent.is_dir() {
                collect_watchable_child_dirs(parent, &mut desired_rec);
            }
        }
        let desired_rec = dedup_watch_roots(&desired_rec);

        let mut next_rec = Vec::with_capacity(desired_rec.len());
        let mut next_non_rec = Vec::with_capacity(desired_non_rec.len());
        let mut failed = false;

        let inner = &mut *guard;
        if let Some(watcher) = inner.watcher.as_mut() {
            for old in &inner.watched_recursive {
                if !old.is_dir() || !desired_rec.contains(old) {
                    watcher.unwatch(old).ok();
                }
            }
            for dir in &desired_rec {
                if !dir.is_dir() {
                    continue;
                }
                // Re-register to rebind any directory that was recreated with a new inode.
                watcher.unwatch(dir).ok();
                if watcher.watch(dir, RecursiveMode::Recursive).is_ok() {
                    next_rec.push(dir.clone());
                } else if dir.is_dir() {
                    failed = true;
                    break;
                }
            }
            if !failed {
                for dir in &desired_non_rec {
                    if !dir.is_dir() {
                        continue;
                    }
                    if !inner.watched_non_recursive.contains(dir)
                        && watcher.watch(dir, RecursiveMode::NonRecursive).is_err()
                        && dir.is_dir()
                    {
                        failed = true;
                        break;
                    }
                    next_non_rec.push(dir.clone());
                }
            }
        }

        if failed {
            drop(guard);
            self.enter_polling_fallback();
        } else {
            guard.watched_recursive = next_rec;
            guard.watched_non_recursive = next_non_rec;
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
        let mut rescan_signal = false;
        match rx.recv_timeout(max_wait) {
            Ok(WatchSignal::Paths(initial)) => paths.extend(initial),
            Ok(WatchSignal::Rescan) => {
                needs_rescan = true;
                rescan_signal = true;
            }
            Ok(WatchSignal::FallbackToPoll) => {
                self.enter_polling_fallback();
                return WatchEvent::FullRescan;
            }
            Err(RecvTimeoutError::Timeout) => return WatchEvent::Timeout,
            Err(RecvTimeoutError::Disconnected) => {
                self.enter_polling_fallback();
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
                Ok(WatchSignal::Rescan) => {
                    needs_rescan = true;
                    rescan_signal = true;
                }
                Ok(WatchSignal::FallbackToPoll) => {
                    self.enter_polling_fallback();
                    needs_rescan = true;
                    break;
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    self.enter_polling_fallback();
                    needs_rescan = true;
                    break;
                }
            }
        }

        let mut deduped: Vec<PathBuf> = Vec::with_capacity(paths.len());
        for path in paths {
            if !deduped.contains(&path) {
                if path.is_dir() {
                    self.ensure_watch_child_dir(&path);
                    needs_rescan = true;
                } else if !path.exists() && self.prune_missing_watched_dir(&path) {
                    needs_rescan = true;
                }
                deduped.push(path);
            }
        }

        if rescan_signal {
            self.reconcile_watches();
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

fn compute_expandable_parents(
    initial_recursive: &[PathBuf],
    planned_recursive: &[PathBuf],
    planned_non_recursive: &[PathBuf],
) -> Vec<PathBuf> {
    let mut parents = Vec::new();
    for nr in planned_non_recursive {
        let was_split_root = initial_recursive.iter().any(|r| r == nr);
        let owns_child = planned_recursive
            .iter()
            .any(|c| c.parent() == Some(nr.as_path()));
        let standalone_empty = planned_recursive.is_empty() && planned_non_recursive.len() == 1;
        if (was_split_root || owns_child || standalone_empty) && !parents.contains(nr) {
            parents.push(nr.clone());
        }
    }
    parents
}
