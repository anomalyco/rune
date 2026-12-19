//! Bounded, 100%-safe thread-local cache for stateless (zero-sized, non-drop) handler closures.
//!
//! Repeatedly constructing elements with non-capturing closures such as
//! `.on_press(|_: &mut S| ...)` or `.on_drawn_layout_tx(|_: &mut S, _, tx| ...)` otherwise
//! allocates a fresh `Rc<dyn Fn(...)>` control block every build even though the closure carries
//! zero runtime state. Caching those `Rc`s by `(Marker, S, F)` eliminates the repeated heap
//! allocation and makes `Rc::ptr_eq` hold across identical builds while keeping every distinct
//! wrapper shape (for example [`TxHandler::new`](super::TxHandler::new) vs
//! [`TxHandler::try_new`](super::TxHandler::try_new)) disjoint.
//!
//! Each cache keeps a 4-slot inline MRU probed by [`TypeId`] equality (zero hashing and zero map
//! allocation when a thread uses four or fewer distinct handlers) backed by an [`FxHashMap`]
//! capped at [`MAX_CACHE_LEN`] total entries. All TLS accesses use `try_with` and
//! `try_borrow_mut` with a direct-allocation fallback so TLS teardown or re-entrancy can never
//! panic. A single per-thread [`rune_core::rest_hooks::register_thread_rest_hook`] callback
//! drains both caches (and frees their overflow map capacity) back to `0 B` on idle `rest()`.

use std::any::TypeId;
use std::cell::{Cell, RefCell};
use rune_core::tls::LocalKey;

use rune_core::fx::{FxBuildHasher, FxHashMap};

use crate::el::{LayoutTxFn, PressFn};

/// Inline MRU slots checked by [`TypeId`] equality before consulting the overflow map.
pub(crate) const MRU_LEN: usize = 4;

/// Maximum distinct `(Marker, S, F)` entries retained per thread-local cache (including inline
/// MRU slots). When full, uncached keys fall back to fresh allocation without growing unbounded.
pub(crate) const MAX_CACHE_LEN: usize = 256;

/// Wrapper marker for [`IntoPressHandler`](super::IntoPressHandler) (`Fn(&mut S)`).
pub(crate) struct PressStateOnly;

/// Wrapper marker for [`TxHandler::new`](super::TxHandler::new) (`downcast::<S>`).
pub(crate) struct PressTx;

/// Wrapper marker for [`TxHandler::try_new`](super::TxHandler::try_new) (`cast::<S>`).
pub(crate) struct PressTryTx;

/// Wrapper marker for [`El::on_drawn_layout_tx`](crate::El::on_drawn_layout_tx).
pub(crate) struct LayoutTx;

/// Two-tier MRU + bounded overflow map whose key sets stay strictly disjoint.
struct ZstCache<V> {
    mru: [Option<(TypeId, V)>; MRU_LEN],
    overflow: FxHashMap<TypeId, V>,
}

impl<V: Clone> ZstCache<V> {
    const fn new() -> Self {
        Self {
            mru: [const { None }; MRU_LEN],
            overflow: FxHashMap::with_hasher(FxBuildHasher),
        }
    }

    #[inline]
    fn get(&mut self, key: TypeId) -> Option<V> {
        for i in 0..MRU_LEN {
            if let Some((k, val)) = &self.mru[i]
                && *k == key
            {
                let hit = val.clone();
                if i != 0 {
                    self.mru[..=i].rotate_right(1);
                }
                return Some(hit);
            }
        }
        if self.overflow.is_empty() {
            return None;
        }
        self.get_overflow(key)
    }

    #[inline(never)]
    fn get_overflow(&mut self, key: TypeId) -> Option<V> {
        let val = self.overflow.remove(&key)?;
        let hit = val.clone();
        self.mru.rotate_right(1);
        if let Some((ev_k, ev_val)) = self.mru[0].replace((key, val)) {
            self.overflow.insert(ev_k, ev_val);
        }
        Some(hit)
    }

    /// Inserts `(key, val)` if absent and under [`MAX_CACHE_LEN`]; returns `Some(val)` when
    /// skipped so the caller can drop it outside the `RefCell` borrow.
    fn insert(&mut self, key: TypeId, val: V) -> Option<V> {
        if self
            .mru
            .iter()
            .any(|slot| matches!(slot, Some((k, _)) if *k == key))
            || self.overflow.contains_key(&key)
        {
            return Some(val);
        }
        if let Some(empty) = self.mru.iter().position(Option::is_none) {
            self.mru[empty] = Some((key, val));
            self.mru[..=empty].rotate_right(1);
            return None;
        }
        if self.overflow.len() >= MAX_CACHE_LEN - MRU_LEN {
            return Some(val);
        }
        self.mru.rotate_right(1);
        if let Some((ev_k, ev_val)) = self.mru[0].replace((key, val)) {
            self.overflow.insert(ev_k, ev_val);
        }
        None
    }

    fn clear(&mut self) -> ([Option<(TypeId, V)>; MRU_LEN], FxHashMap<TypeId, V>) {
        (
            std::mem::replace(&mut self.mru, [const { None }; MRU_LEN]),
            std::mem::take(&mut self.overflow),
        )
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.mru.iter().flatten().count() + self.overflow.len()
    }
}

rune_core::tls::thread_local! {
    static PRESS_CACHE: RefCell<ZstCache<PressFn>> = const { RefCell::new(ZstCache::new()) };
    static LAYOUT_TX_CACHE: RefCell<ZstCache<LayoutTxFn>> = const { RefCell::new(ZstCache::new()) };
    static REST_HOOK_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

#[inline(never)]
fn get_cached<V: Clone + 'static>(
    slot: &'static LocalKey<RefCell<ZstCache<V>>>,
    key: TypeId,
) -> Option<V> {
    slot.try_with(|cell| cell.try_borrow_mut().ok()?.get(key))
        .ok()
        .flatten()
}

#[cold]
#[inline(never)]
fn insert_cold<V: Clone + 'static>(
    slot: &'static LocalKey<RefCell<ZstCache<V>>>,
    key: TypeId,
    val: V,
) {
    let mut need_hook = false;
    let mut val = Some(val);
    slot.try_with(|cell| {
        if let Ok(mut cache) = cell.try_borrow_mut()
            && let Some(item) = val.take()
        {
            val = cache.insert(key, item);
            if val.is_none() {
                need_hook = true;
            }
        }
    })
    .ok();
    drop(val);
    if need_hook {
        register_rest_hook_once();
    }
}

#[cold]
#[inline(never)]
fn register_rest_hook_once() {
    let should_register = REST_HOOK_REGISTERED
        .try_with(|flag| !flag.replace(true))
        .unwrap_or(false);
    if should_register {
        rune_core::rest_hooks::register_thread_rest_hook(clear_caches);
    }
}

fn clear_slot<V: Clone + 'static>(slot: &'static LocalKey<RefCell<ZstCache<V>>>) {
    let drained = slot
        .try_with(|cell| cell.try_borrow_mut().ok().map(|mut cache| cache.clear()))
        .ok()
        .flatten();
    drop(drained);
}

/// Drains both thread-local ZST handler caches and frees overflow map capacity back to `0 B`.
pub(crate) fn clear_caches() {
    clear_slot(&PRESS_CACHE);
    clear_slot(&LAYOUT_TX_CACHE);
}

#[inline]
fn cached_in<Tag: 'static, S: 'static, F: 'static, V: Clone + 'static>(
    slot: &'static LocalKey<RefCell<ZstCache<V>>>,
    f: F,
    init: impl FnOnce(F) -> V,
) -> V {
    if const { std::mem::size_of::<F>() == 0 && !std::mem::needs_drop::<F>() } {
        let key = TypeId::of::<(Tag, S, F)>();
        if let Some(hit) = get_cached(slot, key) {
            return hit;
        }
        let val = init(f);
        insert_cold(slot, key, val.clone());
        val
    } else {
        init(f)
    }
}

/// Returns a cached [`PressFn`] when `F` is a zero-sized, non-drop type keyed by `(Tag, S, F)`,
/// or constructs a fresh one via `init`.
#[inline]
pub(crate) fn cached_press<Tag: 'static, S: 'static, F: 'static>(
    f: F,
    init: impl FnOnce(F) -> PressFn,
) -> PressFn {
    cached_in::<Tag, S, F, PressFn>(&PRESS_CACHE, f, init)
}

/// Returns a cached [`LayoutTxFn`] when `F` is a zero-sized, non-drop type keyed by
/// `(Tag, S, F)`, or constructs a fresh one via `init`.
#[inline]
pub(crate) fn cached_layout_tx<Tag: 'static, S: 'static, F: 'static>(
    f: F,
    init: impl FnOnce(F) -> LayoutTxFn,
) -> LayoutTxFn {
    cached_in::<Tag, S, F, LayoutTxFn>(&LAYOUT_TX_CACHE, f, init)
}

/// Builds (and caches when stateless) the [`LayoutTxFn`] for
/// [`El::on_drawn_layout_tx`](crate::El::on_drawn_layout_tx).
#[inline]
pub(crate) fn cached_drawn_layout_tx<
    S: 'static,
    F: Fn(&mut S, [f32; 4], &mut crate::el::Tx) + 'static,
>(
    f: F,
) -> LayoutTxFn {
    cached_layout_tx::<LayoutTx, S, F>(f, |f| -> LayoutTxFn {
        std::rc::Rc::new(move |s, r, tx| f(crate::states::downcast::<S>(s), r, tx))
    })
}

#[cfg(test)]
pub(super) fn press_cache_stats() -> (usize, usize) {
    PRESS_CACHE
        .try_with(|cell| {
            cell.try_borrow()
                .map_or((0, 0), |c| (c.len(), c.overflow.capacity()))
        })
        .unwrap_or((0, 0))
}

#[cfg(test)]
pub(super) fn layout_tx_cache_stats() -> (usize, usize) {
    LAYOUT_TX_CACHE
        .try_with(|cell| {
            cell.try_borrow()
                .map_or((0, 0), |c| (c.len(), c.overflow.capacity()))
        })
        .unwrap_or((0, 0))
}

#[cfg(test)]
pub(super) fn with_press_cache_borrowed<R>(f: impl FnOnce() -> R) -> R {
    PRESS_CACHE.with(|cell| {
        let _guard = cell.borrow_mut();
        f()
    })
}
