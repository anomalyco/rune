//! Shared, bounded XKB compose-table cache and per-surface compose slot for Wayland
//! layer-shell overlays. Compiles each locale's Compose file once off the UI thread and
//! hands each surface its own lightweight `xkb::compose::State` referencing the cached table.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::ffi::OsStr;
#[cfg(any(test, feature = "test-hooks"))]
use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

use super::xkb::{self, compose};

use crate::platform::layer_shell_machine::compose_cache::{
    Compiled, ComposePool, Lookup, MAX_LOCALES, compile_for_locale,
};
use crate::platform::layer_shell_machine::keyboard;

#[cfg(any(test, feature = "test-hooks"))]
#[derive(Clone)]
struct CompileCounter(Arc<AtomicUsize>);

#[cfg(any(test, feature = "test-hooks"))]
impl CompileCounter {
    fn new() -> Self { Self(Arc::new(AtomicUsize::new(0))) }
    fn record(&self) { self.0.fetch_add(1, Ordering::Relaxed); }
    fn count(&self) -> usize { self.0.load(Ordering::Relaxed) }
}

#[cfg(not(any(test, feature = "test-hooks")))]
#[derive(Clone)]
struct CompileCounter;

#[cfg(not(any(test, feature = "test-hooks")))]
impl CompileCounter {
    fn new() -> Self { Self }
    fn record(&self) {}
}

struct ThreadPool {
    pool: ComposePool<compose::Table, compose::OwnedSendTable>,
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

fn worker_for(
    counter: CompileCounter,
) -> impl FnOnce(&str, bool) -> Compiled<compose::OwnedSendTable> + Send + 'static {
    move |locale, try_c| {
        compile_for_locale(locale, try_c, |loc| {
            counter.record();
            compose::OwnedSendTable::new_from_locale(OsStr::new(loc))
        })
    }
}

fn into_table(sent: compose::OwnedSendTable) -> compose::Table { sent.into_table() }
fn state_from(table: Option<compose::Table>) -> Option<compose::State> {
    table.and_then(|t| compose::State::new(&t))
}

/// Starts compiling the current locale's XKB compose table off the UI thread when not cached.
#[doc(hidden)] pub fn warm() { warm_locale(&current_locale()); }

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
#[doc(hidden)] pub enum Slot { #[default] None, Pending(String), Ready(compose::State), Unavailable }

impl Slot {
    #[doc(hidden)] pub fn on_keymap(&mut self, has_xkb: bool) {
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

    #[doc(hidden)] pub fn is_composing(&self) -> bool {
        matches!(self, Slot::Ready(c) if c.status() == compose::Status::Composing)
    }
    #[doc(hidden)] pub fn reset(&mut self) { if let Slot::Ready(c) = self { c.reset(); } }
    #[doc(hidden)] pub fn clear(&mut self) { *self = Slot::None; }

    #[doc(hidden)] pub fn for_key(&mut self, action: keyboard::ComposeAction) -> Option<&mut compose::State> {
        if action == keyboard::ComposeAction::Feed && let Slot::Pending(locale) = self {
            let locale = std::mem::take(locale);
            *self = match wait_state(&locale) { Some(s) => Slot::Ready(s), None => Slot::Unavailable };
        }
        match self { Slot::Ready(c) => Some(c), _ => None }
    }
}

#[cfg(any(test, feature = "test-hooks"))] #[doc(hidden)] pub fn table_compilations() -> usize { POOL.with(|c| c.borrow().compiles.count()) }
#[cfg(any(test, feature = "test-hooks"))] #[doc(hidden)] pub fn state_for_locale(locale: &str) -> Option<compose::State> { wait_state(locale) }
#[cfg(any(test, feature = "test-hooks"))] #[doc(hidden)] pub fn warm_for_test(locale: &str) { warm_locale(locale); }
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn clear_cache_for_test() {
    POOL.with(|c| {
        let mut state = c.borrow_mut();
        state.pool.clear();
        state.compiles = CompileCounter::new();
    });
}