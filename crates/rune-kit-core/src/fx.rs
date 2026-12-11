//! Non-generic GPU effect entry point (`El -> El`) and runtime named effect registry.
//!
//! Lazily loaded GPU effect modules can attach `El::effect` slots, payloads, shaders, or fallback
//! paint through a plain non-generic function pointer ([`FxFn`]) or register named effects at run
//! time via [`install`] / [`install_fn`] without monomorphizing over app state `S`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};

use rune::{El, Waker};

/// Plain non-generic function pointer decorating an [`El`] with a GPU effect or slot.
pub type FxFn = fn(El) -> El;

/// Thread-safe shared closure stored in the process-wide runtime effect registry.
pub type SharedFx = Arc<dyn Fn(El) -> El + Send + Sync>;

#[derive(Clone)]
enum FxInner {
    Identity,
    Fn(FxFn),
    Rc(Rc<dyn Fn(El) -> El>),
    Named(Cow<'static, str>),
}

/// Non-generic, `Clone`-able effect decorator (`El -> El`).
///
/// Construct from a plain function pointer ([`Fx::from_fn`]), a closure ([`Fx::new`]), an
/// `El::effect(mark)` tag ([`Fx::slot`]), a late-bound runtime registry entry ([`Fx::named`]), or
/// a zero-cost pass-through ([`Fx::identity`]).
#[derive(Clone)]
pub struct Fx(FxInner);

impl Default for Fx {
    fn default() -> Self {
        Self::identity()
    }
}

impl fmt::Debug for Fx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            FxInner::Identity => f.write_str("Fx::Identity"),
            FxInner::Fn(_) => f.write_str("Fx::Fn(..)"),
            FxInner::Rc(_) => f.write_str("Fx::Rc(..)"),
            FxInner::Named(name) => f.debug_tuple("Fx::Named").field(name).finish(),
        }
    }
}

impl Fx {
    /// No-op effect that returns the element unchanged.
    #[inline]
    pub const fn identity() -> Self {
        Self(FxInner::Identity)
    }

    /// Wraps a plain non-generic `fn(El) -> El` pointer with zero heap allocation.
    #[inline]
    pub const fn from_fn(f: FxFn) -> Self {
        Self(FxInner::Fn(f))
    }

    /// Wraps a closure decorating `El -> El`.
    pub fn new(f: impl Fn(El) -> El + 'static) -> Self {
        Self(FxInner::Rc(Rc::new(f)))
    }

    /// Looks up the effect named `name` in the process-wide runtime registry when [`Self::apply`]
    /// runs, returning the element unchanged while no effect is installed under `name`.
    pub fn named(name: impl Into<Cow<'static, str>>) -> Self {
        Self(FxInner::Named(name.into()))
    }

    /// Tags an element as an `El::effect(mark)` GPU slot.
    pub fn slot(mark: u32) -> Self {
        Self::new(move |node| node.effect(mark))
    }

    /// Whether this decorator is [`Self::identity`].
    #[inline]
    pub fn is_identity(&self) -> bool {
        matches!(self.0, FxInner::Identity)
    }

    /// Applies this effect decorator to `el`.
    #[inline]
    pub fn apply(&self, el: El) -> El {
        match &self.0 {
            FxInner::Identity => el,
            FxInner::Fn(f) => el.fx_dyn(*f),
            FxInner::Rc(f) => f(el),
            FxInner::Named(name) => apply(name.as_ref(), el),
        }
    }

    /// Composes `self` followed by `next`: applies `self`, then `next`.
    pub fn then(self, next: Fx) -> Fx {
        if self.is_identity() {
            return next;
        }
        if next.is_identity() {
            return self;
        }
        Fx::new(move |el| next.apply(self.apply(el)))
    }
}

static REGISTRY: OnceLock<RwLock<HashMap<String, SharedFx>>> = OnceLock::new();
static ACTIVE_COUNT: AtomicUsize = AtomicUsize::new(0);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static CLIENTS: Mutex<Vec<Weak<ClientState>>> = Mutex::new(Vec::new());

fn registry() -> &'static RwLock<HashMap<String, SharedFx>> {
    REGISTRY.get_or_init(|| RwLock::new(HashMap::new()))
}

#[derive(Default)]
struct ClientState {
    waker: Mutex<Option<Waker>>,
    seen: AtomicU64,
}

/// Per-window watcher notified whenever a runtime effect is installed or uninstalled via
/// [`install`], [`install_fn`], or [`uninstall`].
pub struct FxClient(Arc<ClientState>);

impl Default for FxClient {
    fn default() -> Self {
        let state = Arc::new(ClientState::default());
        state.seen.store(GENERATION.load(Ordering::Acquire), Ordering::Relaxed);
        if let Ok(mut list) = CLIENTS.lock() {
            list.retain(|c| c.strong_count() > 0);
            list.push(Arc::downgrade(&state));
        }
        Self(state)
    }
}

impl FxClient {
    /// Creates a new watcher synced to the current [`generation`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a window [`Waker`] invoked whenever runtime effect registrations change.
    pub fn set_waker(&self, waker: Waker) {
        if let Ok(mut slot) = self.0.waker.lock() {
            *slot = Some(waker);
        }
    }

    /// Returns `true` once after any runtime effect install or uninstall since the last call.
    pub fn changed(&self) -> bool {
        let now = GENERATION.load(Ordering::Acquire);
        self.0.seen.swap(now, Ordering::AcqRel) != now
    }
}

fn notify_clients() {
    GENERATION.fetch_add(1, Ordering::Release);
    let clients: Vec<Arc<ClientState>> = CLIENTS
        .lock()
        .map(|list| list.iter().filter_map(Weak::upgrade).collect())
        .unwrap_or_default();
    for client in clients {
        let waker = client.waker.lock().ok().and_then(|w| w.clone());
        if let Some(w) = waker {
            w();
        }
    }
}

/// Monotonic generation bumped on every [`install`], [`install_fn`], or [`uninstall`].
#[inline]
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Installs a non-generic runtime effect under `name` (replacing any prior entry), bumps
/// [`generation`], and wakes registered [`FxClient`]s.
pub fn install(name: impl Into<String>, effect: impl Fn(El) -> El + Send + Sync + 'static) {
    let key = name.into();
    if let Ok(mut map) = registry().write() {
        map.insert(key, Arc::new(effect));
        ACTIVE_COUNT.store(map.len(), Ordering::Release);
    }
    notify_clients();
}

/// Convenience wrapper around [`install`] accepting a plain non-generic [`FxFn`] (`fn(El) -> El`).
pub fn install_fn(name: impl Into<String>, effect: FxFn) {
    install(name, effect);
}

/// Removes the runtime effect installed under `name`, returning `true` if one was present.
pub fn uninstall(name: &str) -> bool {
    let removed = registry()
        .write()
        .ok()
        .is_some_and(|mut map| {
            let had = map.remove(name).is_some();
            ACTIVE_COUNT.store(map.len(), Ordering::Release);
            had
        });
    if removed {
        notify_clients();
    }
    removed
}

/// Whether a runtime effect is currently installed under `name`.
pub fn is_installed(name: &str) -> bool {
    if ACTIVE_COUNT.load(Ordering::Acquire) == 0 {
        return false;
    }
    registry()
        .read()
        .ok()
        .is_some_and(|map| map.contains_key(name))
}

/// Applies the runtime effect installed under `name`, or returns `el` unchanged when not yet
/// installed.
pub fn apply(name: &str, el: El) -> El {
    if ACTIVE_COUNT.load(Ordering::Acquire) == 0 {
        return el;
    }
    let effect = registry()
        .read()
        .ok()
        .and_then(|map| map.get(name).cloned());
    match effect {
        Some(f) => f(el),
        None => el,
    }
}

#[cfg(test)]
#[path = "fx_tests.rs"]
mod tests;