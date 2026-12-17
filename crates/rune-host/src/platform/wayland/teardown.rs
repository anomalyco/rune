//! Graceful Wayland teardown before process exit.
//!
//! Dropping a Rune window or overlay queues `xdg_toplevel.destroy`, `zwlr_layer_surface_v1.destroy`,
//! and `wl_surface.destroy` into libwayland's outgoing buffer, and winit holds its own
//! `WindowState` clones until closed windows are reaped. Ending the process with `_exit` (or
//! closing the display socket without a roundtrip) leaves those surfaces focused on the compositor
//! when the socket hits EOF, which triggers a `wayland-backend` panic on Smithay-based compositors.
//! Performing a bounded `wl_display.sync` roundtrip after releasing surfaces and reaping winit's
//! closed windows guarantees the compositor processes the destroys and sends `wl_keyboard.leave`
//! while the client connection is still alive.

use std::time::Duration;

/// Maximum time teardown waits for the compositor to acknowledge `wl_display.sync`.
/// Healthy local compositors reply in under a millisecond; the bound prevents a frozen compositor
/// from stalling process exit.
#[doc(hidden)] pub const SYNC_TIMEOUT: Duration = Duration::from_millis(250);

/// Result of a bounded Wayland teardown sync roundtrip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
#[doc(hidden)] pub enum SyncOutcome {
    /// The compositor answered `wl_callback.done`; every preceding destroy request was processed.
    Answered,
    /// The display handle is not a Wayland display (for example X11).
    NotWayland,
    /// The display connection had already failed or returned an I/O or protocol error.
    Failed,
    /// The compositor did not answer before the timeout expired.
    TimedOut,
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub type LiveDisplayMap =
    rune_core::fx::FxHashMap<usize, std::sync::Arc<std::sync::atomic::AtomicBool>>;

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
static LIVE_DISPLAYS: std::sync::OnceLock<std::sync::Mutex<LiveDisplayMap>> =
    std::sync::OnceLock::new();

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
fn live_displays() -> &'static std::sync::Mutex<LiveDisplayMap> {
    LIVE_DISPLAYS.get_or_init(|| std::sync::Mutex::new(rune_core::fx::FxHashMap::default()))
}

/// Returns the generation-scoped liveness token (`true` while alive, flipped to `false` by
/// [`mark_display_dead`]) for the currently live Wayland `wl_display` at `display_ptr`.
///
/// Foreign-display proxy holders capture this token at bind time so a clean
/// `wl_display_disconnect` (where `conn.backend().last_error()` stays `None`) marks every
/// holder for that generation dead permanently, even if a later `wl_display` reuses the same
/// heap address.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn display_liveness(display_ptr: usize) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    if display_ptr == 0 {
        return std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    }
    let mut map = live_displays().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    map.entry(display_ptr)
        .or_insert_with(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)))
        .clone()
}

/// Registers a freshly opened live Wayland `wl_display` at `display_ptr` with a brand-new
/// `Arc<AtomicBool>(true)` generation token. Any prior token at the same address is flipped to
/// `false` so stale holders never resurrect across address reuse.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn mark_display_live(
    display_ptr: usize,
) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    if display_ptr == 0 {
        return std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    }
    let token = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let prev = {
        let mut map = live_displays().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        map.insert(display_ptr, token.clone())
    };
    if let Some(old) = prev {
        old.store(false, std::sync::atomic::Ordering::Release);
    }
    token
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
type ReadyDisplay = (usize, std::sync::Arc<std::sync::atomic::AtomicBool>);

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
thread_local! {
    /// Ready Wayland `wl_display` pointer on the UI thread after frame 1, paired with its
    /// generation-scoped liveness token so teardown or address reuse invalidates it immediately.
    static READY_DISPLAY: std::cell::RefCell<Option<ReadyDisplay>> =
        const { std::cell::RefCell::new(None) };
}

/// Records `display_ptr` on the calling UI thread once a window has completed frame 1 and the
/// display is still registered live, so lazy first-use primary-selection and focused-clipboard
/// paths can bind on demand outside `wayland_primary_selection_ready` without touching dead or
/// cross-thread displays.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn mark_display_ready(display_ptr: usize) {
    if display_ptr == 0 || ready_display() == Some(display_ptr) {
        return;
    }
    let token = LIVE_DISPLAYS.get().and_then(|map| {
        let map = map.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        map.get(&display_ptr).cloned()
    });
    let Some(token) = token else { return };
    if !token.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    READY_DISPLAY
        .try_with(|slot| {
            if let Ok(mut slot) = slot.try_borrow_mut() {
                *slot = Some((display_ptr, token));
            }
        })
        .ok();
}

/// Returns the calling UI thread's live post-frame-1 Wayland `wl_display` pointer, or `None` off
/// Wayland, on non-UI threads, before frame 1, or once the display has been marked dead or shut
/// down.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[inline]
#[doc(hidden)] pub fn ready_display() -> Option<usize> {
    READY_DISPLAY
        .try_with(|slot| {
            let guard = slot.try_borrow().ok()?;
            let (ptr, token) = guard.as_ref()?;
            token.load(std::sync::atomic::Ordering::Acquire).then_some(*ptr)
        })
        .ok()
        .flatten()
}

/// Fixed-order table of once-registered teardown callbacks with nonblocking, allocation-free
/// dispatch.
///
/// Concurrent first-time registration on the same slot can block inside [`std::sync::OnceLock::set`],
/// while repeat registrations and all reads/dispatch ([`std::sync::OnceLock::get`]) are nonblocking
/// and allocation-free. Subsystems register their own callback on first initialization instead of
/// being referenced directly from [`mark_display_dead`] or [`shutdown_globals`], so unused Wayland
/// helpers stay unrooted for LTO dead-stripping while teardown order stays fixed regardless of init
/// order.
#[cfg(any(
    test, feature = "test-hooks",
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
))]
#[doc(hidden)] pub struct HookTable<F, const N: usize> {
    #[doc(hidden)] pub slots: [std::sync::OnceLock<F>; N],
}

#[cfg(any(
    test, feature = "test-hooks",
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
))]
impl<F: Copy, const N: usize> HookTable<F, N> {
    #[doc(hidden)] pub const fn new() -> Self {
        Self { slots: [const { std::sync::OnceLock::new() }; N] }
    }

    /// Registers `hook` in `index` once. Concurrent first-time calls on the same slot can block in
    /// `OnceLock::set`; once initialized, callers return via a nonblocking `OnceLock::get`.
    #[inline]
    #[doc(hidden)] pub fn register(&self, index: usize, hook: F) {
        if let Some(slot) = self.slots.get(index)
            && slot.get().is_none()
        {
            slot.set(hook).ok();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn call_one(&self, index: usize, f: impl FnOnce(F)) {
        if let Some(hook) = self.slots.get(index).and_then(std::sync::OnceLock::get).copied() {
            f(hook);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn for_each(&self, mut f: impl FnMut(F)) {
        for slot in &self.slots {
            if let Some(&hook) = slot.get() {
                f(hook);
            }
        }
    }
}

/// Ordered slots invoked by [`mark_display_dead`] for initialized Wayland subsystems.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[repr(usize)]
#[derive(Clone, Copy)]
#[doc(hidden)] pub enum DisplayDeadSlot {
    LayerShell = 0,
    Drop = 1,
    #[cfg(feature = "desktop-shell")]
    Popup = 2,
    Serial = 3,
    Transient = 4,
    PrimarySelection = 5,
    Presentation = 6,
    #[cfg(all(any(test, feature = "test-hooks", feature = "native-file-dialog"), target_os = "linux"))]
    Foreign = 7,
}

/// Ordered slots invoked by [`shutdown_globals`] for initialized Wayland subsystems.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[repr(usize)]
#[derive(Clone, Copy)]
#[doc(hidden)] pub enum ShutdownSlot {
    PrimarySelection = 0,
    #[cfg(all(any(test, feature = "test-hooks", feature = "native-file-dialog"), target_os = "linux"))]
    Foreign = 1,
    Drop = 2,
    Presentation = 3,
    #[cfg(feature = "desktop-shell")]
    Popup = 4,
    Serial = 5,
    Transient = 6,
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
static DISPLAY_DEAD_HOOKS: HookTable<fn(usize), 8> = HookTable::new();

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
static SHUTDOWN_HOOKS: HookTable<fn(), 7> = HookTable::new();

/// Registers a subsystem's [`mark_display_dead`] callback once in its fixed ordering `slot`.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[inline]
#[doc(hidden)] pub fn register_display_dead_hook(slot: DisplayDeadSlot, hook: fn(usize)) {
    DISPLAY_DEAD_HOOKS.register(slot as usize, hook);
}

/// Invokes the [`mark_display_dead`] callback registered in `slot`, if that subsystem initialized.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[inline]
#[doc(hidden)] pub fn run_display_dead_hook(slot: DisplayDeadSlot, display_ptr: usize) {
    DISPLAY_DEAD_HOOKS.call_one(slot as usize, |hook| hook(display_ptr));
}

/// Registers a subsystem's [`shutdown_globals`] callback once in its fixed ordering `slot`.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[inline]
#[doc(hidden)] pub fn register_shutdown_hook(slot: ShutdownSlot, hook: fn()) {
    SHUTDOWN_HOOKS.register(slot as usize, hook);
}

/// Marks every initialized global Wayland helper for `display_ptr` dead so `Drop` and surviving
/// guards skip `libwayland-client` teardown after a fatal display error or once winit closes
/// `wl_display`.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn mark_display_dead(display_ptr: usize) {
    if display_ptr != 0 {
        let removed = {
            let mut map = live_displays().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            map.remove(&display_ptr)
        };
        if let Some(token) = removed {
            token.store(false, std::sync::atomic::Ordering::Release);
        }
        READY_DISPLAY
            .try_with(|slot| {
                if let Ok(mut slot) = slot.try_borrow_mut()
                    && slot.as_ref().is_some_and(|(ptr, _)| *ptr == display_ptr)
                {
                    *slot = None;
                }
            })
            .ok();
    }
    DISPLAY_DEAD_HOOKS.for_each(|hook| hook(display_ptr));
}

/// Tears down every initialized global Wayland helper Rune installed on the shared display
/// connection.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn shutdown_globals() {
    READY_DISPLAY
        .try_with(|slot| {
            if let Ok(mut slot) = slot.try_borrow_mut() {
                *slot = None;
            }
        })
        .ok();
    SHUTDOWN_HOOKS.for_each(|hook| hook());
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub mod wire {
    use std::io::ErrorKind;
    use std::os::fd::AsRawFd;
    use std::time::Duration;

    use winit::raw_window_handle::RawDisplayHandle;
    use rune_wayland::backend::{Backend, WaylandError};
    use rune_wayland::protocol::wl_callback::{self, WlCallback};
    use rune_wayland::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};

    use super::SyncOutcome;

    #[derive(Default)]
    struct SyncState {
        answered: bool,
    }

    impl Dispatch<WlCallback, ()> for SyncState {
        fn event(
            state: &mut Self,
            _: &WlCallback,
            event: wl_callback::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if matches!(event, wl_callback::Event::Done { .. }) {
                state.answered = true;
            }
        }
    }

    fn cleanup_unanswered(
        conn: &Connection,
        queue: &mut EventQueue<SyncState>,
        state: &mut SyncState,
        callback: WlCallback,
    ) {
        while matches!(queue.dispatch_pending(state), Ok(n) if n > 0) {}
        if !state.answered {
            conn.backend().destroy_object(&callback.id()).ok();
        }
        while matches!(queue.dispatch_pending(state), Ok(n) if n > 0) {}
        queue.flush().ok();
    }

    fn format_fatal_error(err: &WaylandError) -> Option<String> {
        match err {
            WaylandError::Io(io) if io.kind() == ErrorKind::WouldBlock => None,
            WaylandError::Protocol(protocol) => Some(protocol.to_string()),
            WaylandError::Io(io) => Some(io.to_string()),
        }
    }

    /// Returns the fatal protocol or socket error on a Wayland display connection, if it has died.
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn display_error(display: RawDisplayHandle) -> Option<String> {
        let RawDisplayHandle::Wayland(display) = display else { return None };
        // SAFETY: winit owns this `wl_display` while `ActiveEventLoop` is alive; a foreign backend
        // creates only a temporary empty event queue and never closes the display.
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        if let Err(err) = backend.dispatch_inner_queue() { return format_fatal_error(&err); }
        if let Err(err) = backend.flush() { return format_fatal_error(&err); }
        backend.last_error().and_then(|err| format_fatal_error(&err))
    }

    /// Sends `wl_display.sync` on winit's `wl_display`, flushes all queued destroy requests, and
    /// waits up to `timeout` for `wl_callback.done`.
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn sync_display(display: RawDisplayHandle, timeout: Duration) -> SyncOutcome {
        let RawDisplayHandle::Wayland(handle) = display else {
            return SyncOutcome::NotWayland;
        };
        // SAFETY: winit owns this `wl_display` while `ActiveEventLoop` is alive; a foreign
        // backend uses only a private event queue and never closes the display.
        let backend = unsafe { Backend::from_foreign_display(handle.display.as_ptr().cast()) };
        sync_connection(&Connection::from_backend(backend), timeout)
    }

    /// Bounded `wl_display.sync` roundtrip on `conn` using a private event queue so winit's main
    /// queue handlers are never re-entered during exit.
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn sync_connection(conn: &Connection, timeout: Duration) -> SyncOutcome {
        if conn.backend().last_error().is_some() {
            return SyncOutcome::Failed;
        }
        let mut queue = conn.new_event_queue::<SyncState>();
        let callback = conn.display().sync(&queue.handle(), ());
        let mut state = SyncState::default();
        let deadline = crate::time::now() + timeout;

        let outcome = loop {
            match queue.dispatch_pending(&mut state) {
                Ok(_) if state.answered => break SyncOutcome::Answered,
                Ok(_) => {}
                Err(_) => break SyncOutcome::Failed,
            }

            let want_write = match queue.flush() {
                Ok(()) => false,
                Err(WaylandError::Io(err)) if err.kind() == ErrorKind::WouldBlock => true,
                Err(_) => break SyncOutcome::Failed,
            };

            if conn.backend().last_error().is_some() {
                break SyncOutcome::Failed;
            }

            let Some(guard) = queue.prepare_read() else {
                continue;
            };

            let Some(remaining) = deadline.checked_duration_since(crate::time::now()) else {
                drop(guard);
                break SyncOutcome::TimedOut;
            };
            let wait_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
            let events = libc::POLLIN | if want_write { libc::POLLOUT } else { 0 };
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events,
                revents: 0,
            };
            // SAFETY: `pfd.fd` is the live display socket borrowed by `guard`.
            let ret = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                drop(guard);
                if err.kind() == ErrorKind::Interrupted {
                    continue;
                }
                break SyncOutcome::Failed;
            }
            if ret == 0 {
                drop(guard);
                break SyncOutcome::TimedOut;
            }
            if pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                match guard.read() {
                    Ok(_) => {}
                    Err(WaylandError::Io(err))
                        if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                    Err(_) => break SyncOutcome::Failed,
                }
            } else {
                drop(guard);
            }
        };

        if outcome != SyncOutcome::Answered {
            cleanup_unanswered(conn, &mut queue, &mut state, callback);
        }
        outcome
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub use wire::{display_error, sync_display};
#[cfg(all(any(test, feature = "test-hooks"), unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub use wire::sync_connection;
