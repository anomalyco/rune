//! Process-wide and per-instance native I/O source hub backing [`AppHandle::register_io_source`].
//!
//! [`AppHandle::register_io_source`]: crate::app::AppHandle::register_io_source

#[cfg(unix)]
use std::os::fd::BorrowedFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use crate::app::requests::Shared;
use crate::el::Tx;

use super::{IoAction, IoControl, IoInterest, IoReadiness, IoSourceError, IoSourceHandle};

#[cfg_attr(not(any(all(unix, not(any(target_os = "ios", target_os = "android"))), test)), allow(dead_code))]
pub(crate) type IoCallback<S> =
    Box<dyn FnMut(&mut S, IoReadiness, &mut Tx) -> IoControl + Send + 'static>;

#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
pub(crate) trait IoBackend: Send + Sync {
    #[cfg(unix)]
    fn register_fd(&self, fd: BorrowedFd<'_>, interest: IoInterest) -> Result<u64, IoSourceError>;
    fn set_interest(&self, id: u64, interest: IoInterest) -> bool;
    fn remove(&self, id: u64) -> bool;
    fn close(&self);
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
struct WinitIoBackend(winit::io_source::IoSourceRegistry);

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl IoBackend for WinitIoBackend {
    #[cfg(unix)]
    fn register_fd(&self, fd: BorrowedFd<'_>, interest: IoInterest) -> Result<u64, IoSourceError> {
        let raw = winit::io_source::IoInterest::from_bits_truncate(interest.bits());
        match self.0.register_fd(fd, raw) {
            Ok(id) => Ok(id.0),
            Err(err) if err.kind() == std::io::ErrorKind::Unsupported => {
                Err(IoSourceError::Unsupported)
            }
            Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => {
                Err(IoSourceError::NotRunning)
            }
            Err(err) => Err(IoSourceError::Os(err.to_string())),
        }
    }

    fn set_interest(&self, id: u64, interest: IoInterest) -> bool {
        self.0.set_interest(
            winit::io_source::IoSourceId(id),
            winit::io_source::IoInterest::from_bits_truncate(interest.bits()),
        )
    }

    fn remove(&self, id: u64) -> bool {
        self.0.remove(winit::io_source::IoSourceId(id))
    }

    fn close(&self) {
        self.0.close();
    }
}

#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
struct SourceEntry {
    id: u64,
    owner_id: u64,
    alive: Arc<AtomicBool>,
    dispatch: Arc<dyn Fn(IoReadiness) -> bool + Send + Sync>,
}

#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
enum HubState {
    Idle,
    RunningUnsupported,
    Running {
        generation: u64,
        backend: Arc<dyn IoBackend>,
        entries: Vec<SourceEntry>,
    },
}

pub(crate) struct IoSourceHub {
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    next_gen: AtomicU64,
    state: Mutex<HubState>,
}

impl IoSourceHub {
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            next_gen: AtomicU64::new(1),
            state: Mutex::new(HubState::Idle),
        })
    }

    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    pub(crate) fn enter(&self, backend: Option<Arc<dyn IoBackend>>) -> u64 {
        let generation = self.next_gen.fetch_add(1, Ordering::Relaxed);
        let next = match backend {
            Some(backend) => HubState::Running { generation, backend, entries: Vec::new() },
            None => HubState::RunningUnsupported,
        };
        let prev = std::mem::replace(&mut *crate::sync::lock_unpoisoned(&self.state), next);
        teardown_state(prev);
        generation
    }

    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    pub(crate) fn shutdown(&self, generation: u64) {
        let prev = {
            let mut state = crate::sync::lock_unpoisoned(&self.state);
            let matches = match &*state {
                HubState::Idle => false,
                HubState::RunningUnsupported => true,
                HubState::Running { generation: cur, .. } => *cur == generation,
            };
            if matches {
                std::mem::replace(&mut *state, HubState::Idle)
            } else {
                HubState::Idle
            }
        };
        teardown_state(prev);
    }

    #[cfg_attr(not(any(all(unix, not(any(target_os = "ios", target_os = "android"))), test)), allow(dead_code))]
    pub(crate) fn register_with<S: 'static>(
        self: &Arc<Self>,
        shared: &Arc<Shared<S>>,
        interest: IoInterest,
        on_ready: IoCallback<S>,
        alloc_id: impl FnOnce(&dyn IoBackend, IoInterest) -> Result<u64, IoSourceError>,
    ) -> Result<IoSourceHandle, IoSourceError> {
        if shared.core.is_closed() {
            return Err(IoSourceError::NotRunning);
        }
        let (generation, backend) = {
            let state = crate::sync::lock_unpoisoned(&self.state);
            match &*state {
                HubState::Idle => return Err(IoSourceError::NotRunning),
                HubState::RunningUnsupported => return Err(IoSourceError::Unsupported),
                HubState::Running { generation, backend, .. } => (*generation, Arc::clone(backend)),
            }
        };

        // Duplicate/register the descriptor outside the hub mutex.
        let id = alloc_id(&*backend, interest)?;

        let alive = Arc::new(AtomicBool::new(true));
        let slot: Arc<Mutex<Option<IoCallback<S>>>> = Arc::new(Mutex::new(Some(on_ready)));
        let weak_shared = Arc::downgrade(shared);
        let weak_hub = Arc::downgrade(self);
        let alive_for_cb = Arc::clone(&alive);
        let dispatch: Arc<dyn Fn(IoReadiness) -> bool + Send + Sync> =
            Arc::new(move |readiness| {
                if !alive_for_cb.load(Ordering::Acquire) {
                    return false;
                }
                let Some(shared) = weak_shared.upgrade() else {
                    if let Some(hub) = weak_hub.upgrade() {
                        hub.remove(generation, id);
                    }
                    return false;
                };
                if shared.core.is_closed() {
                    if let Some(hub) = weak_hub.upgrade() {
                        hub.remove(generation, id);
                    }
                    return false;
                }
                let alive = Arc::clone(&alive_for_cb);
                let slot = Arc::clone(&slot);
                let weak_hub = Weak::clone(&weak_hub);
                shared.queue_update(Box::new(move |state, tx| {
                    run_io_callback(state, tx, readiness, &alive, &slot, &weak_hub, generation, id)
                }));
                true
            });

        let inserted = {
            let mut state = crate::sync::lock_unpoisoned(&self.state);
            match &mut *state {
                HubState::Running { generation: cur, entries, .. }
                    if *cur == generation && !shared.core.is_closed() =>
                {
                    entries.push(SourceEntry {
                        id,
                        owner_id: shared.core.id(),
                        alive: Arc::clone(&alive),
                        dispatch,
                    });
                    true
                }
                _ => false,
            }
        };
        if !inserted {
            alive.store(false, Ordering::Release);
            backend.remove(id);
            return Err(IoSourceError::NotRunning);
        }
        if shared.core.is_closed() {
            self.remove(generation, id);
            return Err(IoSourceError::NotRunning);
        }

        Ok(IoSourceHandle { hub: Arc::downgrade(self), generation, id, alive })
    }

    pub(crate) fn set_interest(&self, generation: u64, id: u64, interest: IoInterest) -> bool {
        let backend = {
            let state = crate::sync::lock_unpoisoned(&self.state);
            let HubState::Running { generation: cur, backend, entries } = &*state else {
                return false;
            };
            if *cur != generation
                || !entries.iter().any(|e| e.id == id && e.alive.load(Ordering::Acquire))
            {
                return false;
            }
            Arc::clone(backend)
        };
        backend.set_interest(id, interest)
    }

    pub(crate) fn remove(&self, generation: u64, id: u64) -> bool {
        let removed = {
            let mut state = crate::sync::lock_unpoisoned(&self.state);
            let HubState::Running { generation: cur, backend, entries } = &mut *state else {
                return false;
            };
            if *cur != generation {
                return false;
            }
            let Some(pos) = entries.iter().position(|e| e.id == id) else {
                return false;
            };
            let entry = entries.swap_remove(pos);
            entry.alive.store(false, Ordering::Release);
            (Arc::clone(backend), entry)
        };
        let (backend, entry) = removed;
        backend.remove(id);
        drop(entry);
        true
    }

    pub(crate) fn remove_for_owner(&self, owner_id: u64) {
        let removed = {
            let mut state = crate::sync::lock_unpoisoned(&self.state);
            let HubState::Running { backend, entries, .. } = &mut *state else {
                return;
            };
            let mut out = Vec::new();
            let mut i = 0;
            while i < entries.len() {
                if entries[i].owner_id == owner_id {
                    let entry = entries.swap_remove(i);
                    entry.alive.store(false, Ordering::Release);
                    out.push(entry);
                } else {
                    i += 1;
                }
            }
            if out.is_empty() {
                return;
            }
            (Arc::clone(backend), out)
        };
        let (backend, entries) = removed;
        for entry in &entries {
            backend.remove(entry.id);
        }
        drop(entries);
    }

    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    pub(crate) fn dispatch(&self, id: u64, readiness: IoReadiness) -> bool {
        let dispatch = {
            let state = crate::sync::lock_unpoisoned(&self.state);
            let HubState::Running { entries, .. } = &*state else {
                return false;
            };
            entries
                .iter()
                .find(|e| e.id == id && e.alive.load(Ordering::Acquire))
                .map(|e| Arc::clone(&e.dispatch))
        };
        let Some(dispatch) = dispatch else {
            return false;
        };
        dispatch(readiness)
    }
}

#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
fn teardown_state(state: HubState) {
    if let HubState::Running { backend, entries, .. } = state {
        for entry in &entries {
            entry.alive.store(false, Ordering::Release);
        }
        backend.close();
        drop(entries);
    }
}

#[cfg_attr(not(any(all(unix, not(any(target_os = "ios", target_os = "android"))), test)), allow(dead_code))]
fn run_io_callback<S: 'static>(
    state: &mut S,
    tx: &mut Tx,
    readiness: IoReadiness,
    alive: &AtomicBool,
    slot: &Mutex<Option<IoCallback<S>>>,
    weak_hub: &Weak<IoSourceHub>,
    generation: u64,
    id: u64,
) -> bool {
    if !alive.load(Ordering::Acquire) {
        return false;
    }
    let Some(mut cb) = crate::sync::lock_unpoisoned(slot).take() else {
        return false;
    };

    // Unregisters the source on panic, hangup/error, or explicit removal so a dead callback can
    // never leave a level-triggered descriptor spinning in `poll(2)`.
    struct RemoveGuard<'a> {
        armed: bool,
        alive: &'a AtomicBool,
        weak_hub: &'a Weak<IoSourceHub>,
        generation: u64,
        id: u64,
    }

    impl Drop for RemoveGuard<'_> {
        fn drop(&mut self) {
            if self.armed {
                self.alive.store(false, Ordering::Release);
                if let Some(hub) = self.weak_hub.upgrade() {
                    hub.remove(self.generation, self.id);
                }
            }
        }
    }

    let mut guard = RemoveGuard { armed: true, alive, weak_hub, generation, id };
    let control = cb(state, readiness, tx);
    let should_remove = readiness.is_closed_or_error()
        || matches!(control.action, IoAction::Remove)
        || !alive.load(Ordering::Acquire);
    if should_remove {
        drop(cb);
        return control.changed;
    }
    guard.armed = false;
    {
        let mut lock = crate::sync::lock_unpoisoned(slot);
        if alive.load(Ordering::Acquire) {
            *lock = Some(cb);
        } else {
            drop(lock);
            drop(cb);
            return control.changed;
        }
    }
    if let IoAction::SetInterest(next) = control.action
        && let Some(hub) = weak_hub.upgrade()
    {
        hub.set_interest(generation, id, next);
    }
    control.changed
}

static GLOBAL_HUB: OnceLock<Arc<IoSourceHub>> = OnceLock::new();

#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
pub(super) fn global_hub() -> &'static Arc<IoSourceHub> {
    GLOBAL_HUB.get_or_init(IoSourceHub::new)
}

/// Guard keeping the process-wide native I/O source hub bound to the active event loop.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[must_use = "hold IoSourceRunningGuard for the duration of EventLoop::run_app"]
pub(crate) struct IoSourceRunningGuard {
    generation: u64,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl Drop for IoSourceRunningGuard {
    fn drop(&mut self) {
        global_hub().shutdown(self.generation);
    }
}

/// Binds the active `rune-window` event loop's I/O source registry for the duration of `run_app`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) fn enter_running(
    registry: Option<winit::io_source::IoSourceRegistry>,
) -> IoSourceRunningGuard {
    let backend: Option<Arc<dyn IoBackend>> =
        registry.map(|reg| Arc::new(WinitIoBackend(reg)) as Arc<dyn IoBackend>);
    let generation = global_hub().enter(backend);
    IoSourceRunningGuard { generation }
}

/// Queues the UI-thread callback for a ready `rune-window` I/O source event. Returns `true` if a
/// live app received a queued update that should be drained in the current turn.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) fn dispatch_event(event: winit::io_source::IoSourceEvent) -> bool {
    let Some(hub) = GLOBAL_HUB.get() else {
        return false;
    };
    hub.dispatch(event.id.0, IoReadiness::from_bits_truncate(event.readiness.bits()))
}

/// Unregisters all I/O sources owned by the app with `owner_id` (called when its host closes).
#[inline]
pub(crate) fn remove_for_owner(owner_id: u64) {
    if let Some(hub) = GLOBAL_HUB.get() {
        hub.remove_for_owner(owner_id);
    }
}
