//! Packed 8-byte cold slot ([`VisualColdSlot`]) backing both [`VisualBox`] and [`VisualCold`] on
//! [`Visual`](crate::el::Visual) so `Visual` stays 32 bytes (down from 40 B) with zero heap
//! allocations on plain elements (`fill` / `radius` / `opacity` only).

use std::cell::RefCell;
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use crate::cold::{Cold, Empty};
use crate::color::Color;
use crate::el::{Shadow, VisualCold, VisualRare, VisualRareExtra};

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

    #[inline(never)]
    pub(crate) fn empty_ref() -> &'static Self {
        Self::EMPTY
    }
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
/// header + `8 B` `Vec` slot = `<= 168 B`, `<= 336 KiB` on 64-bit; trimmed to `64` on
/// `trim_unused` and drained to `0 B` on idle `rest()`).
pub(crate) const MAX_VISUAL_RARE_POOL_LEN: usize = 2_048;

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

#[cold]
#[inline(never)]
fn alloc_visual_rare_miss() -> Rc<VisualRare> {
    Rc::new(VisualRare::empty_ref().clone())
}

#[cold]
#[inline(never)]
fn alloc_visual_extra_miss() -> Rc<VisualExtra> {
    Rc::new(VisualExtra::empty_ref().clone())
}

#[inline]
pub(crate) fn alloc_visual_rare_rc() -> Rc<VisualRare> {
    pop_cold_rc(&VISUAL_RARE_POOL).unwrap_or_else(alloc_visual_rare_miss)
}

pub(crate) fn recycle_visual_rare_rc(mut rc: Rc<VisualRare>) {
    let Some(slot) = Rc::get_mut(&mut rc) else {
        return;
    };
    // Reset strictly outside any TLS borrow so nested `Drop`s (e.g. `extra`) never re-enter.
    *slot = VisualRare::empty_ref().clone();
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

    #[inline(never)]
    fn empty_ref() -> &'static Self {
        Self::EMPTY
    }

    #[inline]
    fn alloc_cold_rc() -> Rc<Self> {
        pop_cold_rc(&VISUAL_EXTRA_POOL).unwrap_or_else(alloc_visual_extra_miss)
    }

    #[inline]
    fn recycle_cold_rc(mut rc: Rc<Self>) {
        let Some(slot) = Rc::get_mut(&mut rc) else {
            return;
        };
        *slot = Self::empty_ref().clone();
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
        match self.0.get() { Some(e) => &e.box_paint, None => VisualBox::empty_ref() }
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
        match self.get() { Some(value) => value, None => VisualCold::empty_ref() }
    }
}

impl DerefMut for VisualColdSlot {
    #[inline]
    fn deref_mut(&mut self) -> &mut VisualCold {
        &mut self.0.cold
    }
}

#[derive(Clone)]
enum ShadowListRepr {
    Shared(Rc<[Shadow]>),
    Owned(Vec<Shadow>),
}

/// Copy-on-write box-shadow list stored on [`VisualRare`]: shares interned `Rc<[Shadow]>` slices
/// for repeated elevation stacks and detaches into an owned `Vec<Shadow>` on mutation.
#[derive(Clone)]
#[doc(hidden)] pub struct ShadowList(ShadowListRepr);

const _: () = assert!(size_of::<ShadowList>() == size_of::<Vec<Shadow>>());

impl ShadowList {
    /// An empty shadow list holding no heap allocation.
    #[doc(hidden)] pub const EMPTY: Self = Self(ShadowListRepr::Owned(Vec::new()));

    #[inline]
    pub(crate) fn from_shared(rc: Rc<[Shadow]>) -> Self {
        Self(ShadowListRepr::Shared(rc))
    }

    /// Returns mutable access to the backing `Vec<Shadow>`, cloning a shared interned slice into
    /// an owned vector on first mutation.
    #[inline]
    #[doc(hidden)] pub fn make_mut(&mut self) -> &mut Vec<Shadow> {
        if let ShadowListRepr::Shared(rc) = &self.0 {
            let owned = rc.to_vec();
            self.0 = ShadowListRepr::Owned(owned);
        }
        match &mut self.0 {
            ShadowListRepr::Owned(vec) => vec,
            ShadowListRepr::Shared(_) => unreachable!(),
        }
    }

    /// Appends `shadow`, detaching from a shared slice first when needed.
    #[inline]
    #[doc(hidden)] pub fn push(&mut self, shadow: Shadow) {
        self.make_mut().push(shadow);
    }

    /// Removes all shadow layers, dropping any shared reference or clearing an owned vector.
    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        match &mut self.0 {
            ShadowListRepr::Shared(_) => self.0 = ShadowListRepr::Owned(Vec::new()),
            ShadowListRepr::Owned(vec) => vec.clear(),
        }
    }

    /// Retained heap bytes owned directly by this list (shared interned slices report `0`,
    /// matching `VisualRare::hover_motion` and `VisualRare::press_motion`; cached slices are
    /// leased on `COLD_POOL_GAUGE`).
    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        match &self.0 {
            ShadowListRepr::Shared(_) => 0,
            ShadowListRepr::Owned(vec) => vec.capacity().saturating_mul(size_of::<Shadow>()),
        }
    }

    #[cfg(test)]
    fn is_shared(&self) -> bool {
        matches!(self.0, ShadowListRepr::Shared(_))
    }

    #[cfg(test)]
    fn shared_ptr_eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (ShadowListRepr::Shared(a), ShadowListRepr::Shared(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Default for ShadowList {
    #[inline]
    fn default() -> Self {
        Self::EMPTY
    }
}

impl Deref for ShadowList {
    type Target = [Shadow];
    #[inline(always)]
    fn deref(&self) -> &[Shadow] {
        match &self.0 {
            ShadowListRepr::Shared(rc) => rc,
            ShadowListRepr::Owned(vec) => vec,
        }
    }
}

impl AsRef<[Shadow]> for ShadowList {
    #[inline(always)]
    fn as_ref(&self) -> &[Shadow] {
        self
    }
}

impl<'a> IntoIterator for &'a ShadowList {
    type Item = &'a Shadow;
    type IntoIter = std::slice::Iter<'a, Shadow>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl PartialEq for ShadowList {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        if let (ShadowListRepr::Shared(a), ShadowListRepr::Shared(b)) = (&self.0, &other.0)
            && Rc::ptr_eq(a, b)
        {
            return true;
        }
        **self == **other
    }
}

impl fmt::Debug for ShadowList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

/// Number of MRU slots in each thread-local visual intern cache (`SHADOW_INTERN`,
/// `GRADIENT_INTERN`).
const INTERN_CACHE_LEN: usize = 16;

/// Maximum box-shadow layer count eligible for thread-local `Rc<[Shadow]>` interning.
pub(crate) const MAX_INTERNED_SHADOWS: usize = 8;

/// Prefix-packed, inline 16-entry MRU thread-local cache for shared immutable `Rc<T>` visual
/// payloads, leased on [`COLD_POOL_GAUGE`] and drained to `0 B` on both `trim_unused` and idle
/// `rest()`.
struct MruInternCache<T: ?Sized + 'static> {
    slots: [Option<Rc<T>>; INTERN_CACHE_LEN],
    retained: usize,
    hooks_registered: bool,
    lease: procwatch::Lease,
}

impl<T: ?Sized + 'static> MruInternCache<T> {
    const fn new() -> Self {
        Self {
            slots: [const { None }; INTERN_CACHE_LEN],
            retained: 0,
            hooks_registered: false,
            lease: procwatch::Lease::empty(&COLD_POOL_GAUGE),
        }
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.lease.set(self.retained);
        }
    }

    #[inline]
    fn take_needs_hook_registration(&mut self) -> bool {
        if self.hooks_registered {
            false
        } else {
            self.hooks_registered = true;
            true
        }
    }

    fn clear(&mut self) -> [Option<Rc<T>>; INTERN_CACHE_LEN] {
        let drained = std::mem::replace(&mut self.slots, [const { None }; INTERN_CACHE_LEN]);
        self.retained = 0;
        self.sync_gauge();
        drained
    }
}

rune_core::tls::thread_local! {
    static SHADOW_INTERN: RefCell<MruInternCache<[Shadow]>> =
        const { RefCell::new(MruInternCache::new()) };
    static GRADIENT_INTERN: RefCell<MruInternCache<[Color; 2]>> =
        const { RefCell::new(MruInternCache::new()) };
}

#[inline]
fn rc_alloc_bytes<T: ?Sized>(rc: &Rc<T>) -> usize {
    size_of_val(&**rc).saturating_add(2 * size_of::<usize>())
}

#[inline]
const fn color_bits_eq(a: Color, b: Color) -> bool {
    let Color { r: ar, g: ag, b: ab, a: aa } = a;
    let Color { r: br, g: bg, b: bb, a: ba } = b;
    ar.to_bits() == br.to_bits()
        && ag.to_bits() == bg.to_bits()
        && ab.to_bits() == bb.to_bits()
        && aa.to_bits() == ba.to_bits()
}

#[inline]
const fn shadow_bits_eq(a: &Shadow, b: &Shadow) -> bool {
    let Shadow { x: ax, y: ay, blur: ab, spread: as_, color: ac, inset: ai } = *a;
    let Shadow { x: bx, y: by, blur: bb, spread: bs, color: bc, inset: bi } = *b;
    ax.to_bits() == bx.to_bits()
        && ay.to_bits() == by.to_bits()
        && ab.to_bits() == bb.to_bits()
        && as_.to_bits() == bs.to_bits()
        && color_bits_eq(ac, bc)
        && ai == bi
}

#[inline]
fn shadows_bits_eq(a: &[Shadow], b: &[Shadow]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| shadow_bits_eq(x, y))
}

fn intern_mru<T: ?Sized + 'static>(
    key: &'static rune_core::tls::LocalKey<RefCell<MruInternCache<T>>>,
    clear_hook: fn(),
    eq: impl Fn(&T) -> bool,
    mut build: impl FnMut() -> Rc<T>,
) -> Rc<T> {
    let mut need_hooks = false;
    let mut evicted: Option<Rc<T>> = None;
    let hit = key
        .try_with(|cell| {
            let mut cache = cell.try_borrow_mut().ok()?;
            // `slots` stays prefix-packed (`Some`s before `None`s), so the first `None` ends lookup.
            for i in 0..INTERN_CACHE_LEN {
                let Some(slot) = &cache.slots[i] else {
                    break;
                };
                if eq(slot.as_ref()) {
                    let rc = Rc::clone(slot);
                    if i != 0 {
                        cache.slots[..=i].rotate_right(1);
                    }
                    return Some(rc);
                }
            }
            let rc = build();
            let added = rc_alloc_bytes(&rc);
            cache.slots.rotate_right(1);
            if let Some(old) = cache.slots[0].replace(Rc::clone(&rc)) {
                cache.retained = cache.retained.saturating_sub(rc_alloc_bytes(&old));
                evicted = Some(old);
            }
            cache.retained = cache.retained.saturating_add(added);
            cache.sync_gauge();
            need_hooks = cache.take_needs_hook_registration();
            Some(rc)
        })
        .ok()
        .flatten();
    drop(evicted);
    if need_hooks {
        register_cold_hooks_cold(clear_hook, clear_hook);
    }
    hit.unwrap_or_else(build)
}

fn clear_intern_cache<T: ?Sized + 'static>(
    key: &'static rune_core::tls::LocalKey<RefCell<MruInternCache<T>>>,
) {
    let drained = key
        .try_with(|cell| cell.try_borrow_mut().ok().map(|mut c| c.clear()))
        .ok()
        .flatten();
    drop(drained);
}

fn clear_shadow_intern() {
    clear_intern_cache(&SHADOW_INTERN);
}

fn clear_gradient_intern() {
    clear_intern_cache(&GRADIENT_INTERN);
}

/// Interns a non-empty shadow slice of length `1..=MAX_INTERNED_SHADOWS` in the calling thread's
/// 16-entry MRU cache using bit-exact float equality.
#[inline]
pub(crate) fn intern_shadows(layers: &[Shadow]) -> Rc<[Shadow]> {
    debug_assert!((1..=MAX_INTERNED_SHADOWS).contains(&layers.len()));
    intern_mru(&SHADOW_INTERN, clear_shadow_intern, |slot| shadows_bits_eq(slot, layers), || {
        Rc::from(layers)
    })
}

/// Interns a two-stop vertical gradient pair in the calling thread's 16-entry MRU cache using
/// bit-exact float equality.
#[inline]
pub(crate) fn intern_gradient(colors: [Color; 2]) -> Rc<[Color; 2]> {
    intern_mru(
        &GRADIENT_INTERN,
        clear_gradient_intern,
        |slot| color_bits_eq(slot[0], colors[0]) && color_bits_eq(slot[1], colors[1]),
        || Rc::new(colors),
    )
}

#[cfg(test)]
fn intern_cache_stats<T: ?Sized + 'static>(
    key: &'static rune_core::tls::LocalKey<RefCell<MruInternCache<T>>>,
) -> (usize, usize, usize) {
    key.try_with(|cell| {
        cell.try_borrow().map_or((0, 0, 0), |c| {
            let len = c.slots.iter().filter(|s| s.is_some()).count();
            (len, c.retained, c.lease.bytes())
        })
    })
    .unwrap_or((0, 0, 0))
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

    #[test]
    fn shadow_list_size_parity_ptr_eq_and_cow_make_mut() {
        clear_shadow_intern();
        assert_eq!(size_of::<ShadowList>(), size_of::<Vec<Shadow>>());
        assert!(ShadowList::EMPTY.is_empty());
        assert!(!ShadowList::EMPTY.is_shared());
        assert_eq!(ShadowList::EMPTY.retained_bytes(), 0);
        assert_eq!(ShadowList::EMPTY, ShadowList::default());

        let empty = crate::el::el().box_shadows_slice(&[]);
        assert!(empty.vis.cold.is_empty());

        let s1 = Shadow { x: 1.0, y: 2.0, blur: 4.0, spread: 0.0, color: Color::BLACK, inset: false };
        let s2 = Shadow { x: 0.0, y: 0.0, blur: 0.0, spread: 1.0, color: Color::WHITE, inset: true };
        let mut a = crate::el::el().box_shadows_slice(&[s1, s2]);
        let mut b = crate::el::el().box_shadows_slice(&[s1, s2]);
        assert!(a.vis.shadows.is_shared());
        assert!(b.vis.shadows.is_shared());
        assert!(a.vis.shadows.shared_ptr_eq(&b.vis.shadows));
        assert_eq!(a.vis.shadows, b.vis.shadows);
        assert_eq!(a.vis.shadows.retained_bytes(), 0);
        assert_eq!(format!("{:?}", &a.vis.shadows), format!("{:?}", &[s1, s2]));

        let manual = crate::el::el().box_shadow(s1).box_shadow(s2);
        assert!(!manual.vis.shadows.is_shared());
        assert_eq!(manual.vis.shadows, a.vis.shadows);

        let collected: Vec<Shadow> = (&a.vis.shadows).into_iter().copied().collect();
        assert_eq!(collected, vec![s1, s2]);

        a.vis.cold_mut().shadows.make_mut()[0].x = 9.0;
        assert!(!a.vis.shadows.is_shared());
        assert!(a.vis.shadows.retained_bytes() >= 2 * size_of::<Shadow>());
        assert!(b.vis.shadows.is_shared());
        assert_eq!(b.vis.shadows[0].x, 1.0);
        assert_ne!(a.vis.shadows, b.vis.shadows);

        let mut appended = b.clone().box_shadow(s1);
        assert!(!appended.vis.shadows.is_shared());
        assert_eq!(&*appended.vis.shadows, &[s1, s2, s1]);
        appended.vis.cold_mut().shadows.clear();
        assert!(appended.vis.shadows.is_empty());

        b.vis.cold_mut().shadows.clear();
        assert!(b.vis.shadows.is_empty());
        assert!(!b.vis.shadows.is_shared());

        let nine = [s1; MAX_INTERNED_SHADOWS + 1];
        let over = crate::el::el().box_shadows_slice(&nine);
        assert!(!over.vis.shadows.is_shared());
        assert_eq!(&*over.vis.shadows, &nine[..]);

        rune_core::rest_hooks::run_thread_rest_hooks();
    }

    #[test]
    fn shadow_and_gradient_intern_share_respect_bits_evict_and_drain() {
        clear_shadow_intern();
        clear_gradient_intern();
        assert_eq!(intern_cache_stats(&SHADOW_INTERN), (0, 0, 0));
        assert_eq!(intern_cache_stats(&GRADIENT_INTERN), (0, 0, 0));

        let rc_hdr = 2 * size_of::<usize>();
        let pos = Shadow { x: 0.0, y: 1.0, blur: 2.0, spread: 0.0, color: Color::BLACK, inset: false };
        let neg = Shadow { x: -0.0, ..pos };
        let nan_a = Shadow { x: f32::from_bits(0x7fc0_0001), ..pos };
        let nan_b = Shadow { x: f32::from_bits(0x7fc0_0002), ..pos };

        let r1 = intern_shadows(&[pos]);
        let r2 = intern_shadows(&[pos]);
        assert!(Rc::ptr_eq(&r1, &r2));
        let (len, ret, lease) = intern_cache_stats(&SHADOW_INTERN);
        assert_eq!(len, 1);
        assert_eq!(ret, size_of::<Shadow>() + rc_hdr);
        if procwatch::gauges_enabled() {
            assert_eq!(lease, ret);
        }
        assert!(!Rc::ptr_eq(&r1, &intern_shadows(&[neg])));
        assert!(!Rc::ptr_eq(&intern_shadows(&[nan_a]), &intern_shadows(&[nan_b])));
        assert_eq!(intern_cache_stats(&SHADOW_INTERN).0, 4);

        let g_pos = [Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }, Color::WHITE];
        let g_neg = [Color { r: -0.0, g: 0.0, b: 0.0, a: 1.0 }, Color::WHITE];
        let ga = crate::el::el().gradient(g_pos[0], g_pos[1]);
        let gb = crate::el::el().gradient(g_pos[0], g_pos[1]);
        assert!(Rc::ptr_eq(ga.vis.gradient.as_ref().unwrap(), gb.vis.gradient.as_ref().unwrap()));
        assert!(!Rc::ptr_eq(ga.vis.gradient.as_ref().unwrap(), &intern_gradient(g_neg)));
        let (glen, gret, glease) = intern_cache_stats(&GRADIENT_INTERN);
        assert_eq!(glen, 2);
        assert_eq!(gret, 2 * (size_of::<[Color; 2]>() + rc_hdr));
        if procwatch::gauges_enabled() {
            assert_eq!(glease, gret);
        }

        // Fill past 16 entries: both stay capped and an MRU hit survives LRU eviction.
        clear_shadow_intern();
        clear_gradient_intern();
        let first_sh = intern_shadows(&[Shadow { y: 100.0, ..pos }]);
        let first_gr = intern_gradient([Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 }, Color::BLACK]);
        for i in 0..(INTERN_CACHE_LEN - 1) {
            let _ = intern_shadows(&[Shadow { y: i as f32 + 1.0, ..pos }]);
            let _ = intern_gradient([Color { r: (i as f32 + 2.0) / 32.0, g: 0.0, b: 0.0, a: 1.0 }, Color::BLACK]);
        }
        assert!(Rc::ptr_eq(&first_sh, &intern_shadows(&[Shadow { y: 100.0, ..pos }])));
        assert!(Rc::ptr_eq(&first_gr, &intern_gradient([Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 }, Color::BLACK])));
        let _ = intern_shadows(&[Shadow { y: 200.0, ..pos }]);
        let _ = intern_gradient([Color { r: 0.99, g: 0.0, b: 0.0, a: 1.0 }, Color::BLACK]);
        let (slen, sret, slease) = intern_cache_stats(&SHADOW_INTERN);
        assert_eq!(slen, INTERN_CACHE_LEN);
        assert_eq!(sret, INTERN_CACHE_LEN * (size_of::<Shadow>() + rc_hdr));
        let (glen, gret, glease) = intern_cache_stats(&GRADIENT_INTERN);
        assert_eq!(glen, INTERN_CACHE_LEN);
        assert_eq!(gret, INTERN_CACHE_LEN * (size_of::<[Color; 2]>() + rc_hdr));
        if procwatch::gauges_enabled() {
            assert_eq!(slease, sret);
            assert_eq!(glease, gret);
        }
        assert!(Rc::ptr_eq(&first_sh, &intern_shadows(&[Shadow { y: 100.0, ..pos }])));
        assert!(Rc::ptr_eq(&first_gr, &intern_gradient([Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 }, Color::BLACK])));

        rune_core::rest_hooks::run_thread_trim_hooks();
        assert_eq!(intern_cache_stats(&SHADOW_INTERN), (0, 0, 0));
        assert_eq!(intern_cache_stats(&GRADIENT_INTERN), (0, 0, 0));

        let _ = intern_shadows(&[pos]);
        let _ = intern_gradient(g_pos);
        rune_core::rest_hooks::run_thread_rest_hooks();
        assert_eq!(intern_cache_stats(&SHADOW_INTERN), (0, 0, 0));
        assert_eq!(intern_cache_stats(&GRADIENT_INTERN), (0, 0, 0));
    }
}
