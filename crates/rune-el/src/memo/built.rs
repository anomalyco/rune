//! Cached subtree representation ([`Built`], [`Shared`]), placeholder expansion on [`El`],
//! and flatten-reusability and text-prekeying checks.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_core::rest_hooks::{hash_usable_cap, register_thread_rest_hook, register_thread_trim_hook};

use crate::El;
use crate::el::{ElColdSlotInner, ElFlags};

/// Reference-counted handle to a cached [`Built`] subtree stored inside
/// [`ElColdSlotInner::Memo`], allowing [`BuiltRc::placeholder`] to attach to an [`El`] with one
/// `Rc::clone` and zero heap allocations.
#[repr(transparent)]
#[derive(Clone)]
#[doc(hidden)] pub struct BuiltRc(#[doc(hidden)] pub Rc<ElColdSlotInner>);

impl BuiltRc {
    #[inline]
    #[doc(hidden)] pub fn new(built: Built) -> Self {
        Self(Rc::new(ElColdSlotInner::Memo(built)))
    }

    #[inline(always)]
    #[doc(hidden)] pub fn from_inner(rc: Rc<ElColdSlotInner>) -> Self {
        debug_assert!(matches!(*rc, ElColdSlotInner::Memo(_)));
        Self(rc)
    }

    /// The root, with its children shared rather than copied.
    // Called on every memo hit from `memo.rs`; `#[inline]` keeps it visible across codegen
    // units so callers avoid copying the `key` argument into a temporary before the call.
    #[inline]
    #[doc(hidden)] pub fn placeholder(&self, key: Option<Rc<str>>) -> El {
        if self.has_portal {
            crate::el::portal::note_portal_seen();
        }
        if self.has_overlay_target {
            crate::el::portal::note_overlay_target_seen();
        }
        let mut el = self.root.clone();
        el.key.replace_rc(key);
        if self.children.has_virtual {
            el.flags.set(ElFlags::HAS_VIRTUAL, true);
        }
        if self.has_portal {
            el.flags.set(ElFlags::HAS_PORTAL, true);
        }
        if self.has_retained {
            el.flags.set(ElFlags::HAS_RETAINED, true);
        }
        el.cold.set_memo(self.clone());
        el
    }
}

impl std::ops::Deref for BuiltRc {
    type Target = Built;

    #[inline(always)]
    fn deref(&self) -> &Built {
        match self.0.as_ref() {
            ElColdSlotInner::Memo(b) => b,
            ElColdSlotInner::Cold(_) => unreachable!("BuiltRc always holds Memo"),
        }
    }
}

mod seal;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use seal::CLOSURE_BOX_BYTES;
pub(super) use seal::explicit_child_flow;
use seal::{
    SealCtx, SealFlags, SealWorkStack, SubtreeSeal, el_is_secure, opt_box_bytes,
    seal_memo_el_with, suppress_inner_memo_extras,
};

/// The children a memo's placeholders share.
#[derive(Clone)]
#[doc(hidden)] pub struct Shared {
    pub children: Box<[El]>,
    /// Whether a focused field is among them, so an offscreen virtual row that has none isn't
    /// searched for one.
    #[doc(hidden)] pub focused_input: bool,
    /// Whether two siblings anywhere among them share a key, so the per-commit key check can
    /// skip a memo without any.
    #[doc(hidden)] pub duplicate_keys: bool,
    /// Whether any descendant uses `virtualize` or `virtual_rows`.
    #[doc(hidden)] pub has_virtual: bool,
    /// Whether any descendant carries an inline [`El::portal`] attachment.
    #[doc(hidden)] pub has_portal: bool,
    /// Whether any descendant declares an [`El::overlay_target`] host.
    #[doc(hidden)] pub has_overlay_target: bool,
    /// Whether every descendant can reuse its flattened `Node` and Taffy subtree across commits.
    #[doc(hidden)] pub reusable: bool,
    /// Whether any descendant carries a path-bound hook (`El::bind_path`), so moving the memo
    /// to a different parent path must re-flatten rather than rebasing stale handlers.
    #[doc(hidden)] pub has_path_bind: bool,
    /// Whether any descendant holds a `Pixels` / `Image` handle (`El::pixels`, `El::image_menu`,
    /// inline/pill image, or `El::pill_image`).
    #[doc(hidden)] pub has_pixels: bool,
    /// Whether any descendant holds a `NativeSurface` / video stream handle (`El::native_surface` / `El::video`).
    #[doc(hidden)] pub has_surface: bool,
    /// Whether any descendant mounts a [`RetainedRegion`](super::retained::RetainedRegion).
    #[doc(hidden)] pub has_retained: bool,
    /// Whether any descendant (including inside nested memos) may carry a populated `TextExtra` or
    /// `VisualRareExtra` tail (conservatively `true` when a nested memo root owns an inline portal
    /// so sealing stays O(1)), letting outer `Built::new` skip plain inner memos in O(1) when
    /// deduplicating shared tails. Fits in existing struct padding (0 B growth on 64-bit).
    #[doc(hidden)] pub has_extra_tail: bool,
    /// Whether any descendant carries an `input` specification or [`ElFlags::IME_CURSOR`], so
    /// `RetainedRegion` sibling planning skips cached memos in `O(1)`. Fits in existing struct
    /// padding (0 B growth on 64-bit and 32-bit).
    #[doc(hidden)] pub has_input_or_ime: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Shared>() == 32);

impl El {
    /// Every child: those shared with a memo cache, then the element's own.
    #[doc(hidden)] pub fn all_children(&self) -> impl Iterator<Item = &El> {
        self.memo_children().into_iter().flat_map(|c| c.children.iter()).chain(&self.children)
    }

    /// The children shared with a memo cache, which come before `children`.
    #[inline]
    #[doc(hidden)] pub fn memo_children(&self) -> Option<&Rc<Shared>> {
        self.cold.memo_ref().map(|b| &b.children)
    }

    /// The cached subtree this placeholder is, unless it was expanded or given extra children.
    #[inline]
    #[doc(hidden)] pub fn memo_built(&self) -> Option<&Built> {
        self.cold.memo_ref().filter(|_| !self.flags.has(ElFlags::MEMO_EXTENDED))
    }

    /// Clones the [`BuiltRc`] for this unextended memo placeholder, if any.
    #[inline]
    #[doc(hidden)] pub fn memo_built_rc(&self) -> Option<BuiltRc> {
        (!self.flags.has(ElFlags::MEMO_EXTENDED)).then(|| self.cold.memo_clone()).flatten()
    }

    /// Copies in the children shared with a memo cache, so the element owns all of them.
    #[doc(hidden)] pub fn expand_memo(&mut self) {
        let whole = !self.flags.has(ElFlags::MEMO_EXTENDED);
        self.flags.set(ElFlags::MEMO_EXTENDED, false);
        if let Some(built) = self.cold.take_memo() {
            if let Some(identity) = &built.identity {
                self.cold_mut().memo_identity = Some(identity.clone());
            }
            if built.children.has_virtual || built.root.flags.has(ElFlags::HAS_VIRTUAL) {
                self.flags.set(ElFlags::HAS_VIRTUAL, true);
                // Its virtual lists mount their rows into the copy: flattening records the copy
                // as the memo's nodes, so a later commit whose windows match keeps them.
                if whole && built.reusable {
                    self.cold_mut().expanded_memo = Some(built.clone());
                }
            }
            if built.has_portal {
                self.flags.set(ElFlags::HAS_PORTAL, true);
            }
            if built.has_retained {
                self.flags.set(ElFlags::HAS_RETAINED, true);
            }
            let shared = Vec::from(Rc::unwrap_or_clone(built.children.clone()).children);
            let own = std::mem::replace(&mut self.children, shared);
            self.children.extend(own);
        }
    }
}

#[doc(hidden)] pub fn el_flatten_reusable(e: &El) -> bool {
    let c = &*e.cold;
    // A list whose rows `virtual_rows` builds is reused with them while it mounts the same rows
    // (`Measurement::keeps_windows`); one built from children isn't.
    let indexed = c.virtual_rows.is_some();
    (c.virtual_estimate.is_none() || indexed)
        && c.virtual_items.is_none()
        && c.retained.is_none()
        && (c.growth.is_none() || indexed)
        && c.aspect_fit <= 0.0
        && c.above.is_none()
        && c.portal.is_none()
        && !c.contents
        && !c.a11y.secure
        && c.input.as_ref().is_none_or(|i| !i.edit.is_secure())
        && e.handlers.get().is_none_or(|h| h.modal.is_none())
        && e.text.as_ref().is_none_or(|t| !t.redacted)
        && e.memo_children().is_none_or(|m| m.reusable && !m.duplicate_keys)
        && e.children.iter().all(el_flatten_reusable)
}

/// Whether `el` itself (excluding children) holds a `Pixels` / `Image` handle.
fn own_has_pixels(el: &El) -> bool {
    el.vis.cold.get().is_some_and(|v| v.pixels.is_some() || v.image_menu.is_some())
        || el.text.as_ref().is_some_and(|t| t.cold.pills.iter().any(crate::text::PillChip::has_image))
        || el.cold.get().is_some_and(|c| c.input.as_deref().is_some_and(crate::el::InputSpec::has_pixel_closures))
}

#[inline]
fn portal_has_flag(p: &crate::el::ElPortalCold, flag: SealFlags, pred: fn(&El) -> bool) -> bool {
    match p.cached_portal_flags() {
        Some(bits) => SealFlags::from_bits(bits).has(flag),
        None => p.portals.iter().any(|entry| pred(&entry.content)),
    }
}

/// Whether `el` or anything under it holds a `Pixels` / `Image` handle.
#[doc(hidden)] pub fn el_has_pixels(el: &El) -> bool {
    own_has_pixels(el)
        || el.cold.get().is_some_and(|c| {
            c.portal.as_deref().is_some_and(|p| portal_has_flag(p, SealFlags::HAS_PIXELS, el_has_pixels))
        })
        || el.memo_children().is_some_and(|m| m.has_pixels)
        || el.children.iter().any(el_has_pixels)
}

/// Whether `el` itself (excluding children) mounts a [`RetainedRegion`](super::retained::RetainedRegion).
#[inline]
fn own_has_retained(el: &El) -> bool {
    crate::el::used::retained_region_used()
        && el.cold.get().is_some_and(|c| c.retained.is_some())
}

/// Whether `el` or anything under it mounts a [`RetainedRegion`](super::retained::RetainedRegion).
#[inline]
#[doc(hidden)] pub fn el_has_retained(el: &El) -> bool {
    if !crate::el::used::retained_region_used() {
        return false;
    }
    el_has_retained_cold(el)
}

#[cold]
#[inline(never)]
fn el_has_retained_cold(el: &El) -> bool {
    own_has_retained(el)
        || el.cold.get().is_some_and(|c| {
            c.portal.as_deref().is_some_and(|p| portal_has_flag(p, SealFlags::HAS_RETAINED, el_has_retained_cold))
        })
        || el.memo_children().is_some_and(|m| m.has_retained)
        || el.children.iter().any(el_has_retained_cold)
}

/// Maximum disjoint contiguous sibling ranges tracked per memo around one retained child.
#[doc(hidden)] pub const MAX_RETAINED_SIBLING_RANGES: usize = 4;

/// A contiguous range `start..end` of eligible direct child indices inside a memo's `Shared::children`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct SiblingRange {
    pub start: u32,
    #[doc(hidden)] pub end: u32,
}

/// Bounded per-memo plan for reusing eligible flattened sibling ranges around a single keyed,
/// fixed-footprint, non-input direct [`RetainedRegion`](super::retained::RetainedRegion) child.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct RetainedSiblingPlan {
    pub retained_idx: u32,
    #[doc(hidden)] pub retained_id: u64,
    pub range_len: u8,
    #[doc(hidden)] pub ranges: [SiblingRange; MAX_RETAINED_SIBLING_RANGES],
}

impl RetainedSiblingPlan {
    #[inline]
    #[doc(hidden)] pub fn ranges(&self) -> &[SiblingRange] {
        &self.ranges[..usize::from(self.range_len)]
    }
}

fn is_fixed_dimension(d: rune_layout::Dimension) -> bool {
    let raw = d.into_raw();
    matches!(
        raw.tag(),
        rune_layout::CompactLength::LENGTH_TAG | rune_layout::CompactLength::PERCENT_TAG
    ) && raw.value().is_finite()
}

fn has_fixed_footprint(style: &rune_layout::CompactStyle) -> bool {
    let sz = style.size();
    is_fixed_dimension(sz.width) && is_fixed_dimension(sz.height)
}

fn has_input_or_ime(e: &El) -> bool {
    e.flags.has(ElFlags::IME_CURSOR)
        || e.cold.get().is_some_and(|c| {
            c.input.is_some()
                || c.portal.as_deref().is_some_and(|p| {
                    portal_has_flag(p, SealFlags::HAS_INPUT_OR_IME, has_input_or_ime)
                })
        })
        || e.memo_children().is_some_and(|m| m.focused_input || m.has_input_or_ime)
        || e.children.iter().any(has_input_or_ime)
}

fn el_sibling_flatten_reusable(e: &El) -> bool {
    !e.flags.has(ElFlags::HAS_VIRTUAL)
        && !el_has_retained(e)
        && !has_input_or_ime(e)
        && el_flatten_reusable(e)
}

fn is_fixed_retained_child(e: &El) -> Option<u64> {
    let c = e.cold.get()?;
    let spec = c.retained.as_deref()?;
    if e.key.as_deref().is_none()
        || !e.children.is_empty()
        || e.cold.has_memo()
        || e.text.is_some()
        || e.flags.has(ElFlags::IME_CURSOR)
        || e.flags.has(ElFlags::HAS_VIRTUAL)
        || e.handlers.get().is_some_and(|h| h.modal.is_some())
        || c.on_path.is_some()
        || c.input.is_some()
        || !c.live.is_empty()
        || c.a11y.secure
        || c.portal.is_some()
        || c.scroll.is_some()
        || c.growth.is_some()
        || c.virtual_estimate.is_some()
        || c.virtual_items.is_some()
        || c.above.is_some()
        || c.aspect_fit > 0.0
        || c.matched.is_some()
        || c.sticky.is_some()
        || !has_fixed_footprint(&e.style)
    {
        return None;
    }
    Some(spec.id)
}

fn root_allows_retained_sibling_reuse(root: &El, shared: &Shared) -> bool {
    if shared.duplicate_keys || own_has_retained(root) {
        return false;
    }
    let c = &*root.cold;
    c.virtual_estimate.is_none()
        && c.virtual_items.is_none()
        && c.growth.is_none()
        && c.aspect_fit <= 0.0
        && c.above.is_none()
        && c.portal.is_none()
        && !c.contents
        && c.on_path.is_none()
        && c.input.is_none()
        && !c.a11y.secure
        && !(c.scroll.is_some() && c.scroll_axes.x())
        && !root.flags.has(ElFlags::IME_CURSOR)
        && root.handlers.get().is_none_or(|h| h.modal.is_none())
        && root.text.as_ref().is_none_or(|t| {
            !t.redacted
                && t.cold.inline_boxes.is_empty()
                && t.cold.trailing_last_line.is_none()
                && t.cold.ellipsis_el.is_none()
                && t.cold.line_widgets.is_empty()
        })
}

#[inline]
fn build_retained_sibling_plan(root: &El, shared: &Shared) -> Option<Box<RetainedSiblingPlan>> {
    if !crate::el::used::retained_region_used() || !shared.has_retained {
        return None;
    }
    build_retained_sibling_plan_cold(root, shared)
}

#[cold]
#[inline(never)]
fn build_retained_sibling_plan_cold(root: &El, shared: &Shared) -> Option<Box<RetainedSiblingPlan>> {
    if !root_allows_retained_sibling_reuse(root, shared) {
        return None;
    }
    let children = &shared.children;
    if children.len() > u32::MAX as usize {
        return None;
    }
    let mut retained_idx: Option<usize> = None;
    for (i, child) in children.iter().enumerate() {
        if el_has_retained(child) {
            if retained_idx.is_some() {
                return None;
            }
            retained_idx = Some(i);
        }
    }
    let retained_idx = retained_idx?;
    let retained_id = is_fixed_retained_child(&children[retained_idx])?;
    let mut ranges = [SiblingRange { start: 0, end: 0 }; MAX_RETAINED_SIBLING_RANGES];
    let mut range_len = 0usize;
    let mut run_start: Option<usize> = None;
    for (i, child) in children.iter().enumerate() {
        let eligible = i != retained_idx && el_sibling_flatten_reusable(child);
        if eligible {
            run_start.get_or_insert(i);
        } else if let Some(start) = run_start.take()
            && range_len < MAX_RETAINED_SIBLING_RANGES
        {
            ranges[range_len] = SiblingRange { start: start as u32, end: i as u32 };
            range_len += 1;
        }
    }
    if let Some(start) = run_start
        && range_len < MAX_RETAINED_SIBLING_RANGES
    {
        ranges[range_len] = SiblingRange { start: start as u32, end: children.len() as u32 };
        range_len += 1;
    }
    if range_len == 0 {
        return None;
    }
    Some(Box::new(RetainedSiblingPlan {
        retained_idx: retained_idx as u32,
        retained_id,
        range_len: range_len as u8,
        ranges,
    }))
}

/// Whether `el` or anything under it is a focused field.
#[doc(hidden)] pub fn has_focused_input(el: &El) -> bool {
    el.cold.input.as_ref().is_some_and(|i| i.edit.focused)
        || el.cold.get().is_some_and(|c| {
            c.portal.as_deref().is_some_and(|p| portal_has_flag(p, SealFlags::FOCUSED_INPUT, has_focused_input))
        })
        || el.memo_children().is_some_and(|m| m.focused_input)
        || el.children.iter().any(has_focused_input)
}

/// A built subtree: its root without children (or key, supplied per placeholder), and the
/// children placeholders share.
#[doc(hidden)] pub struct Built {
    pub id: u64,
    /// Full nested memo path and env-mixed version hash for `memo` / `region` (`None` for internal `cached`).
    #[doc(hidden)] pub identity: Option<(Rc<str>, u64)>,
    pub reusable: bool,
    /// Whether the root or any descendant carries `El::bind_path`.
    #[doc(hidden)] pub has_path_bind: bool,
    /// Whether the root or any descendant holds a `Pixels` / `Image` handle.
    #[doc(hidden)] pub has_pixels: bool,
    /// Whether the root or any descendant holds a `NativeSurface` / video stream handle.
    #[doc(hidden)] pub has_surface: bool,
    /// Whether the root or any descendant carries an inline [`El::portal`] attachment.
    #[doc(hidden)] pub has_portal: bool,
    /// Whether the root or any descendant declares a non-empty [`El::overlay_target`] host.
    #[doc(hidden)] pub has_overlay_target: bool,
    /// Whether the root or any descendant mounts a [`RetainedRegion`](super::retained::RetainedRegion).
    #[doc(hidden)] pub has_retained: bool,
    /// Bounded plan for reusing eligible flattened sibling ranges around one fixed retained child.
    #[doc(hidden)] pub retained_siblings: Option<Box<RetainedSiblingPlan>>,
    /// Built by a [`region`](super::region): what it shows is what it read, so its virtual lists'
    /// rows can be kept with it while their reads hold.
    #[doc(hidden)] pub region: bool,
    /// Approximate heap bytes owned directly by this `Built` (excluding nested memo entries so
    /// summing across `MemoCache::entries` does not double-count shared subtrees).
    #[doc(hidden)] pub own_bytes: usize,
    /// Dynamic handler closure heap bytes beyond `seal_memo_el`'s fixed `64 B` estimate, computed
    /// during sealing with exact shared-handler deduplication so directly wrapped roots never
    /// double-count inner closures and `COLD_MAX_BYTES` budgets them accurately.
    #[doc(hidden)] pub closure_extra_bytes: usize,
    /// Largest single `own_bytes + closure_extra_bytes` across this `Built` and every nested or
    /// directly wrapped `Built` it holds an `Rc` to, so enclosing cold parents of an oversized
    /// memo evict with it instead of pinning its allocation at zero counted bytes.
    #[doc(hidden)] pub max_subtree_bytes: usize,
    pub root: El,
    #[doc(hidden)] pub children: Rc<Shared>,
}

/// Logical entry target retained per pooled hash table after an active thread trim hook fires
/// (gated with `hash_usable_cap` so `shrink_to` stays idempotent; `32` resolves to `56` usable).
const ACTIVE_TRIM_CAP: usize = 32;
/// Logical entry target retained per pooled hash table between calls in steady state
/// (gated with `hash_usable_cap` so `shrink_to` stays idempotent; `256` resolves to `448` usable).
const MAX_RETAINED_CAP: usize = 256;

/// Reusable deduplication tables for [`Built::new`], avoiding per-call heap allocations when
/// sealing memos that carry handler closures or shared `Rc` cold tails.
#[derive(Default)]
struct SealScratch {
    closure_seen: rune_core::HashSet<usize>,
    shared_extra_seen: rune_core::HashMap<usize, usize>,
}

rune_core::tls::thread_local! {
    static SEAL_SCRATCH: RefCell<Option<SealScratch>> = const { RefCell::new(None) };
    static SEAL_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static SEAL_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn clear_and_cap_set(set: &mut rune_core::HashSet<usize>, max_cap: usize) -> bool {
    set.clear();
    let bound = hash_usable_cap(max_cap);
    if set.capacity() > bound {
        set.shrink_to(max_cap);
        if set.capacity() > bound {
            *set = rune_core::HashSet::default();
        }
    }
    set.capacity() > 0
}

#[inline]
fn clear_and_cap_map(map: &mut rune_core::HashMap<usize, usize>, max_cap: usize) -> bool {
    map.clear();
    let bound = hash_usable_cap(max_cap);
    if map.capacity() > bound {
        map.shrink_to(max_cap);
        if map.capacity() > bound {
            *map = rune_core::HashMap::default();
        }
    }
    map.capacity() > 0
}

#[inline]
fn clear_and_cap_scratch(scratch: &mut SealScratch, max_cap: usize) -> bool {
    let keep_closures = clear_and_cap_set(&mut scratch.closure_seen, max_cap);
    let keep_extras = clear_and_cap_map(&mut scratch.shared_extra_seen, max_cap);
    keep_closures || keep_extras
}

fn park_scratch(scratch: SealScratch, expected_epoch: u64) {
    let stale_epoch = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    SEAL_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && SEAL_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    drop(incoming);
}

fn trim_seal_scratch() {
    let epoch = SEAL_REST_EPOCH
        .try_with(|epoch| {
            let next = epoch.get().wrapping_add(1);
            epoch.set(next);
            next
        })
        .ok();
    let taken = SEAL_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    let Some(mut scratch) = taken else {
        return;
    };
    let Some(epoch) = epoch else {
        drop(scratch);
        return;
    };
    if clear_and_cap_scratch(&mut scratch, ACTIVE_TRIM_CAP) {
        park_scratch(scratch, epoch);
    }
}

fn release_seal_scratch() {
    SEAL_REST_EPOCH
        .try_with(|epoch| epoch.set(epoch.get().wrapping_add(1)))
        .ok();
    let evicted = SEAL_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_seal_hooks() {
    register_thread_trim_hook(trim_seal_scratch);
    register_thread_rest_hook(release_seal_scratch);
}

struct SealScratchGuard {
    scratch: SealScratch,
    rest_epoch: u64,
}

impl Drop for SealScratchGuard {
    fn drop(&mut self) {
        let stale_epoch = self.rest_epoch.wrapping_add(1);
        if SEAL_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) != self.rest_epoch {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        if clear_and_cap_scratch(&mut scratch, MAX_RETAINED_CAP) {
            park_scratch(scratch, self.rest_epoch);
        }
    }
}

/// Runs `f` with a cleared [`SealScratch`] taken from this thread's slot, or a fresh fallback
/// when entered re-entrantly, under borrow contention, or during TLS teardown.
fn with_seal_scratch<R>(f: impl FnOnce(&mut SealScratch) -> R) -> R {
    if !SEAL_HOOKS_REGISTERED
        .try_with(|flag| flag.replace(true))
        .unwrap_or(true)
    {
        register_seal_hooks();
    }
    let rest_epoch = SEAL_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let scratch = SEAL_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut guard = SealScratchGuard { scratch, rest_epoch };
    debug_assert!(guard.scratch.closure_seen.is_empty());
    debug_assert!(guard.scratch.shared_extra_seen.is_empty());
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}

#[inline]
fn seal_root<'a>(
    el: &'a mut El,
    scale: f32,
    shared_root: Option<&El>,
    scratch: &mut SealScratch,
    work: &mut SealWorkStack<'a>,
) -> SubtreeSeal {
    el.flags.set(
        ElFlags::HAS_VIRTUAL,
        el.cold.virtual_estimate.is_some() || el.cold.virtual_items.is_some(),
    );
    el.flags.set(
        ElFlags::HAS_PORTAL,
        el.cold.get().is_some_and(|c| c.portal.as_deref().is_some_and(|p| !p.portals.is_empty())),
    );
    el.flags.set(ElFlags::HAS_RETAINED, own_has_retained(el));
    seal_memo_el_with(
        el,
        scale,
        SealCtx::default(),
        shared_root,
        &mut scratch.closure_seen,
        &mut scratch.shared_extra_seen,
        work,
    )
}

static NEXT_BUILT_ID: AtomicU64 = AtomicU64::new(1);

impl Built {
    #[allow(clippy::new_ret_no_self)]
    #[doc(hidden)] pub fn new(mut el: El, scale: f32, region: bool, identity: Option<(Rc<str>, u64)>) -> (BuiltRc, Option<Rc<str>>) {
        let key = el.key.take_rc();
        el.flags.set(ElFlags::MEMO_EXTENDED, false);
        with_seal_scratch(|scratch| {
            let (shared, shared_bytes, shared_closure_extra, child_max_sub, kids_has_nested_memo, wrapped_built, root_seal) = if el.children.is_empty() && let Some(built) = el.cold.take_memo() {
                // Shares an inner memo's `Rc<Shared>` (and any unmodified root allocations); keep
                // `shared_bytes = 0` to avoid double-counting while propagating `max_subtree_bytes`
                // so the wrapper drops if the inner memo is oversized.
                let max_sub = built.max_subtree_bytes;
                let kids = built.children.clone();
                let mut seal_work = SealWorkStack::new();
                let root_seal = seal_root(&mut el, scale, Some(&built.root), scratch, &mut seal_work);
                (kids, 0, 0, max_sub, false, Some(built), root_seal)
            } else {
                el.expand_memo();
                let mut children = std::mem::take(&mut el.children);
                let mut duplicate_keys = children.len() > 1
                    && el.cold.get().is_none_or(|c| c.virtual_estimate.is_none())
                    && !crate::input::key_diagnostics::unique(&children, &[], &mut Vec::new());
                let mut has_virtual = false;
                let mut kids_flags = SealFlags::EMPTY;
                let mut kids_bytes = 0usize;
                let mut kids_closure_extra = 0usize;
                let mut kids_max_sub = 0usize;
                let root_seal = {
                    let mut seal_work = SealWorkStack::new();
                    if !children.is_empty() {
                        let root_ctx = SealCtx { flow: explicit_child_flow(&el, None), secure: el_is_secure(&el) };
                        for child in &mut children {
                            has_virtual |= child.flags.has(ElFlags::HAS_VIRTUAL);
                            let cs = seal_memo_el_with(
                                child,
                                scale,
                                root_ctx,
                                None,
                                &mut scratch.closure_seen,
                                &mut scratch.shared_extra_seen,
                                &mut seal_work,
                            );
                            kids_flags = kids_flags.union(cs.flags);
                            kids_bytes = kids_bytes.saturating_add(cs.own_bytes);
                            kids_closure_extra = kids_closure_extra.saturating_add(cs.closure_extra);
                            kids_max_sub = kids_max_sub.max(cs.max_sub);
                        }
                    }
                    seal_root(&mut el, scale, None, scratch, &mut seal_work)
                };
                duplicate_keys |= kids_flags.has(SealFlags::DUPLICATE_KEYS);
                let children: Box<[El]> = children.into_boxed_slice();
                let own_bytes = std::mem::size_of::<Shared>()
                    .saturating_add(children.len().saturating_mul(std::mem::size_of::<El>()))
                    .saturating_add(kids_bytes);
                (
                    Rc::new(Shared {
                        children,
                        focused_input: kids_flags.has(SealFlags::FOCUSED_INPUT),
                        duplicate_keys,
                        has_virtual,
                        has_portal: kids_flags.has(SealFlags::HAS_PORTAL),
                        has_overlay_target: kids_flags.has(SealFlags::HAS_OVERLAY_TARGET),
                        reusable: !duplicate_keys && !kids_flags.has(SealFlags::NOT_REUSABLE),
                        has_path_bind: kids_flags.has(SealFlags::HAS_PATH_BIND),
                        has_pixels: kids_flags.has(SealFlags::HAS_PIXELS),
                        has_surface: kids_flags.has(SealFlags::HAS_SURFACE),
                        has_retained: kids_flags.has(SealFlags::HAS_RETAINED),
                        has_extra_tail: kids_flags.has(SealFlags::HAS_EXTRA_TAIL),
                        has_input_or_ime: kids_flags.has(SealFlags::HAS_INPUT_OR_IME),
                    }),
                    own_bytes,
                    kids_closure_extra,
                    kids_max_sub,
                    kids_flags.has(SealFlags::HAS_NESTED_MEMO),
                    None,
                    root_seal,
                )
            };
            let reusable = shared.reusable && !shared.duplicate_keys && !root_seal.flags.has(SealFlags::NOT_REUSABLE);
            let has_path_bind = shared.has_path_bind || root_seal.flags.has(SealFlags::HAS_PATH_BIND);
            let has_pixels = shared.has_pixels || root_seal.flags.has(SealFlags::HAS_PIXELS);
            let has_surface = shared.has_surface || root_seal.flags.has(SealFlags::HAS_SURFACE);
            let has_retained = shared.has_retained || root_seal.flags.has(SealFlags::HAS_RETAINED);
            let retained_siblings = build_retained_sibling_plan(&el, &shared);
            let shared_extra_bytes = if scratch.shared_extra_seen.is_empty() {
                0
            } else {
                let has_nested_memo =
                    kids_has_nested_memo || root_seal.flags.has(SealFlags::HAS_NESTED_MEMO);
                if wrapped_built.is_some() || has_nested_memo {
                    suppress_inner_memo_extras(
                        &el,
                        &shared.children,
                        wrapped_built.as_deref(),
                        has_nested_memo,
                        &mut scratch.shared_extra_seen,
                    );
                }
                scratch.shared_extra_seen.values().copied().fold(0usize, usize::saturating_add)
            };
            let own_bytes = std::mem::size_of::<Built>()
                .saturating_add(root_seal.own_bytes)
                .saturating_add(shared_bytes)
                .saturating_add(shared_extra_bytes)
                .saturating_add(opt_box_bytes(&retained_siblings));
            let closure_extra_bytes = root_seal.closure_extra.saturating_add(shared_closure_extra);
            let max_subtree_bytes = own_bytes
                .saturating_add(closure_extra_bytes)
                .max(root_seal.max_sub)
                .max(child_max_sub);
            let has_portal = shared.has_portal || root_seal.flags.has(SealFlags::HAS_PORTAL);
            let has_overlay_target = shared.has_overlay_target || root_seal.flags.has(SealFlags::HAS_OVERLAY_TARGET);
            let id = NEXT_BUILT_ID.fetch_add(1, Ordering::Relaxed);
            (
                BuiltRc::new(Built {
                    id, identity, reusable, has_path_bind, has_pixels, has_surface, has_portal,
                    has_overlay_target, has_retained, retained_siblings, region, own_bytes,
                    closure_extra_bytes, max_subtree_bytes, root: el, children: shared,
                }),
                key,
            )
        })
    }
}

#[cfg(test)]
#[path = "built/seal_scratch_tests.rs"]
mod seal_scratch_tests;
