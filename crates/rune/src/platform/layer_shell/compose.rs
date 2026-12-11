//! Shared, bounded XKB compose-table cache and per-surface compose slot for Wayland
//! layer-shell overlays. Compiles each locale's Compose file once off the UI thread and
//! hands each surface its own lightweight `xkb::compose::State` referencing the cached table.

use std::cell::RefCell;
use std::ffi::OsStr;
#[cfg(test)]
use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

use super::xkb::{self, compose};

use crate::platform::layer_shell_machine::compose_cache::{
    Compiled, ComposePool, Lookup, MAX_LOCALES, compile_for_locale,
};
use crate::platform::layer_shell_machine::keyboard;

/// Uniquely owned compiled XKB compose table moved once from a worker to the UI thread.
struct SendTable(compose::Table);

// SAFETY: libxkbcommon's reference counts are not atomic, so a table may move between threads
// only while one handle owns it. The worker makes its own context, compiles the table and drops
// its context handle, leaving the table the only owner of both; no clone or `compose::State`
// exists until the UI thread unwraps it into its thread-local cache.
#[allow(unsafe_code)]
unsafe impl Send for SendTable {}

#[cfg(test)]
#[derive(Clone)]
struct CompileCounter(Arc<AtomicUsize>);

#[cfg(test)]
impl CompileCounter {
    fn new() -> Self { Self(Arc::new(AtomicUsize::new(0))) }
    fn record(&self) { self.0.fetch_add(1, Ordering::Relaxed); }
    fn count(&self) -> usize { self.0.load(Ordering::Relaxed) }
}

#[cfg(not(test))]
#[derive(Clone)]
struct CompileCounter;

#[cfg(not(test))]
impl CompileCounter {
    fn new() -> Self { Self }
    fn record(&self) {}
}

struct ThreadPool {
    pool: ComposePool<compose::Table, SendTable>,
    compiles: CompileCounter,
}

impl ThreadPool {
    fn new() -> Self { Self { pool: ComposePool::new(MAX_LOCALES), compiles: CompileCounter::new() } }
}

thread_local! {
    static POOL: RefCell<ThreadPool> = RefCell::new(ThreadPool::new());
}

fn current_locale() -> String { keyboard::compose_locale(crate::env::var) }

fn compile_table(locale: &str, counter: &CompileCounter) -> Option<compose::Table> {
    counter.record();
    let context = xkb::Context::new()?;
    compose::Table::new_from_locale(&context, OsStr::new(locale))
}

fn worker_for(counter: CompileCounter) -> impl FnOnce(&str, bool) -> Compiled<SendTable> + Send + 'static {
    move |locale, try_c| compile_for_locale(locale, try_c, |loc| compile_table(loc, &counter).map(SendTable))
}

fn into_table(sent: SendTable) -> compose::Table { sent.0 }
fn state_from(table: Option<compose::Table>) -> Option<compose::State> {
    table.and_then(|t| compose::State::new(&t))
}

/// Starts compiling the current locale's XKB compose table off the UI thread when not cached.
pub(super) fn warm() { warm_locale(&current_locale()); }

fn warm_locale(locale: &str) {
    POOL.with(|cell| {
        let ThreadPool { pool, compiles } = &mut *cell.borrow_mut();
        let _ = pool.warm(locale, into_table, worker_for(compiles.clone()));
    });
}

fn try_state(locale: &str) -> Lookup<compose::State> {
    POOL.with(|cell| {
        let ThreadPool { pool, compiles } = &mut *cell.borrow_mut();
        match pool.try_get(locale, into_table, worker_for(compiles.clone()), |loc| compile_table(loc, compiles)) {
            Lookup::Ready(table) => Lookup::Ready(state_from(table)),
            Lookup::Pending => Lookup::Pending,
        }
    })
}

fn wait_state(locale: &str) -> Option<compose::State> {
    POOL.with(|cell| {
        let ThreadPool { pool, compiles } = &mut *cell.borrow_mut();
        state_from(pool.wait(locale, into_table, |loc| compile_table(loc, compiles)))
    })
}

/// Per-surface XKB compose slot: avoids blocking `wl_keyboard.keymap` during the first show's
/// background compile, attaching a `compose::State` once ready or on the first composed key.
#[derive(Default)]
pub(super) enum Slot { #[default] None, Pending(String), Ready(compose::State), Unavailable }

impl Slot {
    pub(super) fn on_keymap(&mut self, has_xkb: bool) {
        match self {
            Slot::Ready(compose) => compose.reset(),
            Slot::Unavailable => {}
            Slot::None | Slot::Pending(_) if has_xkb => {
                let locale = match self { Slot::Pending(loc) => loc.clone(), _ => current_locale() };
                *self = match try_state(&locale) {
                    Lookup::Ready(Some(state)) => Slot::Ready(state),
                    Lookup::Ready(None) => Slot::Unavailable,
                    Lookup::Pending => Slot::Pending(locale),
                };
            }
            Slot::None | Slot::Pending(_) => {}
        }
    }

    pub(super) fn is_composing(&self) -> bool {
        matches!(self, Slot::Ready(c) if c.status() == compose::Status::Composing)
    }
    pub(super) fn reset(&mut self) { if let Slot::Ready(c) = self { c.reset(); } }
    pub(super) fn clear(&mut self) { *self = Slot::None; }

    pub(super) fn for_key(&mut self, action: keyboard::ComposeAction) -> Option<&mut compose::State> {
        if action == keyboard::ComposeAction::Feed && let Slot::Pending(locale) = self {
            let locale = std::mem::take(locale);
            *self = match wait_state(&locale) { Some(s) => Slot::Ready(s), None => Slot::Unavailable };
        }
        match self { Slot::Ready(c) => Some(c), _ => None }
    }
}

#[cfg(test)] pub(super) fn table_compilations() -> usize { POOL.with(|c| c.borrow().compiles.count()) }
#[cfg(test)] pub(super) fn state_for_locale(locale: &str) -> Option<compose::State> { wait_state(locale) }
#[cfg(test)] pub(super) fn warm_for_test(locale: &str) { warm_locale(locale); }
#[cfg(test)]
pub(super) fn clear_cache_for_test() {
    POOL.with(|c| {
        let mut state = c.borrow_mut();
        state.pool.clear();
        state.compiles = CompileCounter::new();
    });
}
