//! Packed 8-byte cold slot ([`VisualColdSlot`]) backing both [`VisualBox`] and [`VisualCold`] on
//! [`Visual`](crate::el::Visual) so `Visual` stays 32 bytes (down from 40 B) with zero heap
//! allocations on plain elements (`fill` / `radius` / `opacity` only).

use std::cell::RefCell;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use crate::cold::{Cold, Empty};
use crate::color::Color;
use crate::el::{VisualCold, VisualRare, VisualRareExtra};

/// Border, hover and press colours and per-corner radii: interactive boxes set them, most
/// boxes don't, so they wait inside [`VisualExtra`].
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct VisualBox {
    pub border: Color,
    #[doc(hidden)] pub hover: Color,
    pub press: Color,
    /// Per-corner radii `[tl, tr, br, bl]`, read when `Visual::radius` is NaN.
    #[doc(hidden)] pub corners: [f32; 4],
    pub border_width: f32,
}

impl VisualBox {
    #[doc(hidden)] pub const EMPTY: &'static Self = &VisualBox {
        border: Color::TRANSPARENT,
        hover: Color::TRANSPARENT,
        press: Color::TRANSPARENT,
        corners: [0.0; 4],
        border_width: 0.0,
    };
}

/// Combined cold payload behind [`VisualColdSlot`]: keeps `VisualBox` inline while leaving
/// [`VisualCold`] unallocated for boxes that only set borders, hover/press fills, or per-corner
/// radii.
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct VisualExtra {
    pub box_paint: VisualBox,
    #[doc(hidden)] pub cold: Cold<VisualCold>,
}

/// Shared `rune.el.pool` heap-breakdown gauge for bounded thread-local `Rc` cold pools in
/// `rune-el` (summed with `ElPool`'s `rune.el.pool` gauge by `rune-perf-monitor` without touching
/// `ElPool`'s private lease).
pub(crate) static COLD_POOL_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.el.pool");

/// Warm floor kept per cold `Rc` pool on active `trim_unused` (`register_thread_trim_hook`),
/// matching `Handlers` and `NodeExtraPool`.
pub(crate) const COLD_POOL_TRIM_KEEP: usize = 64;

/// Maximum recycled `Rc<VisualExtra>` allocations retained in TLS (`80 B` payload + `16 B` `Rc`
/// header + `8 B` `Vec` slot = `104 B`, `<= 208 KiB` on 64-bit; drained to `0 B` on idle `rest()`).
const MAX_VISUAL_EXTRA_POOL_LEN: usize = 2_048;

/// Maximum recycled `Rc<VisualRare>` allocations retained in TLS (`<= 144 B` payload + `16 B` `Rc`
/// header + `8 B` `Vec` slot = `<= 168 B`, `<= 168 KiB` on 64-bit; drained to `0 B` on idle
/// `rest()`).
pub(crate) const MAX_VISUAL_RARE_POOL_LEN: usize = 1_024;

/// Bounded thread-local pool of pre-cleared `Rc<T>` allocations whose retained heap bytes are
/// leased on a shared [`procwatch::Gauge`].
///
/// Callers must reject shared/secure values and reset every inner field strictly **outside** any
/// `RefCell` borrow before calling [`Self::push`], and drop every returned `Rc<T>` or `Vec<Rc<T>>`
/// outside the borrow as well.
pub(crate) struct ColdRcPool<T> {
    items: Vec<Rc<T>>,
    hooks_registered: bool,
    lease: procwatch::Lease,
}

impl<T> ColdRcPool<T> {
    #[inline]
    pub(crate) const fn new(gauge: &'static procwatch::Gauge) -> Self {
        Self { items: Vec::new(), hooks_registered: false, lease: procwatch::Lease::empty(gauge) }
    }

    #[inline]
    pub(crate) fn retained_bytes(&self) -> usize {
        let rc_bytes = size_of::<T>().saturating_add(2 * size_of::<usize>());
        self.items
            .len()
            .saturating_mul(rc_bytes)
            .saturating_add(self.items.capacity().saturating_mul(size_of::<Rc<T>>()))
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.lease.set(self.retained_bytes());
        }
    }

    #[inline]
    pub(crate) fn pop(&mut self) -> Option<Rc<T>> {
        let rc = self.items.pop()?;
        self.sync_gauge();
        Some(rc)
    }

    #[inline]
    pub(crate) fn push(&mut self, rc: Rc<T>, max_len: usize) -> Option<Rc<T>> {
        if self.items.len() < max_len {
            self.items.push(rc);
            self.sync_gauge();
            None
        } else {
            Some(rc)
        }
    }

    #[inline]
    pub(crate) fn take_needs_hook_registration(&mut self) -> bool {
        if self.hooks_registered {
            false
        } else {
            self.hooks_registered = true;
            true
        }
    }

    pub(crate) fn trim(&mut self, keep: usize) -> Vec<Rc<T>> {
        let excess = if self.items.len() > keep { self.items.split_off(keep) } else { Vec::new() };
        if self.items.capacity() > keep.saturating_mul(2) {
            self.items.shrink_to(keep);
        }
        self.sync_gauge();
        excess
    }

    pub(crate) fn clear(&mut self) -> Vec<Rc<T>> {
        let drained = std::mem::take(&mut self.items);
        self.sync_gauge();
        drained
    }
}

#[inline]
pub(crate) fn pop_cold_rc<T: 'static>(
    key: &'static rune_core::tls::LocalKey<RefCell<ColdRcPool<T>>>,
) -> Option<Rc<T>> {
    key.try_with(|cell| cell.try_borrow_mut().ok()?.pop()).ok().flatten()
}

/// Parks a pre-cleared `Rc<T>` in `key` up to `max_len`, registering `rest_hook` and `trim_hook`
/// once per thread on first recycle, and dropping any rejected `Rc<T>` outside the `RefCell`
/// borrow.
#[inline]
pub(crate) fn park_cold_rc<T: 'static>(
    key: &'static rune_core::tls::LocalKey<RefCell<ColdRcPool<T>>>,
    rc: Rc<T>,
    max_len: usize,
    rest_hook: fn(),
    trim_hook: fn(),
) {
    let mut need_hooks = false;
    let mut rc = Some(rc);
    key.try_with(|cell| {
        if let Ok(mut pool) = cell.try_borrow_mut() {
            need_hooks = pool.take_needs_hook_registration();
            if let Some(item) = rc.take() {
                rc = pool.push(item, max_len);
            }
        }
    })
    .ok();
    drop(rc);
    if need_hooks {
        register_cold_hooks_cold(rest_hook, trim_hook);
    }
}

#[cold]
#[inline(never)]
fn register_cold_hooks_cold(rest_hook: fn(), trim_hook: fn()) {
    rune_core::rest_hooks::register_thread_rest_hook(rest_hook);
    rune_core::rest_hooks::register_thread_trim_hook(trim_hook);
}

pub(crate) fn trim_cold_rc_pool<T: 'static>(
    key: &'static rune_core::tls::LocalKey<RefCell<ColdRcPool<T>>>,
) {
    let drained = key
        .try_with(|cell| cell.try_borrow_mut().ok().map(|mut p| p.trim(COLD_POOL_TRIM_KEEP)))
        .ok()
        .flatten();
    drop(drained);
}

pub(crate) fn clear_cold_rc_pool<T: 'static>(
    key: &'static rune_core::tls::LocalKey<RefCell<ColdRcPool<T>>>,
) {
    let drained =
        key.try_with(|cell| cell.try_borrow_mut().ok().map(|mut p| p.clear())).ok().flatten();
    drop(drained);
}

#[cfg(test)]
pub(crate) fn cold_rc_pool_stats<T: 'static>(
    key: &'static rune_core::tls::LocalKey<RefCell<ColdRcPool<T>>>,
) -> (usize, usize, usize) {
    key.try_with(|cell| {
        cell.try_borrow().map_or((0, 0, 0), |p| (p.items.len(), p.retained_bytes(), p.lease.bytes()))
    })
    .unwrap_or((0, 0, 0))
}

rune_core::tls::thread_local! {
    static VISUAL_EXTRA_POOL: RefCell<ColdRcPool<VisualExtra>> =
        const { RefCell::new(ColdRcPool::new(&COLD_POOL_GAUGE)) };
    static VISUAL_RARE_POOL: RefCell<ColdRcPool<VisualRare>> =
        const { RefCell::new(ColdRcPool::new(&COLD_POOL_GAUGE)) };
}

fn clear_visual_extra_pool() {
    clear_cold_rc_pool(&VISUAL_EXTRA_POOL);
}

fn trim_visual_extra_pool() {
    trim_cold_rc_pool(&VISUAL_EXTRA_POOL);
}

pub(crate) fn clear_visual_rare_pool() {
    clear_cold_rc_pool(&VISUAL_RARE_POOL);
}

fn trim_visual_rare_pool() {
    trim_cold_rc_pool(&VISUAL_RARE_POOL);
}

#[inline]
pub(crate) fn alloc_visual_rare_rc() -> Rc<VisualRare> {
    pop_cold_rc(&VISUAL_RARE_POOL).unwrap_or_else(|| Rc::new(VisualRare::EMPTY.clone()))
}

pub(crate) fn recycle_visual_rare_rc(mut rc: Rc<VisualRare>) {
    let Some(slot) = Rc::get_mut(&mut rc) else {
        return;
    };
    // Reset strictly outside any TLS borrow so nested `Drop`s (e.g. `extra`) never re-enter.
    *slot = VisualRare::EMPTY.clone();
    park_cold_rc(
        &VISUAL_RARE_POOL,
        rc,
        MAX_VISUAL_RARE_POOL_LEN,
        clear_visual_rare_pool,
        trim_visual_rare_pool,
    );
}

#[cfg(test)]
pub(crate) fn visual_rare_pool_stats() -> (usize, usize, usize) {
    cold_rc_pool_stats(&VISUAL_RARE_POOL)
}
impl Empty for VisualExtra {
    const EMPTY: &'static Self = &VisualExtra {
        box_paint: VisualBox {
            border: Color::TRANSPARENT,
            hover: Color::TRANSPARENT,
            press: Color::TRANSPARENT,
            corners: [0.0; 4],
            border_width: 0.0,
        },
        cold: Cold::NONE,
    };

    const RECYCLES: bool = true;

    #[inline]
    fn alloc_cold_rc() -> Rc<Self> {
        pop_cold_rc(&VISUAL_EXTRA_POOL).unwrap_or_else(|| Rc::new(Self::EMPTY.clone()))
    }

    #[inline]
    fn recycle_cold_rc(mut rc: Rc<Self>) {
        let Some(slot) = Rc::get_mut(&mut rc) else {
            return;
        };
        *slot = Self::EMPTY.clone();
        park_cold_rc(
            &VISUAL_EXTRA_POOL,
            rc,
            MAX_VISUAL_EXTRA_POOL_LEN,
            clear_visual_extra_pool,
            trim_visual_extra_pool,
        );
    }

    #[inline(never)]
    fn drop_cold_rc(rc: Rc<Self>) {
        if Rc::strong_count(&rc) == 1 && Rc::weak_count(&rc) == 0 {
            Self::recycle_cold_rc(rc);
        }
    }

    #[cold]
    #[inline(never)]
    fn make_mut_slow(rc: &mut Rc<Self>) -> &mut Self {
        Rc::make_mut(rc)
    }
}

/// 8-byte slot on [`Visual`](crate::el::Visual) unifying `box_paint` and [`VisualCold`] behind
/// one `Cold<VisualExtra>` while preserving `Cold<VisualCold>`'s read/write API.
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct VisualColdSlot(#[doc(hidden)] pub Cold<VisualExtra>);

impl VisualColdSlot {
    #[doc(hidden)] pub const NONE: Self = Self(Cold::NONE);

    /// True when [`VisualCold`] itself has not been allocated (even if `box_paint` was set).
    #[inline(always)]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.0.get().is_none_or(|e| e.cold.is_empty())
    }

    #[inline(always)]
    #[doc(hidden)] pub fn get(&self) -> Option<&VisualCold> {
        self.0.get().and_then(|e| e.cold.get())
    }

    /// Mutable access to an already-allocated [`VisualCold`], returning `None` without allocating
    /// or cloning a shared `VisualExtra` when `VisualCold` is absent.
    #[inline(always)]
    #[doc(hidden)] pub fn get_mut_if_some(&mut self) -> Option<&mut VisualCold> {
        if self.is_empty() {
            return None;
        }
        self.0
            .get_mut_if_some()
            .and_then(|e| e.cold.get_mut_if_some())
    }

    /// Borrowed access to an already-allocated [`VisualRare`], returning `None` without allocating.
    #[inline(always)]
    #[doc(hidden)] pub fn rare_get(&self) -> Option<&VisualRare> {
        self.get().and_then(|c| c.rare.get())
    }

    /// Mutable access to an already-allocated [`VisualRare`], returning `None` without allocating
    /// or cloning a shared `VisualExtra` / `VisualCold` when `VisualRare` is absent.
    #[inline(always)]
    #[doc(hidden)] pub fn rare_get_mut_if_some(&mut self) -> Option<&mut VisualRare> {
        self.rare_get()?;
        self.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
    }

    /// Borrowed access to an already-allocated [`VisualRareExtra`], returning `None` without
    /// allocating.
    #[inline(always)]
    #[doc(hidden)] pub fn rare_extra_get(&self) -> Option<&VisualRareExtra> {
        self.rare_get().and_then(|r| r.extra.get())
    }

    /// Mutable access to an already-allocated [`VisualRareExtra`] only when `pred` holds, returning
    /// `None` without allocating or CoW-cloning shared `VisualExtra` / `VisualCold` / `VisualRare`
    /// / `VisualRareExtra` boxes when absent or when the target field is already at its default.
    #[inline(always)]
    #[doc(hidden)] pub fn rare_extra_get_mut_if(
        &mut self,
        pred: impl FnOnce(&VisualRareExtra) -> bool,
    ) -> Option<&mut VisualRareExtra> {
        if !self.rare_extra_get().is_some_and(pred) {
            return None;
        }
        self.rare_get_mut_if_some().and_then(|r| r.extra.get_mut_if_some())
    }

    #[inline(always)]
    #[doc(hidden)] pub fn box_paint(&self) -> &VisualBox {
        self.0.get().map_or(VisualBox::EMPTY, |e| &e.box_paint)
    }

    #[inline]
    #[doc(hidden)] pub fn box_paint_mut(&mut self) -> &mut VisualBox {
        &mut self.0.box_paint
    }

    #[inline(always)]
    #[doc(hidden)] pub fn extra_get(&self) -> Option<&VisualExtra> {
        self.0.get()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn extra_strong_count(&self) -> usize {
        self.0.strong_count()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn extra_ptr_eq(a: &Self, b: &Self) -> bool {
        Cold::ptr_eq(&a.0, &b.0)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn cold_ptr_eq(a: &Self, b: &Self) -> bool {
        match (a.0.get(), b.0.get()) {
            (None, None) => true,
            (Some(x), Some(y)) => Cold::ptr_eq(&x.cold, &y.cold),
            (Some(x), None) => x.cold.is_empty(),
            (None, Some(y)) => y.cold.is_empty(),
        }
    }
}

impl Deref for VisualColdSlot {
    type Target = VisualCold;
    #[inline(always)]
    fn deref(&self) -> &VisualCold {
        self.get().unwrap_or(VisualCold::EMPTY)
    }
}

impl DerefMut for VisualColdSlot {
    #[inline]
    fn deref_mut(&mut self) -> &mut VisualCold {
        &mut self.0.cold
    }
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    #[test]
    fn visual_extra_recycles_pointer_resets_fields_and_cascades_visual_cold() {
        rune_core::rest_hooks::run_thread_rest_hooks();
        clear_visual_extra_pool();

        let (extra_addr, cold_addr) = {
            let mut slot = VisualColdSlot::NONE;
            {
                let bp = slot.box_paint_mut();
                bp.border = Color::WHITE;
                bp.hover = Color::WHITE;
                bp.press = Color::WHITE;
                bp.corners = [1.0, 2.0, 3.0, 4.0];
                bp.border_width = 2.5;
            }
            slot.clip_radius = Some(6.0);
            let ea = std::ptr::from_ref(slot.extra_get().unwrap()).addr();
            let ca = std::ptr::from_ref(slot.get().unwrap()).addr();
            (ea, ca)
        };

        let (len, retained, lease) = cold_rc_pool_stats(&VISUAL_EXTRA_POOL);
        assert_eq!(len, 1);
        assert!(retained > 0);
        if procwatch::gauges_enabled() {
            assert_eq!(lease, retained);
        }

        let mut reused = VisualColdSlot::NONE;
        reused.box_paint_mut().border_width = 1.0;
        let reused_extra = reused.extra_get().unwrap();
        assert_eq!(std::ptr::from_ref(reused_extra).addr(), extra_addr);
        assert_eq!(reused_extra.box_paint.border, Color::TRANSPARENT);
        assert_eq!(reused_extra.box_paint.hover, Color::TRANSPARENT);
        assert_eq!(reused_extra.box_paint.press, Color::TRANSPARENT);
        assert_eq!(reused_extra.box_paint.corners, [0.0; 4]);
        assert!(reused_extra.cold.is_empty());

        reused.clip_radius = Some(2.0);
        assert_eq!(std::ptr::from_ref(reused.get().unwrap()).addr(), cold_addr);
        assert_eq!(reused.clip, None);
        drop(reused);
        rune_core::rest_hooks::run_thread_rest_hooks();
    }

    #[test]
    fn visual_extra_skips_shared_enforces_cap_and_drains_on_hooks() {
        clear_visual_extra_pool();

        let mut shared: Cold<VisualExtra> = Cold::NONE;
        shared.box_paint.border_width = 3.0;
        let clone = shared.clone();
        drop(shared);
        assert_eq!(cold_rc_pool_stats(&VISUAL_EXTRA_POOL).0, 0);
        assert_eq!(clone.box_paint.border_width, 3.0);
        drop(clone);
        assert_eq!(cold_rc_pool_stats(&VISUAL_EXTRA_POOL).0, 1);
        clear_visual_extra_pool();

        let mut burst: Vec<Cold<VisualExtra>> = Vec::with_capacity(MAX_VISUAL_EXTRA_POOL_LEN + 8);
        for _ in 0..(MAX_VISUAL_EXTRA_POOL_LEN + 8) {
            let mut c: Cold<VisualExtra> = Cold::NONE;
            c.box_paint.border_width = 1.0;
            burst.push(c);
        }
        drop(burst);
        let (len, retained, lease) = cold_rc_pool_stats(&VISUAL_EXTRA_POOL);
        assert_eq!(len, MAX_VISUAL_EXTRA_POOL_LEN);
        #[cfg(target_pointer_width = "64")]
        assert!(retained <= 256 * 1024);
        if procwatch::gauges_enabled() {
            assert_eq!(lease, retained);
        }

        rune_core::rest_hooks::run_thread_trim_hooks();
        let (len, retained, lease) = cold_rc_pool_stats(&VISUAL_EXTRA_POOL);
        assert_eq!(len, COLD_POOL_TRIM_KEEP);
        if procwatch::gauges_enabled() {
            assert_eq!(lease, retained);
        }

        rune_core::rest_hooks::run_thread_rest_hooks();
        assert_eq!(cold_rc_pool_stats(&VISUAL_EXTRA_POOL), (0, 0, 0));
    }
}
