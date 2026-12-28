//! Deferred watch coordinator backing [`crate::Watcher::watch_when_present`].
//!
//! While a deferred target is missing, the coordinator watches its nearest existing ancestor
//! directory non-recursively, walks the anchor downward as intermediate directories appear (with a
//! post-arm re-check to close the create-before-arm race), filters out unrelated sibling events,
//! registers the real watch before emitting a single [`EventKind::Create`] event for the target,
//! and re-attaches if the target is later removed or renamed away and recreated.
//!
//! Plain [`crate::Watcher::watch`] callers never spawn the reconciler thread and bypass all event
//! filtering via an atomic fast-path flag.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, TryLockError};
use std::thread::{self, JoinHandle};

use crate::dispatch::{CallbackDispatcher, lock_unpoisoned};
use crate::event::{Error, EventKind, RecursiveMode, Result, WatchEvent};
use crate::{Backend, EventCallback, normalize_path};

/// Upper bound on ancestor-walk retries during a single `attach_target` call when directories are
/// created or deleted concurrently with watch registration.
const MAX_ATTACH_STEPS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeferredPhase {
    /// Target is missing; `anchor` holds its nearest existing ancestor directory.
    Pending,
    /// Target exists and has a real backend watch installed.
    Active { is_dir: bool },
}

#[derive(Debug, Clone)]
struct DeferredEntry {
    mode: RecursiveMode,
    phase: DeferredPhase,
    /// Nearest existing ancestor when `Pending`, or the parent directory on Windows when `Active`
    /// for a directory (since `ReadDirectoryChangesW` does not report renaming the watched
    /// directory itself).
    anchor: Option<PathBuf>,
    dirty: bool,
    force_reattach: bool,
}

#[derive(Default)]
struct WatchState {
    explicit: HashMap<PathBuf, RecursiveMode>,
    deferred: HashMap<PathBuf, DeferredEntry>,
    installed: HashMap<PathBuf, RecursiveMode>,
}

impl WatchState {
    fn desired_watches(&self) -> HashMap<PathBuf, RecursiveMode> {
        let mut desired = HashMap::with_capacity(self.explicit.len() + self.deferred.len() * 2);
        for (path, &mode) in &self.explicit {
            insert_merged(&mut desired, path, mode);
        }
        for (path, entry) in &self.deferred {
            if matches!(entry.phase, DeferredPhase::Active { .. }) {
                insert_merged(&mut desired, path, entry.mode);
            }
            if let Some(anchor) = &entry.anchor {
                insert_merged(&mut desired, anchor, RecursiveMode::NonRecursive);
            }
        }
        desired
    }

    fn has_any_active_watch(&self) -> bool {
        !self.explicit.is_empty()
            || self
                .deferred
                .values()
                .any(|entry| matches!(entry.phase, DeferredPhase::Active { .. }))
    }

    fn is_visible(&self, path: &Path) -> bool {
        for (root, &mode) in &self.explicit {
            if covers(root, mode, path) {
                return true;
            }
        }
        for (target, entry) in &self.deferred {
            if matches!(entry.phase, DeferredPhase::Active { .. })
                && covers(target, entry.mode, path)
            {
                return true;
            }
        }
        false
    }
}

#[derive(Default)]
struct WakeState {
    dirty: bool,
    stopping: bool,
}

/// Shared state between [`crate::Watcher`], the backend callback wrapper, and the lazy reconciler
/// thread.
///
/// Lock order (strictly acyclic): `backend` -> `state` / `wake` / `dispatcher`. The backend event
/// callback never locks `backend`, and neither `state` nor `wake` nor `dispatcher` is ever held
/// across a `Backend` call or user callback.
pub(crate) struct CoordinatorShared {
    has_deferred: AtomicBool,
    pub(crate) backend: Mutex<Option<Backend>>,
    state: Mutex<WatchState>,
    wake: Mutex<WakeState>,
    wake_cv: Condvar,
    pub(crate) dispatcher: CallbackDispatcher,
}

impl CoordinatorShared {
    pub(crate) fn new(handler: EventCallback) -> Self {
        Self {
            has_deferred: AtomicBool::new(false),
            backend: Mutex::new(None),
            state: Mutex::new(WatchState::default()),
            wake: Mutex::new(WakeState::default()),
            wake_cv: Condvar::new(),
            dispatcher: CallbackDispatcher::new(handler),
        }
    }

    pub(crate) fn set_backend(&self, backend: Backend) {
        *lock_unpoisoned(&self.backend) = Some(backend);
    }

    pub(crate) fn on_backend_event(&self, item: Result<WatchEvent>) {
        if !self.has_deferred.load(Ordering::Acquire) {
            self.dispatcher.emit(item);
            return;
        }
        let Ok(mut event) = item else {
            self.dispatcher.emit(item);
            return;
        };

        let (deliver, should_wake) = {
            let mut st = lock_unpoisoned(&self.state);
            if st.deferred.is_empty() && st.installed.len() == st.explicit.len() {
                (true, false)
            } else if event.need_rescan() {
                for entry in st.deferred.values_mut() {
                    entry.dirty = true;
                }
                (st.has_any_active_watch(), true)
            } else {
                let mut wake = false;
                let is_remove_or_rename =
                    matches!(event.kind, EventKind::Remove | EventKind::Rename);
                let is_create = event.kind == EventKind::Create;
                for raw in &event.paths {
                    let norm = normalize_path(raw);
                    for (target, entry) in &mut st.deferred {
                        match entry.phase {
                            DeferredPhase::Pending => {
                                let touches_chain = path_starts_with(target, &norm)
                                    || path_starts_with(&norm, target)
                                    || entry
                                        .anchor
                                        .as_deref()
                                        .is_some_and(|a| path_starts_with(a, &norm));
                                if touches_chain {
                                    entry.dirty = true;
                                    wake = true;
                                }
                            }
                            DeferredPhase::Active { .. } => {
                                if is_remove_or_rename
                                    && (path_eq(&norm, target) || path_starts_with(target, &norm))
                                {
                                    entry.dirty = true;
                                    entry.force_reattach = true;
                                    wake = true;
                                } else if is_create && path_eq(&norm, target) {
                                    entry.dirty = true;
                                    wake = true;
                                }
                            }
                        }
                    }
                }
                event.paths.retain(|raw| st.is_visible(&normalize_path(raw)));
                (!event.paths.is_empty(), wake)
            }
        };

        if should_wake {
            self.notify_reconciler();
        }
        if deliver {
            self.dispatcher.emit(Ok(event));
        }
    }

    fn notify_reconciler(&self) {
        let mut wake = lock_unpoisoned(&self.wake);
        if !wake.stopping && !wake.dirty {
            wake.dirty = true;
            self.wake_cv.notify_one();
        }
    }

    fn is_stopping(&self) -> bool {
        lock_unpoisoned(&self.wake).stopping
    }

    fn refresh_has_deferred(&self, st: &WatchState) {
        self.has_deferred
            .store(!st.deferred.is_empty(), Ordering::Release);
    }

    pub(crate) fn watch(&self, path: &Path, mode: RecursiveMode) -> Result<()> {
        let key = normalize_path(path);
        let mut backend_guard = lock_unpoisoned(&self.backend);
        let Some(backend) = backend_guard.as_mut() else {
            return Err(Error::generic("watcher stopped"));
        };
        backend.watch(&key, mode)?;
        let had_deferred = {
            let mut st = lock_unpoisoned(&self.state);
            let removed = st.deferred.remove(&key).is_some();
            st.explicit.insert(key.clone(), mode);
            st.installed.insert(key, mode);
            removed
        };
        if had_deferred {
            sync_installed(backend, &self.state);
            let st = lock_unpoisoned(&self.state);
            self.refresh_has_deferred(&st);
        }
        Ok(())
    }

    pub(crate) fn watch_when_present(
        self: &Arc<Self>,
        reconciler: &mut Option<JoinHandle<()>>,
        path: &Path,
        mode: RecursiveMode,
    ) -> Result<()> {
        let key = normalize_path(path);
        if key.as_os_str().is_empty() {
            return Err(Error::io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot watch an empty path",
            )));
        }

        if reconciler.is_none() {
            let worker_shared = Arc::clone(self);
            let handle = thread::Builder::new()
                .name("rune-fs-pending".into())
                .spawn(move || reconcile_loop(worker_shared))
                .map_err(Error::io)?;
            *reconciler = Some(handle);
        }

        let mut backend_guard = lock_unpoisoned(&self.backend);
        let Some(backend) = backend_guard.as_mut() else {
            return Err(Error::generic("watcher stopped"));
        };

        // Install the deferred record and flip `has_deferred` before arming any ancestor watch so
        // sibling events arriving immediately after arming are filtered out.
        let (prev_explicit, prev_deferred) = {
            let mut st = lock_unpoisoned(&self.state);
            let prev_explicit = st.explicit.remove(&key);
            let prev_deferred = st.deferred.insert(
                key.clone(),
                DeferredEntry {
                    mode,
                    phase: DeferredPhase::Pending,
                    anchor: None,
                    dirty: false,
                    force_reattach: false,
                },
            );
            self.has_deferred.store(true, Ordering::Release);
            (prev_explicit, prev_deferred)
        };

        let prev_phase = prev_deferred
            .as_ref()
            .map_or(DeferredPhase::Pending, |entry| entry.phase);
        if let Err(err) =
            attach_target(backend, &self.state, &key, mode, prev_phase, false, true)
        {
            {
                let mut st = lock_unpoisoned(&self.state);
                st.deferred.remove(&key);
                if let Some(prev) = prev_deferred {
                    st.deferred.insert(key.clone(), prev);
                }
                if let Some(prev_mode) = prev_explicit {
                    st.explicit.insert(key, prev_mode);
                }
                self.refresh_has_deferred(&st);
            }
            sync_installed(backend, &self.state);
            return Err(err);
        }

        sync_installed(backend, &self.state);
        Ok(())
    }

    pub(crate) fn unwatch(&self, path: &Path) -> Result<()> {
        let key = normalize_path(path);
        let mut backend_guard = lock_unpoisoned(&self.backend);
        let Some(backend) = backend_guard.as_mut() else {
            return Err(Error::generic("watcher stopped"));
        };

        let (removed_any, still_has_deferred) = {
            let mut st = lock_unpoisoned(&self.state);
            let was_explicit = st.explicit.remove(&key).is_some();
            let was_deferred = st.deferred.remove(&key).is_some();
            (was_explicit || was_deferred, !st.deferred.is_empty())
        };
        if !removed_any {
            return Err(Error::watch_not_found(path));
        }

        if !still_has_deferred {
            // Fast path when no deferred watches remain: remove `key` and any leftover anchor
            // before clearing `has_deferred` so in-flight anchor events stay filtered during
            // teardown.
            sync_installed(backend, &self.state);
            let st = lock_unpoisoned(&self.state);
            self.refresh_has_deferred(&st);
        } else {
            sync_installed(backend, &self.state);
        }
        Ok(())
    }

    pub(crate) fn shutdown(&self, reconciler: &mut Option<JoinHandle<()>>) {
        self.dispatcher.mark_dropped();
        let in_cb = self.dispatcher.is_current_thread_in_callback();
        {
            let mut wake = lock_unpoisoned(&self.wake);
            wake.stopping = true;
            self.wake_cv.notify_all();
        }
        if let Some(handle) = reconciler.take()
            && !in_cb
            && handle.thread().id() != thread::current().id()
        {
            handle.join().ok();
        }

        if !in_cb {
            let backend = lock_unpoisoned(&self.backend).take();
            drop(backend);
            return;
        }

        // Reentrant drop from inside the user callback: avoid blocking on `backend` if the
        // reconciler currently holds it while waiting on our backend thread/queue. The reconciler
        // always takes and drops `backend` upon observing `stopping == true`.
        let backend = match self.backend.try_lock() {
            Ok(mut guard) => guard.take(),
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner().take(),
            Err(TryLockError::WouldBlock) => None,
        };
        drop(backend);
    }
}

fn reconcile_loop(shared: Arc<CoordinatorShared>) {
    let mut to_emit: Vec<Result<WatchEvent>> = Vec::new();
    loop {
        {
            let mut wake = lock_unpoisoned(&shared.wake);
            while !wake.dirty && !wake.stopping {
                wake = shared
                    .wake_cv
                    .wait(wake)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            if wake.stopping {
                break;
            }
            wake.dirty = false;
        }

        let mut drop_on_exit = None;
        {
            let mut backend_guard = lock_unpoisoned(&shared.backend);
            if shared.is_stopping() {
                drop_on_exit = backend_guard.take();
            } else if let Some(backend) = backend_guard.as_mut() {
                let dirty_targets: Vec<(PathBuf, RecursiveMode, DeferredPhase, bool)> = {
                    let mut st = lock_unpoisoned(&shared.state);
                    let mut out = Vec::new();
                    for (target, entry) in &mut st.deferred {
                        if entry.dirty {
                            entry.dirty = false;
                            let reattach = std::mem::replace(&mut entry.force_reattach, false);
                            out.push((target.clone(), entry.mode, entry.phase, reattach));
                        }
                    }
                    out
                };

                for (target, mode, prev_phase, force_reattach) in dirty_targets {
                    if shared.is_stopping() {
                        break;
                    }
                    match attach_target(
                        backend,
                        &shared.state,
                        &target,
                        mode,
                        prev_phase,
                        force_reattach,
                        false,
                    ) {
                        Ok(true) => {
                            to_emit.push(Ok(WatchEvent::new(EventKind::Create, vec![target])));
                        }
                        Ok(false) => {}
                        Err(err) => to_emit.push(Err(err)),
                    }
                }

                if shared.is_stopping() {
                    drop_on_exit = backend_guard.take();
                } else {
                    sync_installed(backend, &shared.state);
                    if shared.is_stopping() {
                        drop_on_exit = backend_guard.take();
                    }
                }
            } else {
                break;
            }
        }

        if let Some(backend) = drop_on_exit {
            drop(backend);
            return;
        }

        for item in to_emit.drain(..) {
            shared.dispatcher.emit(item);
        }
    }

    let backend = lock_unpoisoned(&shared.backend).take();
    drop(backend);
}

/// Attaches `target` (if it exists) or its nearest existing ancestor directory (if missing).
///
/// Returns `Ok(true)` when a non-initial call promoted or re-attached `target` and the caller
/// should emit a synthetic [`EventKind::Create`] event for `target` (after the real watch is
/// already registered).
fn attach_target(
    backend: &mut Backend,
    state: &Mutex<WatchState>,
    target: &Path,
    mode: RecursiveMode,
    prev_phase: DeferredPhase,
    mut force_reattach: bool,
    initial: bool,
) -> Result<bool> {
    let was_pending = matches!(prev_phase, DeferredPhase::Pending);
    let mut did_reattach = false;

    for _ in 0..MAX_ATTACH_STEPS {
        match fs::metadata(target) {
            Ok(meta) => {
                let is_dir = meta.is_dir();
                let kind_changed = matches!(
                    prev_phase,
                    DeferredPhase::Active { is_dir: prev_dir } if prev_dir != is_dir
                );
                if force_reattach || kind_changed {
                    let was_installed = lock_unpoisoned(state).installed.remove(target).is_some();
                    if was_installed {
                        backend.unwatch(target).ok();
                    }
                    // Clear any duplicate `force_reattach` flagged by the just-stopped watch before
                    // arming the replacement watch.
                    {
                        let mut st = lock_unpoisoned(state);
                        if let Some(entry) = st.deferred.get_mut(target) {
                            entry.force_reattach = false;
                        }
                    }
                    force_reattach = false;
                    did_reattach = true;
                }

                let current_mode = lock_unpoisoned(state).installed.get(target).copied();
                let needs_watch = match current_mode {
                    None => true,
                    Some(cur) => cur != mode && (mode == RecursiveMode::Recursive || initial),
                };
                if needs_watch {
                    match backend.watch(target, mode) {
                        Ok(()) => {
                            lock_unpoisoned(state)
                                .installed
                                .insert(target.to_path_buf(), mode);
                        }
                        Err(err) if is_missing_watch_error(&err) => continue,
                        Err(err) => return Err(err),
                    }
                }

                let anchor = active_anchor(target, is_dir);
                {
                    let mut st = lock_unpoisoned(state);
                    if let Some(entry) = st.deferred.get_mut(target) {
                        entry.phase = DeferredPhase::Active { is_dir };
                        entry.anchor = anchor;
                    }
                }
                return Ok(!initial && (was_pending || did_reattach));
            }
            Err(err) if is_missing_error(&err) => {
                let was_installed = lock_unpoisoned(state).installed.remove(target).is_some();
                if was_installed {
                    backend.unwatch(target).ok();
                }
                force_reattach = false;

                let anchor = find_nearest_existing_dir(target)?;
                let already_installed = lock_unpoisoned(state).installed.contains_key(&anchor);
                if !already_installed {
                    match backend.watch(&anchor, RecursiveMode::NonRecursive) {
                        Ok(()) => {
                            lock_unpoisoned(state)
                                .installed
                                .insert(anchor.clone(), RecursiveMode::NonRecursive);
                        }
                        Err(err) if is_missing_watch_error(&err) => continue,
                        Err(err) => return Err(err),
                    }
                    // Re-check after arming so a target or deeper ancestor created between the
                    // `metadata` probe and `backend.watch` is never missed.
                    if fs::metadata(target).is_ok()
                        || find_nearest_existing_dir(target).ok().as_deref()
                            != Some(anchor.as_path())
                    {
                        continue;
                    }
                }

                {
                    let mut st = lock_unpoisoned(state);
                    if let Some(entry) = st.deferred.get_mut(target) {
                        entry.phase = DeferredPhase::Pending;
                        entry.anchor = Some(anchor);
                        entry.force_reattach = false;
                    }
                }
                return Ok(false);
            }
            Err(err) => return Err(Error::io(err)),
        }
    }

    Err(Error::generic(format!(
        "filesystem changed continuously while attaching watch for {}",
        target.display()
    )))
}

/// Reconciles `backend` with `WatchState::desired_watches`, adding missing anchors, adjusting
/// changed modes, and removing watches no longer required by any explicit or deferred entry.
fn sync_installed(backend: &mut Backend, state: &Mutex<WatchState>) {
    let (to_upsert, to_remove) = {
        let st = lock_unpoisoned(state);
        let desired = st.desired_watches();
        let mut upsert = Vec::new();
        for (path, &mode) in &desired {
            if st.installed.get(path).copied() != Some(mode) {
                upsert.push((path.clone(), mode));
            }
        }
        let mut remove = Vec::new();
        for path in st.installed.keys() {
            if !desired.contains_key(path) {
                remove.push(path.clone());
            }
        }
        (upsert, remove)
    };

    for (path, mode) in to_upsert {
        if backend.watch(&path, mode).is_ok() {
            lock_unpoisoned(state).installed.insert(path, mode);
        }
    }
    for path in to_remove {
        backend.unwatch(&path).ok();
        lock_unpoisoned(state).installed.remove(&path);
    }
}

#[inline]
fn insert_merged(map: &mut HashMap<PathBuf, RecursiveMode>, path: &Path, mode: RecursiveMode) {
    if let Some(existing) = map.get_mut(path) {
        if mode == RecursiveMode::Recursive {
            *existing = RecursiveMode::Recursive;
        }
    } else {
        map.insert(path.to_path_buf(), mode);
    }
}

fn active_anchor(target: &Path, is_dir: bool) -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        if !is_dir {
            return None;
        }
        let parent = parent_dir(target)?;
        if path_eq(&parent, target) {
            None
        } else {
            Some(parent)
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (target, is_dir);
        None
    }
}

#[inline]
pub(crate) fn is_missing_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

#[inline]
fn is_missing_watch_error(err: &Error) -> bool {
    err.io_error().is_some_and(is_missing_error)
}

fn parent_dir(path: &Path) -> Option<PathBuf> {
    let parent = path.parent()?;
    if parent.as_os_str().is_empty() {
        Some(PathBuf::from("."))
    } else {
        Some(normalize_path(parent))
    }
}

/// Walks upward from `target` (excluding `target` itself) and returns the nearest existing
/// ancestor directory.
pub(crate) fn find_nearest_existing_dir(target: &Path) -> Result<PathBuf> {
    if target.as_os_str().is_empty() {
        return Err(Error::io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot watch an empty path",
        )));
    }
    let mut cur = target.to_path_buf();
    while let Some(parent) = parent_dir(&cur) {
        if parent == cur {
            break;
        }
        match fs::metadata(&parent) {
            Ok(meta) if meta.is_dir() => return Ok(parent),
            Ok(_) => {
                // An intermediate component is currently a non-directory; keep walking up so
                // replacing it with a directory is observed.
            }
            Err(err) if is_missing_error(&err) => {}
            Err(err) => return Err(Error::io(err)),
        }
        cur = parent;
    }
    Err(Error::io(io::Error::new(
        io::ErrorKind::NotFound,
        format!("no existing ancestor directory for {}", target.display()),
    )))
}

fn covers(root: &Path, mode: RecursiveMode, path: &Path) -> bool {
    if path_eq(path, root) {
        return true;
    }
    match mode {
        RecursiveMode::Recursive => path_starts_with(path, root),
        RecursiveMode::NonRecursive => {
            parent_dir(path).is_some_and(|parent| path_eq(&parent, root))
        }
    }
}

fn path_eq(a: &Path, b: &Path) -> bool {
    #[cfg(target_os = "windows")]
    {
        let mut ca = a.components();
        let mut cb = b.components();
        loop {
            match (ca.next(), cb.next()) {
                (Some(x), Some(y)) => {
                    if !x.as_os_str().eq_ignore_ascii_case(y.as_os_str()) {
                        return false;
                    }
                }
                (None, None) => return true,
                _ => return false,
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        a == b
    }
}

fn path_starts_with(path: &Path, prefix: &Path) -> bool {
    if prefix == Path::new(".") {
        return path.is_relative()
            && !matches!(
                path.components().next(),
                Some(Component::ParentDir | Component::Prefix(_) | Component::RootDir)
            );
    }
    #[cfg(target_os = "windows")]
    {
        let mut cp = path.components();
        for pref in prefix.components() {
            let Some(cur) = cp.next() else {
                return false;
            };
            if !cur.as_os_str().eq_ignore_ascii_case(pref.as_os_str()) {
                return false;
            }
        }
        true
    }
    #[cfg(not(target_os = "windows"))]
    {
        path.starts_with(prefix)
    }
}
