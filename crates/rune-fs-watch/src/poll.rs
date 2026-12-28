//! Portable polling filesystem watcher backed by [`crate::WalkDir`].
//!
//! Used directly via [`PollWatcher`] / [`crate::Watcher::new_polling`] and as the default backend
//! on platforms without a native watcher (BSDs, Android, iOS, macOS with `follow_symlinks(true)`, and other targets).

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use crate::event::{Error, EventKind, RecursiveMode, Result, WatchEvent};
use crate::walk::WalkDir;
use crate::{EventCallback, monotonic_now, normalize_path};

/// Default scan interval used by [`crate::Watcher`] when running on the polling backend.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Minimum allowed polling interval to avoid busy-spinning when callers pass `Duration::ZERO`.
const MIN_POLL_INTERVAL: Duration = Duration::from_millis(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileFingerprint {
    len: u64,
    modified: Option<SystemTime>,
    is_dir: bool,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
}

impl FileFingerprint {
    fn from_meta(meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                len: meta.len(),
                modified: meta.modified().ok(),
                is_dir: meta.is_dir(),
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
                is_dir: meta.is_dir(),
            }
        }
    }
}

struct RootSnapshot {
    mode: RecursiveMode,
    generation: u64,
    entries: BTreeMap<PathBuf, FileFingerprint>,
    root_error_reported: bool,
}

struct SharedState {
    roots: BTreeMap<PathBuf, RootSnapshot>,
    next_generation: u64,
    stopping: bool,
}

struct ScanResult {
    entries: BTreeMap<PathBuf, FileFingerprint>,
    failed_prefixes: Vec<PathBuf>,
    root_error: bool,
}

struct Shared {
    state: Mutex<SharedState>,
    wake: Condvar,
}

/// Interval-based filesystem watcher scanning file metadata via [`WalkDir`].
///
/// Sleeps indefinitely on a condition variable when no roots are registered, and wakes and joins
/// its worker thread immediately on `Drop`.
pub struct PollWatcher {
    shared: Arc<Shared>,
    interval: Duration,
    follow_symlinks: bool,
    thread: Option<JoinHandle<()>>,
}

impl PollWatcher {
    /// Creates a polling watcher that scans registered roots every `interval` (clamped to at least
    /// 1 ms).
    pub fn new<F>(handler: F, interval: Duration) -> Result<Self>
    where
        F: FnMut(Result<WatchEvent>) + Send + 'static,
    {
        Self::new_inner(Box::new(handler), interval, false)
    }

    pub(crate) fn new_inner(
        callback: EventCallback,
        interval: Duration,
        follow_symlinks: bool,
    ) -> Result<Self> {
        let interval = interval.max(MIN_POLL_INTERVAL);
        let shared = Arc::new(Shared {
            state: Mutex::new(SharedState {
                roots: BTreeMap::new(),
                next_generation: 1,
                stopping: false,
            }),
            wake: Condvar::new(),
        });

        let worker_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("rune-fs-poll".into())
            .spawn(move || poll_loop(worker_shared, interval, follow_symlinks, callback))
            .map_err(Error::io)?;

        Ok(Self {
            shared,
            interval,
            follow_symlinks,
            thread: Some(thread),
        })
    }

    /// Returns the effective polling interval.
    #[inline]
    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// Captures an initial baseline for `path` and starts polling it with `mode`.
    pub fn watch(&mut self, path: &Path, mode: RecursiveMode) -> Result<()> {
        let key = normalize_path(path);
        fs::symlink_metadata(&key).map_err(Error::io)?;
        let scan = scan_root(&key, mode, self.follow_symlinks);
        self.insert_root(key, mode, scan)
    }

    /// Like [`Self::watch`], but `path` does not need to exist yet.
    ///
    /// While `path` is missing, its baseline is empty; once it appears, polling emits
    /// [`EventKind::Create`] for `path` and continues watching across removal and recreation.
    /// Returns an error if `path` is empty or has no existing ancestor directory.
    pub fn watch_when_present(&mut self, path: &Path, mode: RecursiveMode) -> Result<()> {
        let key = normalize_path(path);
        if key.as_os_str().is_empty() {
            return Err(Error::io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot watch an empty path",
            )));
        }
        let scan = match fs::symlink_metadata(&key) {
            Ok(_) => scan_root(&key, mode, self.follow_symlinks),
            Err(err) if crate::pending::is_missing_error(&err) => {
                crate::pending::find_nearest_existing_dir(&key)?;
                ScanResult {
                    entries: BTreeMap::new(),
                    failed_prefixes: Vec::new(),
                    root_error: false,
                }
            }
            Err(err) => return Err(Error::io(err)),
        };
        self.insert_root(key, mode, scan)
    }

    fn insert_root(&self, key: PathBuf, mode: RecursiveMode, scan: ScanResult) -> Result<()> {
        {
            let guard = self.shared.state.lock();
            let Ok(mut state) = guard else {
                return Err(Error::generic("poll watcher state poisoned"));
            };
            let generation = state.next_generation;
            state.next_generation = state.next_generation.wrapping_add(1);
            state.roots.insert(
                key,
                RootSnapshot {
                    mode,
                    generation,
                    entries: scan.entries,
                    root_error_reported: scan.root_error,
                },
            );
        }
        self.shared.wake.notify_all();
        Ok(())
    }

    /// Stops polling a previously registered `path`.
    pub fn unwatch(&mut self, path: &Path) -> Result<()> {
        let key = normalize_path(path);
        let removed = {
            let guard = self.shared.state.lock();
            let Ok(mut state) = guard else {
                return Err(Error::generic("poll watcher state poisoned"));
            };
            state.roots.remove(&key).is_some()
        };
        if removed {
            Ok(())
        } else {
            Err(Error::watch_not_found(path))
        }
    }
}

impl Drop for PollWatcher {
    fn drop(&mut self) {
        {
            let guard = self.shared.state.lock();
            if let Ok(mut state) = guard {
                state.stopping = true;
            }
        }
        self.shared.wake.notify_all();
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}

impl fmt::Debug for PollWatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PollWatcher")
            .field("interval", &self.interval)
            .finish_non_exhaustive()
    }
}

fn poll_loop(
    shared: Arc<Shared>,
    interval: Duration,
    follow_symlinks: bool,
    mut callback: EventCallback,
) {
    let mut events = Vec::new();
    let mut targets = Vec::new();

    loop {
        targets.clear();
        {
            let guard = shared.state.lock();
            let Ok(mut state) = guard else { return };

            while !state.stopping && state.roots.is_empty() {
                let waited = shared.wake.wait(state);
                let Ok(next) = waited else { return };
                state = next;
            }
            if state.stopping {
                return;
            }

            let deadline = monotonic_now().checked_add(interval);
            while !state.stopping {
                let Some(deadline) = deadline else {
                    let waited = shared.wake.wait(state);
                    let Ok(next) = waited else { return };
                    state = next;
                    if state.roots.is_empty() {
                        break;
                    }
                    continue;
                };
                let remaining = deadline.saturating_duration_since(monotonic_now());
                if remaining.is_zero() {
                    break;
                }
                let waited = shared.wake.wait_timeout(state, remaining);
                let Ok((next, timeout)) = waited else { return };
                state = next;
                if timeout.timed_out() || state.roots.is_empty() {
                    break;
                }
            }
            if state.stopping {
                return;
            }
            if state.roots.is_empty() {
                continue;
            }

            targets.extend(
                state
                    .roots
                    .iter()
                    .map(|(path, snap)| (path.clone(), snap.mode, snap.generation)),
            );
        }

        let scanned: Vec<(PathBuf, u64, ScanResult)> = targets
            .iter()
            .map(|(path, mode, generation)| {
                (
                    path.clone(),
                    *generation,
                    scan_root(path, *mode, follow_symlinks),
                )
            })
            .collect();

        {
            let guard = shared.state.lock();
            let Ok(mut state) = guard else { return };
            if state.stopping {
                return;
            }
            for (path, generation, scan) in scanned {
                if let Some(slot) = state.roots.get_mut(&path)
                    && slot.generation == generation
                {
                    if scan.root_error {
                        if !slot.root_error_reported {
                            slot.root_error_reported = true;
                            events.push(WatchEvent::rescan());
                        }
                        continue;
                    }
                    slot.root_error_reported = false;
                    let mut next_entries = scan.entries;
                    if !scan.failed_prefixes.is_empty() {
                        for (prev_path, prev_fp) in &slot.entries {
                            if !next_entries.contains_key(prev_path)
                                && is_under_any(prev_path, &scan.failed_prefixes)
                            {
                                next_entries.insert(prev_path.clone(), *prev_fp);
                            }
                        }
                    }
                    diff_snapshots(&slot.entries, &next_entries, &mut events);
                    slot.entries = next_entries;
                }
            }
        }

        for event in events.drain(..) {
            callback(Ok(event));
        }
    }
}

fn scan_root(root: &Path, mode: RecursiveMode, follow_symlinks: bool) -> ScanResult {
    let mut walker = WalkDir::new(root).follow_links(follow_symlinks);
    if mode == RecursiveMode::NonRecursive {
        walker = walker.max_depth(1);
    }
    let mut entries = BTreeMap::new();
    let mut failed_prefixes = Vec::new();
    let mut root_error = false;
    let mut iter = walker.into_iter();
    while let Some(item) = iter.next() {
        match item {
            Ok(entry) => {
                let is_root = entry.depth() == 0;
                match entry.metadata() {
                    Ok(meta) => {
                        entries.insert(entry.into_path(), FileFingerprint::from_meta(&meta));
                    }
                    Err(err) if err.kind() != io::ErrorKind::NotFound => {
                        if is_root {
                            root_error = true;
                        } else {
                            failed_prefixes.push(entry.into_path());
                        }
                    }
                    Err(_) => {}
                }
            }
            Err(err) => {
                let is_cycle = follow_symlinks
                    && err.kind() == io::ErrorKind::Other
                    && err.raw_os_error().is_none();
                if is_cycle {
                    continue;
                }
                let failed_path = iter.last_error_path().map(Path::to_path_buf);
                if crate::pending::is_missing_error(&err) {
                    if let Some(path) = failed_path {
                        entries.remove(&path);
                    }
                } else if failed_path.is_none() || failed_path.as_deref() == Some(root) {
                    root_error = true;
                } else if let Some(path) = failed_path {
                    failed_prefixes.push(path);
                }
            }
        }
    }
    ScanResult { entries, failed_prefixes, root_error }
}

fn is_under_any(path: &Path, prefixes: &[PathBuf]) -> bool {
    prefixes.iter().any(|prefix| path.starts_with(prefix))
}

fn diff_snapshots(
    prev: &BTreeMap<PathBuf, FileFingerprint>,
    next: &BTreeMap<PathBuf, FileFingerprint>,
    out: &mut Vec<WatchEvent>,
) {
    let mut left = prev.iter();
    let mut right = next.iter();
    let mut cur_left = left.next();
    let mut cur_right = right.next();

    loop {
        match (cur_left, cur_right) {
            (Some((lp, a)), Some((rp, b))) => match lp.cmp(rp) {
                Ordering::Less => {
                    out.push(WatchEvent::new(EventKind::Remove, vec![lp.clone()]));
                    cur_left = left.next();
                }
                Ordering::Greater => {
                    out.push(WatchEvent::new(EventKind::Create, vec![rp.clone()]));
                    cur_right = right.next();
                }
                Ordering::Equal => {
                    if !(a.is_dir && b.is_dir) && a != b {
                        out.push(WatchEvent::new(EventKind::Modify, vec![rp.clone()]));
                    }
                    cur_left = left.next();
                    cur_right = right.next();
                }
            },
            (Some((lp, _)), None) => {
                out.push(WatchEvent::new(EventKind::Remove, vec![lp.clone()]));
                cur_left = left.next();
            }
            (None, Some((rp, _))) => {
                out.push(WatchEvent::new(EventKind::Create, vec![rp.clone()]));
                cur_right = right.next();
            }
            (None, None) => break,
        }
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    struct Cleanup(PathBuf);

    impl Drop for Cleanup {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn scan_root_skips_symlink_cycle_sentinel() {
        let root = std::env::temp_dir()
            .join(format!("rune-fs-watch-poll-cycle-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let _cleanup = Cleanup(root.clone());

        let sub = root.join("sub");
        let file = sub.join("file.txt");
        let cycle = sub.join("loop");
        fs::create_dir_all(&sub).expect("mkdir sub");
        fs::write(&file, "v1").expect("write file");
        symlink(&root, &cycle).expect("create symlink loop");

        let scan = scan_root(&root, RecursiveMode::Recursive, true);
        assert!(!scan.root_error, "symlink cycle must not mark root_error");
        assert!(
            scan.failed_prefixes.is_empty(),
            "symlink cycle must not record failed_prefixes: {:?}",
            scan.failed_prefixes
        );
        assert!(scan.entries.contains_key(&file));
        assert!(scan.entries.contains_key(&cycle));

        // Repeated scans with the cycle present, and after removing it, still diff cleanly.
        fs::write(&file, "version-two").expect("modify file");
        let with_cycle = scan_root(&root, RecursiveMode::Recursive, true);
        assert!(!with_cycle.root_error);
        assert!(with_cycle.failed_prefixes.is_empty());

        fs::remove_file(&cycle).expect("remove symlink loop");
        let after_remove = scan_root(&root, RecursiveMode::Recursive, true);
        assert!(!after_remove.root_error);
        assert!(after_remove.failed_prefixes.is_empty());

        let mut events = Vec::new();
        diff_snapshots(&scan.entries, &after_remove.entries, &mut events);
        assert!(
            events.iter().any(|ev| {
                ev.kind == EventKind::Modify && ev.paths.len() == 1 && ev.paths[0] == file
            }),
            "expected Modify for {file:?}, got {events:?}"
        );
        assert!(
            events.iter().any(|ev| {
                ev.kind == EventKind::Remove && ev.paths.len() == 1 && ev.paths[0] == cycle
            }),
            "expected Remove for {cycle:?}, got {events:?}"
        );
    }
}
