use super::{NativeBackend, ShortcutError, Sink};
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use super::{Backend, Shortcut, ShortcutId, ShortcutPhase, Trigger};
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::{Tx, app::Shared};
use crate::app::shell_hooks::{ErasedShellCore, QueueStateUpdate, ShortcutsGuard, ShortcutsGuardHost, ShortcutsReceiving};
use crate::runtime::Waker;
use delivery::{Delivery, sink};
use engine::Engine;
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use engine::NATIVE;
use machine::{AttachEffect, AttachEvent, Attachment, Bindings, step_attachment};
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use machine::{BindEffect, BindEvent, step_bindings};
use rune_core::fx::FxHashMap;
use std::{rc::Rc, sync::{Arc, Mutex, PoisonError, Weak, atomic::{AtomicU64, Ordering}}};
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "linux")))]
#[allow(unused_imports)] use std::sync::atomic::AtomicBool;
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use std::sync::atomic::AtomicU32;
#[cfg(not(target_os = "linux"))]
use std::cell::RefCell;
#[cfg(any(test, feature = "test-hooks", not(target_os = "linux")))]
#[allow(unused_imports)] use std::sync::mpsc;

#[doc(hidden)] pub mod delivery;
#[doc(hidden)] pub mod engine;
#[doc(hidden)] pub mod hub;
#[doc(hidden)] pub mod machine;

#[doc(hidden)] pub use delivery::Handler as ShortcutHandler;
#[doc(hidden)] pub use hub::{Hub, HubCore, ShortcutsCoreExt, ShortcutsHubExt};

/// The host routing handed a registration to (0 until then), so a close clears only the hosts it ends.
#[doc(hidden)] pub type Stamp = Arc<AtomicU64>;

#[cfg(not(target_os = "linux"))]
#[doc(hidden)] pub type Job = Box<dyn FnOnce(&mut Engine) + Send>;
#[cfg(target_os = "linux")]
#[doc(hidden)] pub type Job = std::convert::Infallible;
#[doc(hidden)] pub type Connect = fn(bool, Sink) -> Result<NativeBackend, ShortcutError>;

#[doc(hidden)] pub struct ShortcutsHooks {
    #[doc(hidden)] pub connect: Connect,
    #[doc(hidden)] pub system_owner: fn(&super::Shortcut) -> Option<String>,
    #[doc(hidden)] pub release: fn(&mut Engine),
    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub cancel_pending: fn(),
}

#[doc(hidden)] pub static SHORTCUTS_HOOK: crate::runtime::hooks::HookSlot<ShortcutsHooks> =
    crate::runtime::hooks::HookSlot::new();

/// Registers the OS global-shortcut backend hooks on first `App::global_shortcut*`,
/// `App::global_double_press*`, `AppHandle::register_*`, or shortcut query API use.
#[inline]
#[doc(hidden)] pub fn register_shortcuts() {
    if SHORTCUTS_HOOK.get().is_some() {
        return;
    }
    register_shortcuts_cold();
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn register_shortcuts_cold() {
    rune_host::app::ensure_host_hooks();
    rune_core::render_used::mark_layer_isolation();
    SHORTCUTS_HOOK.register(ShortcutsHooks {
        connect: super::backend,
        system_owner: super::system_owner,
        release: Engine::release,
        #[cfg(target_os = "linux")]
        cancel_pending,
    });
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn shortcuts_hook_registered() -> bool {
    SHORTCUTS_HOOK.get().is_some()
}

#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn cancel_pending() {
    #[cfg(all(feature = "desktop-shell", feature = "dbus"))]
    super::wayland::cancel_all();
}

#[doc(hidden)] pub fn connect_via_hook(wayland: bool, sink: Sink) -> Result<NativeBackend, ShortcutError> {
    let Some(h) = SHORTCUTS_HOOK.get() else {
        debug_assert!(false, "global shortcut backend connected without SHORTCUTS_HOOK registered");
        return Err(ShortcutError::Unsupported);
    };
    (h.connect)(wayland, sink)
}

#[doc(hidden)] pub fn system_owner_via_hook(shortcut: &super::Shortcut) -> Option<String> {
    SHORTCUTS_HOOK.get().and_then(|h| (h.system_owner)(shortcut))
}

/// Host generations, unique across Apps, so the receiving host a thread names is never another
/// App's.
#[doc(hidden)] pub static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// The Linux engine and the host that installed it. The wake travels with the engine, so a call
/// that reaches the engine a newer host installed wakes that host, not the one it captured.
#[cfg(target_os = "linux")]
#[doc(hidden)] pub struct Slot {
    #[doc(hidden)] pub engine: Arc<Mutex<Engine>>,
    #[doc(hidden)] pub wake: Waker,
    /// The generation of the host that installed it: only that host's close takes it.
    #[doc(hidden)] pub generation: u64,
}

/// An owner thread's engine and the generation of the host that installed it.
#[cfg(not(target_os = "linux"))]
#[doc(hidden)] pub type Installed = (u64, Rc<RefCell<Engine>>);

#[doc(hidden)] pub struct Control {
    #[cfg(not(target_os = "linux"))]
    #[doc(hidden)] pub key: usize,
    #[doc(hidden)] pub attachment: Mutex<Attachment<Job>>,
    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub engine: Mutex<Option<Slot>>,
    /// How many hosts have attached; changed and read under the routing lock.
    #[doc(hidden)] pub hosts: AtomicU64,
    /// The newest host's generation. On Linux it is stored as a host installs its engine, under
    /// the slot lock, so the slot always holds the newest. Elsewhere it is stored as a host takes
    /// routing, under the routing lock, so it always names the host routing hands calls to. A
    /// guard, engine or activation holding another is stale, and changes nothing the newest owns.
    #[doc(hidden)] pub generation: AtomicU64,
}

#[cfg(not(target_os = "linux"))]
rune_core::tls::thread_local! {
    // Native handles never cross threads, even though AppHandle can.
    #[doc(hidden)] pub static ENGINES: RefCell<FxHashMap<usize, Installed>> = RefCell::default();
}

rune_core::tls::thread_local! {
    /// The generation of the host delivering updates on this thread, while it delivers them.
    #[doc(hidden)] pub static RECEIVING: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    /// Runs as a drain is about to take the waiting calls, so a test can pause it there.
    #[cfg(all(any(test, feature = "test-hooks"), not(target_os = "linux")))]
    #[doc(hidden)] pub static BEFORE_DEQUEUE: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::default();
    /// Runs as this thread is about to wake a host, so a test can pause it there.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub static BEFORE_WAKE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = std::cell::RefCell::default();
}

/// A host's wake, which stops for good as the host closes. Its engine, its activations and
/// routing all wake the host through it, so a call that finishes after the close, or an
/// activation passed along after it, wakes nothing. The lock is held only to clone the waker,
/// never through the wake, so a close never waits for a wake (whose callback may wait for the
/// close). A wake that took the waker just before the close still fires, and the closed host's
/// event loop ignores it.
#[doc(hidden)] pub struct HostWake(#[doc(hidden)] pub Mutex<Option<Waker>>);

impl HostWake {
    /// The waker the host's engine, activations and routing hold, and what its close ends.
    /// Only they keep the host's wake alive, so one nothing reaches any more lets it go.
    #[doc(hidden)] pub fn new(wake: Waker) -> (Waker, Weak<Self>) {
        let host = Arc::new(Self(Mutex::new(Some(wake))));
        let closer = Arc::downgrade(&host);
        (Arc::new(move || host.wake()), closer)
    }

    #[doc(hidden)] pub fn wake(&self) {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(pause) = BEFORE_WAKE.with(|hook| hook.borrow_mut().take()) { pause(); }
        let wake = self.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(wake) = wake { wake(); }
    }

    /// Ends the host's wake: a wake that starts after this fires nothing.
    #[doc(hidden)] pub fn close(host: &Weak<Self>) {
        let Some(host) = host.upgrade() else { return };
        let wake = host.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        // The host's own waker goes once the lock is free.
        drop(wake);
    }
}

#[doc(hidden)] pub fn next_generation() -> u64 { NEXT_GENERATION.fetch_add(1, Ordering::Relaxed) }

impl Control {
    /// Whether `generation` belongs to the newest host.
    #[doc(hidden)] pub fn current(&self, generation: u64) -> bool { self.generation.load(Ordering::Relaxed) == generation }

    #[doc(hidden)] pub fn call<T: Send + 'static>(&self, f: impl FnOnce(&mut Engine) -> Result<T, ShortcutError> + Send + 'static) -> Result<T, ShortcutError> {
        self.call_stamped(None, f)
    }

    /// Runs a call, stamping it with the latest host while routing can't change.
    #[doc(hidden)] pub fn call_stamped<T: Send + 'static>(&self, stamp: Option<Stamp>, f: impl FnOnce(&mut Engine) -> Result<T, ShortcutError> + Send + 'static) -> Result<T, ShortcutError> {
        let stamps: Vec<Stamp> = stamp.into_iter().collect();
        self.call_stamped_many(&stamps, f)
    }

    /// Runs a call, stamping every registration in a batch with the latest host while routing can't change.
    #[doc(hidden)] pub fn call_stamped_many<T: Send + 'static>(&self, stamps: &[Stamp], f: impl FnOnce(&mut Engine) -> Result<T, ShortcutError> + Send + 'static) -> Result<T, ShortcutError> {
        let slot = Arc::new(Mutex::new(None));
        let out = slot.clone();
        self.call_erased(stamps, Box::new(move |engine| {
            *out.lock().unwrap() = Some(f(engine));
        }))?;
        slot.lock().unwrap().take().unwrap_or(Err(ShortcutError::NotRunning))
    }

    #[doc(hidden)] pub fn call_erased(&self, stamps: &[Stamp], run: Box<dyn FnOnce(&mut Engine) + Send>) -> Result<(), ShortcutError> {
        let mut route = self.attachment.lock().unwrap();
        let call = AttachEvent::Call { from: std::thread::current().id(), shared: cfg!(target_os = "linux") };
        let effect = step_attachment(&mut route, call).into_iter().next();
        if !stamps.is_empty() {
            let host = self.hosts.load(Ordering::Relaxed);
            for stamp in stamps { stamp.store(host, Ordering::Relaxed); }
        }
        #[cfg(target_os = "linux")]
        {
            let Some(AttachEffect::Run { .. }) = effect else { return Err(ShortcutError::NotRunning) };
            drop(effect);
            let (shared, wake) = {
                let slot = self.engine.lock().unwrap();
                let slot = slot.as_ref().ok_or(ShortcutError::NotRunning)?;
                (slot.engine.clone(), slot.wake.clone())
            };
            // Acquire the engine before releasing routing, so shutdown cannot race a new call.
            let mut engine = shared.lock().unwrap();
            drop(route);
            run(&mut engine);
            drop(engine);
            // A finished call must not keep a replaced engine, and its backend's grabs, alive.
            drop(shared);
            wake();
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        match effect {
            Some(AttachEffect::Run { wake }) => {
                drop(route);
                let engine = ENGINES.with(|engines| engines.borrow().get(&self.key).map(|(_, engine)| engine.clone())).ok_or(ShortcutError::NotRunning)?;
                run(&mut engine.borrow_mut());
                wake();
                Ok(())
            }
            Some(AttachEffect::Wait) => {
                let (done_tx, done_rx) = mpsc::sync_channel(1);
                let posted = step_attachment(&mut route, AttachEvent::Post(Box::new(move |engine| {
                    run(engine);
                    done_tx.send(()).ok();
                })));
                drop(route);
                for effect in posted { if let AttachEffect::Wake(wake) = effect { wake(); } }
                done_rx.recv().map_err(|_| ShortcutError::NotRunning)
            }
            _ => Err(ShortcutError::NotRunning),
        }
    }
}

/// Owned by the host, not AppHandle: closing/dropping the app releases native registrations.
#[doc(hidden)] pub struct Guard {
    #[doc(hidden)] pub control: Arc<Control>,
    /// The generation this host's engine was installed with.
    #[doc(hidden)] pub generation: u64,
    /// Told the last host the close ends.
    #[doc(hidden)] pub cleanup: Option<Box<dyn FnOnce(u64)>>,
    /// Held while the host lives, so an activation left for it is dropped once it has gone.
    #[doc(hidden)] pub _live: Arc<()>,
    /// Ended first as the host closes, so nothing wakes it once the guard has dropped.
    #[doc(hidden)] pub closes_wake: Weak<HostWake>,
    // The guard must be destroyed on the owning event-loop thread.
    #[doc(hidden)] pub _thread: std::marker::PhantomData<Rc<()>>,
}

/// A host whose engine is installed, before it takes routing.
#[doc(hidden)] pub struct Attaching {
    #[doc(hidden)] pub control: Arc<Control>,
    #[doc(hidden)] pub generation: u64,
    /// The host's wake, which `closes_wake` ends.
    #[doc(hidden)] pub wake: Waker,
    #[doc(hidden)] pub closes_wake: Weak<HostWake>,
    #[doc(hidden)] pub live: Arc<()>,
    // Routing names this thread as the owner, and a macOS or Windows engine never leaves it.
    #[doc(hidden)] pub _thread: std::marker::PhantomData<Rc<()>>,
}

#[doc(hidden)] pub fn restore_receiving(prev: Option<u64>) {
    RECEIVING.with(|receiving| receiving.set(prev));
}

impl ShortcutsGuardHost for Guard {
    #[inline]
    fn drain(&self) {
        Self::drain(self);
    }

    #[inline]
    fn receiving(&self) -> ShortcutsReceiving {
        if SHORTCUTS_HOOK.get().is_none() {
            return ShortcutsReceiving::none();
        }
        let prev = RECEIVING.with(|receiving| receiving.replace(Some(self.generation)));
        ShortcutsReceiving::new(prev, restore_receiving)
    }
}

#[doc(hidden)] pub fn core_new() -> Arc<HubCore> {
    hub::HubCoreInner::new_erased()
}

#[doc(hidden)] pub fn hub_new(core: Arc<HubCore>) -> ErasedShellCore {
    Arc::new(Hub::from_core(core))
}

#[doc(hidden)] pub fn guard_attach(
    hub: &ErasedShellCore,
    queue_update: QueueStateUpdate,
    wake: Waker,
    headless: bool,
    wayland: bool,
) -> ShortcutsGuard {
    let hub = Arc::clone(hub).downcast::<Hub>().expect("ShortcutsHub backing type");
    ShortcutsGuard::from_host(Box::new(Guard::attach_hub(&hub, queue_update, wake, headless, wayland)))
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn queue_from_shared<S: 'static>(shared: &Arc<Shared<S>>) -> (Arc<Hub>, QueueStateUpdate) {
    let hub = Arc::clone(shared.shortcuts.get_or_init_hub_arc(hub::HubCoreInner::new_erased, |core| Arc::new(Hub::from_core(core))))
        .downcast::<Hub>()
        .expect("ShortcutsHub backing type");
    let weak = Arc::downgrade(shared);
    let queue_update: QueueStateUpdate = Arc::new(move |f| {
        if let Some(shared) = weak.upgrade() {
            shared.queue_update(Box::new(move |state: &mut S, tx| f(state, tx)));
        }
    });
    (hub, queue_update)
}

/// A close part-way through.
#[doc(hidden)] pub struct Closing {
    /// The last host the close ends: handlers stamped after it stay.
    #[doc(hidden)] pub ended: u64,
    /// This host was still the newest once routing closed. A stale close clears no handlers.
    #[doc(hidden)] pub current: bool,
}

impl Guard {
    #[doc(hidden)] pub fn attach_hub(hub: &Arc<Hub>, queue_update: QueueStateUpdate, wake: Waker, headless: bool, wayland: bool) -> Self {
        let attaching = Self::install(hub, queue_update, wake, headless, wayland, connect_via_hook);
        #[cfg(target_os = "linux")]
        if !headless && wayland {
            return attaching.route_deferred(hub);
        }
        attaching.route(hub)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn attach<S: 'static>(shared: &Arc<Shared<S>>, wake: Waker, headless: bool, wayland: bool) -> Self {
        let (hub, queue_update) = queue_from_shared(shared);
        Self::attach_hub(&hub, queue_update, wake, headless, wayland)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn attach_with<S: 'static>(shared: &Arc<Shared<S>>, wake: Waker, headless: bool, wayland: bool, connect: Connect) -> Self {
        register_shortcuts();
        let (hub, queue_update) = queue_from_shared(shared);
        Self::install(&hub, queue_update, wake, headless, wayland, connect).route(&hub)
    }

    /// The first half of an attach: a new engine, with the next generation, replaces the one this
    /// thread (or, on Linux, the App) had.
    #[doc(hidden)] pub fn install(hub: &Arc<Hub>, queue_update: QueueStateUpdate, wake: Waker, headless: bool, wayland: bool, connect: Connect) -> Attaching {
        let active_delivery = hub.active_delivery.clone();
        let weak_hub = Arc::downgrade(hub);
        Self::install_core(hub.core.inner(), wake, headless, wayland, connect, &mut |generation, wake, live| {
            let delivery = Arc::new(Delivery {
                hub: weak_hub.clone(),
                queue_update: queue_update.clone(),
                generation,
                wake,
                live,
                pressed: Mutex::default(),
                held: Mutex::default(),
            });
            *active_delivery.lock().unwrap() = Some(Arc::downgrade(&delivery));
            sink(delivery)
        })
    }

    #[doc(hidden)] pub fn install_core(
        core: &hub::HubCoreInner,
        wake: Waker,
        headless: bool,
        wayland: bool,
        connect: Connect,
        make_sink: &mut dyn FnMut(u64, Waker, Weak<()>) -> Sink,
    ) -> Attaching {
        let control = core.control.clone();
        let title = core.title.get().cloned().unwrap_or_default();
        let bindings = if headless { Bindings::Virtual(FxHashMap::default()) } else { Bindings::Disconnected };
        let live = Arc::new(());
        // Everything below wakes the host through this, so its close ends them all.
        let (wake, closes_wake) = HostWake::new(wake);
        let engine = |generation| {
            let sink = make_sink(generation, wake.clone(), Arc::downgrade(&live));
            Engine { title, wayland, sink, connect, bindings }
        };
        // Published when this host takes routing.
        #[cfg(not(target_os = "linux"))]
        let generation = {
            let generation = next_generation();
            ENGINES.with(|engines| engines.borrow_mut().insert(control.key, (generation, Rc::new(RefCell::new(engine(generation))))));
            generation
        };
        // A replaced engine closes with the slot locked, so callers wait until its chords are free.
        #[cfg(target_os = "linux")]
        let generation = {
            let mut slot = control.engine.lock().unwrap();
            let generation = next_generation();
            control.generation.store(generation, Ordering::Relaxed);
            *slot = Some(Slot { engine: Arc::new(Mutex::new(engine(generation))), wake: wake.clone(), generation });
            generation
        };
        Attaching { control, generation, wake, closes_wake, live, _thread: std::marker::PhantomData }
    }

    /// Names this host as the one delivering updates on this thread until the result drops.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub fn receiving(&self) -> ShortcutsReceiving {
        <Self as ShortcutsGuardHost>::receiving(self)
    }

    #[inline]
    #[doc(hidden)] pub fn drain(&self) {
        #[cfg(not(target_os = "linux"))]
        {
            if SHORTCUTS_HOOK.get().is_none() {
                return;
            }
            #[cfg(any(test, feature = "test-hooks"))]
            if let Some(pause) = BEFORE_DEQUEUE.with(|hook| hook.borrow_mut().take()) { pause(); }
            // Calls wait for the routed host, so another host leaves them for it. Routing changes
            // only under this lock, so the host it names is the one the jobs were posted to.
            let drained = step_attachment(&mut self.control.attachment.lock().unwrap(), AttachEvent::Drain { host: self.generation });
            let Some(AttachEffect::Jobs(jobs)) = drained.into_iter().next() else { return };
            // The routed host's thread holds its engine.
            let engine = ENGINES.with(|engines| engines.borrow().get(&self.control.key).filter(|(generation, _)| *generation == self.generation).map(|(_, engine)| engine.clone()));
            if let Some(engine) = engine { for job in jobs { job(&mut engine.borrow_mut()); } }
        }
    }

    /// Ends routing, whichever host holds it, and releases the callers waiting on it.
    #[doc(hidden)] pub fn close_routing(&self) -> Closing {
        let mut route = self.control.attachment.lock().unwrap();
        let closed = step_attachment(&mut route, AttachEvent::Close);
        let ended = self.control.hosts.load(Ordering::Relaxed);
        // A host that installs after this reads newer, and counts after `ended`.
        let current = self.control.current(self.generation);
        drop(route);
        // Dropping queued reply senders releases waiting callers with NotRunning.
        for effect in closed { if let AttachEffect::Release(jobs) = effect { drop(jobs); } }
        Closing { ended, current }
    }

    /// Takes and releases this host's own engine, and never one a newer host installed.
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    #[doc(hidden)] pub fn release_engine(&self, closing: &mut Closing) {
        #[cfg(not(target_os = "linux"))]
        ENGINES.with(|engines| {
            let own = engines.borrow().get(&self.control.key).is_some_and(|(generation, _)| *generation == self.generation);
            if own { engines.borrow_mut().remove(&self.control.key); }
        });
        // The slot stays locked through the release, so a new host can't start while this one's
        // backend still holds its chords.
        #[cfg(target_os = "linux")]
        {
            let mut slot = self.control.engine.lock().unwrap();
            if slot.as_ref().is_some_and(|slot| slot.generation == self.generation) && let Some(own) = slot.take() {
                // The close ends every host counted by now. None installed since this one, or the
                // slot would hold its engine.
                closing.ended = self.control.hosts.load(Ordering::Relaxed);
                if let Some(h) = SHORTCUTS_HOOK.get() {
                    let mut engine = match own.engine.try_lock() {
                        Ok(guard) => guard,
                        Err(_) => {
                            (h.cancel_pending)();
                            own.engine.lock().unwrap()
                        }
                    };
                    (h.release)(&mut engine);
                }
            }
        }
    }

    /// Clears the handlers of the hosts the close ended, unless a newer host owns them now.
    #[doc(hidden)] pub fn end(&mut self, closing: Closing) {
        if !closing.current { return; }
        if let Some(cleanup) = self.cleanup.take() { cleanup(closing.ended); }
    }
}

impl Attaching {
    /// The second half of an attach: this host takes routing, then registers what waited for it.
    #[doc(hidden)] pub fn route(self, hub: &Arc<Hub>) -> Guard {
        let handlers = hub.handlers.clone();
        // A host that attached after the close took routing keeps its handlers.
        let cleanup = Box::new(move |ended: u64| handlers.lock().unwrap().retain(|_, (stamp, _)| stamp.load(Ordering::Relaxed) > ended));
        let guard = self.route_core(cleanup);
        if SHORTCUTS_HOOK.get().is_some() {
            hub.register_pending();
        }
        guard
    }

    /// Defers startup registration onto a short-lived worker thread on Linux Wayland so the
    /// `GlobalShortcuts` portal consent dialog never stalls the event-loop thread.
    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub fn route_deferred(self, hub: &Arc<Hub>) -> Guard {
        let handlers = hub.handlers.clone();
        let cleanup = Box::new(move |ended: u64| handlers.lock().unwrap().retain(|_, (stamp, _)| stamp.load(Ordering::Relaxed) > ended));
        let guard = self.route_core(cleanup);
        if SHORTCUTS_HOOK.get().is_some() && hub.has_pending() {
            let hub = Arc::clone(hub);
            std::thread::Builder::new()
                .name("rune-shortcuts-init".into())
                .spawn(move || hub.register_pending())
                .ok();
        }
        guard
    }

    #[doc(hidden)] pub fn route_core(self, cleanup: Box<dyn FnOnce(u64)>) -> Guard {
        let Self { control, generation, wake, closes_wake, live, .. } = self;
        let routed = {
            let mut route = control.attachment.lock().unwrap();
            control.hosts.fetch_add(1, Ordering::Relaxed);
            // The routed host is the newest, in the same step that routes to it.
            #[cfg(not(target_os = "linux"))]
            control.generation.store(generation, Ordering::Relaxed);
            step_attachment(&mut route, AttachEvent::Attach { owner: std::thread::current().id(), wake, host: generation })
        };
        // Calls this host inherited wait for it, so it is woken for them, once routing is free.
        for effect in routed { if let AttachEffect::Wake(wake) = effect { wake(); } }
        Guard { control, generation, cleanup: Some(cleanup), _live: live, closes_wake, _thread: std::marker::PhantomData }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // First, so nothing the close sets off wakes this host.
        HostWake::close(&self.closes_wake);
        let mut closing = self.close_routing();
        self.release_engine(&mut closing);
        self.end(closing);
    }
}
