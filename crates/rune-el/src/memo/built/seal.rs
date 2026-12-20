//! Single-pass memo subtree sealing: text-shape prekeying, exact-fit container shrinking,
//! bitpacked subtree flag collection, duplicate sibling-key detection, and retained heap byte
//! accounting in one DFS traversal.

use super::own_has_pixels;
use crate::El;

/// Estimated heap allocation per boxed/`Rc` UI closure (`RcBox` header + typical captures).
#[doc(hidden)] pub const CLOSURE_BOX_BYTES: usize = 64;

#[inline]
fn vec_cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(std::mem::size_of::<T>())
}

#[inline]
#[doc(hidden)] pub fn opt_box_bytes<T>(opt: &Option<Box<T>>) -> usize {
    if opt.is_some() {
        std::mem::size_of::<T>()
    } else {
        0
    }
}

/// Bitpacked subtree flags collected in one pass by [`seal_memo_el`].
#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct SealFlags(u16);

impl SealFlags {
    #[doc(hidden)] pub const EMPTY: Self = Self(0);
    const ALL: Self = Self(u16::MAX);
    pub const FOCUSED_INPUT: Self = Self(1 << 0);
    #[doc(hidden)] pub const DUPLICATE_KEYS: Self = Self(1 << 1);
    pub const HAS_PORTAL: Self = Self(1 << 2);
    #[doc(hidden)] pub const HAS_OVERLAY_TARGET: Self = Self(1 << 3);
    pub const NOT_REUSABLE: Self = Self(1 << 4);
    #[doc(hidden)] pub const HAS_PATH_BIND: Self = Self(1 << 5);
    pub const HAS_PIXELS: Self = Self(1 << 6);
    #[doc(hidden)] pub const HAS_SURFACE: Self = Self(1 << 7);
    pub const HAS_RETAINED: Self = Self(1 << 8);
    #[doc(hidden)] pub const HAS_EXTRA_TAIL: Self = Self(1 << 9);
    #[doc(hidden)] pub const HAS_NESTED_MEMO: Self = Self(1 << 10);
    #[doc(hidden)] pub const HAS_INPUT_OR_IME: Self = Self(1 << 11);

    /// Flags that propagate out of an inline `El::portal` entry's content subtree.
    /// (`DUPLICATE_KEYS`, `HAS_PORTAL`, `HAS_OVERLAY_TARGET`, and `NOT_REUSABLE` do not:
    /// `scan_portal_flags` and `key_diagnostics::clean_with` do not descend into portal
    /// entries, and the portal host itself already sets `HAS_PORTAL` and `NOT_REUSABLE`.)
    const PORTAL_PROPAGATE: Self = Self(
        Self::FOCUSED_INPUT.0
            | Self::HAS_PATH_BIND.0
            | Self::HAS_PIXELS.0
            | Self::HAS_SURFACE.0
            | Self::HAS_RETAINED.0
            | Self::HAS_EXTRA_TAIL.0
            | Self::HAS_NESTED_MEMO.0
            | Self::HAS_INPUT_OR_IME.0,
    );

    #[inline(always)]
    pub(super) const fn bits(self) -> u16 {
        self.0
    }

    #[inline(always)]
    pub(super) const fn from_bits(bits: u16) -> Self {
        Self(bits)
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn has(self, flag: Self) -> bool {
        (self.0 & flag.0) != 0
    }

    #[inline(always)]
    const fn has_all(self, mask: Self) -> bool {
        (self.0 & mask.0) == mask.0
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[inline(always)]
    const fn intersect(self, mask: Self) -> Self {
        Self(self.0 & mask.0)
    }

    #[inline(always)]
    fn insert_if(&mut self, flag: Self, on: bool) {
        if on {
            self.0 |= flag.0;
        }
    }
}

const _: () = assert!(
    (SealFlags::PORTAL_PROPAGATE.bits() & crate::el::ElPortalCold::SEALED_VALID) == 0
);

#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct SubtreeSeal {
    pub flags: SealFlags,
    #[doc(hidden)] pub own_bytes: usize,
    pub closure_extra: usize,
    #[doc(hidden)] pub max_sub: usize,
}

#[inline]
fn may_share_text_extra(
    ts: &crate::cold::SharedBox<crate::el::TextSpec>,
    tc: &crate::el::TextCold,
    tr: &crate::el::TextRare,
) -> bool {
    tr.extra.strong_count() > 1
        || tc.rare.strong_count() > 1
        || ts.cold.strong_count() > 1
        || ts.strong_count() > 1
}

fn text_extra_heap_bytes(ex: &crate::el::TextExtra) -> usize {
    let link_closures = usize::from(ex.on_link_hover.is_some())
        + usize::from(ex.on_link_focus.is_some())
        + usize::from(ex.on_hover_offset.is_some());
    (2 * std::mem::size_of::<usize>())
        .saturating_add(ex.retained_bytes())
        .saturating_add(link_closures.saturating_mul(CLOSURE_BOX_BYTES))
}

fn text_rare_heap_bytes(
    tr: &crate::el::TextRare,
    may_share_extra: bool,
    shared_extra_seen: &mut rune_core::HashMap<usize, usize>,
) -> usize {
    let link_closures =
        usize::from(tr.on_link.is_some()) + usize::from(tr.on_link_secondary.is_some());
    let mut bytes = tr
        .own_retained_bytes()
        .saturating_add(link_closures.saturating_mul(CLOSURE_BOX_BYTES));
    if let Some(ex) = tr.extra.get() {
        if may_share_extra {
            // Defer shared tails until `Built::new` sums `shared_extra_seen` so a later wrapped or
            // nested memo overwriting the entry with `0` cancels the charge regardless of order.
            shared_extra_seen
                .entry(std::ptr::from_ref(ex).addr())
                .or_insert_with(|| text_extra_heap_bytes(ex));
        } else {
            bytes = bytes.saturating_add(text_extra_heap_bytes(ex));
        }
    }
    bytes
}

#[inline]
fn may_share_visual_rare_extra(
    slot: &crate::el::VisualColdSlot,
    ex: &crate::el::visuals::slot::VisualExtra,
    vc: &crate::el::VisualCold,
    vr: &crate::el::VisualRare,
) -> bool {
    vr.extra.strong_count() > 1
        || vc.rare.strong_count() > 1
        || ex.cold.strong_count() > 1
        || slot.extra_strong_count() > 1
}

fn visual_rare_heap_bytes(
    vr: &crate::el::VisualRare,
    may_share_extra: bool,
    shared_extra_seen: &mut rune_core::HashMap<usize, usize>,
) -> usize {
    let mut bytes = vr.own_retained_bytes();
    if let Some(ex) = vr.extra.get() {
        let extra_bytes =
            || (2 * std::mem::size_of::<usize>()).saturating_add(ex.retained_bytes());
        if may_share_extra {
            // Defer shared tails until `Built::new` sums `shared_extra_seen` so a later wrapped or
            // nested memo overwriting the entry with `0` cancels the charge regardless of order.
            shared_extra_seen
                .entry(std::ptr::from_ref(ex).addr())
                .or_insert_with(extra_bytes);
        } else {
            bytes = bytes.saturating_add(extra_bytes());
        }
    }
    bytes
}

#[inline]
fn cold_slot_shared(slot: &crate::el::ElColdSlot) -> bool {
    slot.0.as_ref().is_some_and(|rc| std::rc::Rc::strong_count(rc) > 1)
}

fn cold_heap_bytes(
    c: &crate::el::ElCold,
    shared_rare: bool,
    shared_a11y_more: bool,
    may_share_cold: bool,
    shared_extra_seen: &mut rune_core::HashMap<usize, usize>,
) -> usize {
    use std::mem::{size_of, size_of_val};
    let mut bytes = size_of::<crate::el::ElColdSlotInner>()
        .saturating_add(c.focus.get().map_or(0, |f| {
            size_of_val(f).saturating_add(usize::from(f.on_group_move.is_some()).saturating_mul(CLOSURE_BOX_BYTES))
        }))
        .saturating_add(c.label.as_deref().map_or(0, str::len))
        .saturating_add(c.help.as_deref().map_or(0, str::len))
        .saturating_add(c.input.as_deref().map_or(0, |inp| {
            size_of_val(inp).saturating_add(inp.edit.text.capacity()).saturating_add(inp.placeholder.capacity())
        }));
    if !shared_a11y_more && let Some(m) = c.a11y.more.as_ref() {
        if may_share_cold || m.strong_count() > 1 {
            shared_extra_seen.entry(m.rc_addr()).or_insert_with(|| m.heap_bytes());
        } else {
            bytes = bytes.saturating_add(m.heap_bytes());
        }
    }
    if !shared_rare && let Some(r) = c.rare.get() {
        let cold_closures = usize::from(r.on_path.is_some()) + usize::from(r.virtual_row_heights.is_some())
            + usize::from(r.virtual_row_estimates.is_some()) + usize::from(r.virtual_row_set_pos.is_some())
            + usize::from(r.virtual_row_labels.is_some()) + usize::from(r.virtual_items.is_some());
        bytes = bytes
            .saturating_add(2 * size_of::<usize>())
            .saturating_add(size_of_val(r))
            .saturating_add(vec_cap_bytes(&r.live))
            .saturating_add(vec_cap_bytes(&r.help_icons))
            .saturating_add(vec_cap_bytes(&r.data))
            .saturating_add(opt_box_bytes(&r.looping))
            .saturating_add(opt_box_bytes(&r.transition))
            .saturating_add(opt_box_bytes(&r.frame_motion))
            .saturating_add(opt_box_bytes(&r.opacity_motion))
            .saturating_add(opt_box_bytes(&r.transition_motion))
            .saturating_add(opt_box_bytes(&r.transition_opacity_motion))
            .saturating_add(opt_box_bytes(&r.matched_motion))
            .saturating_add(opt_box_bytes(&r.scroll_snap))
            .saturating_add(opt_box_bytes(&r.sticky))
            .saturating_add(opt_box_bytes(&r.growth))
            .saturating_add(opt_box_bytes(&r.retained_layer))
            .saturating_add(r.above_boundary.as_ref().map_or(0, String::capacity))
            .saturating_add(r.wheel_scrolls.as_deref().map_or(0, str::len))
            // `RowSource` owns two boxed closures (`key` + `build`).
            .saturating_add(r.virtual_rows.as_deref().map_or(0, |rs| size_of_val(rs).saturating_add(2 * CLOSURE_BOX_BYTES)))
            .saturating_add(cold_closures.saturating_mul(CLOSURE_BOX_BYTES))
            .saturating_add(r.virtual_sticky_headers.as_deref().map_or(0, |sh| sh.len().saturating_mul(size_of::<(usize, u8)>())))
            .saturating_add(r.virtual_grid_full_rows.as_deref().map_or(0, |fr| fr.len().saturating_mul(size_of::<crate::el::virtual_list::GridFullRow>())))
            .saturating_add(r.help_cut_target.as_ref().map_or(0, String::capacity))
            .saturating_add(r.help_anchor.as_ref().map_or(0, String::capacity))
            .saturating_add(r.large_content.as_deref().map_or(0, crate::el::LargeContentSpec::heap_bytes))
            .saturating_add(r.portal.as_deref().map_or(0, |p| size_of_val(p).saturating_add(vec_cap_bytes(&p.portals))));
    }
    bytes
}

#[inline]
fn text_extra_ref(el: &El) -> Option<&crate::el::TextExtra> {
    el.text
        .as_deref()
        .and_then(|t| t.cold.get())
        .and_then(|c| c.rare.get())
        .and_then(|r| r.extra.get())
}

#[inline]
fn el_has_own_extra_tail(el: &El) -> bool {
    el.vis.cold.rare_extra_get().is_some()
        || text_extra_ref(el).is_some()
        || el.cold.get().is_some_and(|c| c.a11y.more.is_some())
}

/// O(1) conservative check for whether `b` (its root, root portals, or descendants) may hold a
/// populated `TextExtra` or `VisualRareExtra`. Returns `true` when `b.root` owns an inline portal
/// instead of recursively re-scanning nested portal memos during sealing; `suppress_inner_memo_extras`
/// uses a `visited` set when traversing those memos.
#[inline]
fn built_has_extra_tail(b: &super::Built) -> bool {
    b.children.has_extra_tail
        || el_has_own_extra_tail(&b.root)
        || b.root.flags.has(crate::el::ElFlags::HAS_PORTAL)
}

fn suppress_el_extras(
    el: &El,
    visited: &mut rune_core::HashSet<usize>,
    shared_extra_seen: &mut rune_core::HashMap<usize, usize>,
    remaining: &mut usize,
) {
    if *remaining == 0 {
        return;
    }
    for addr in [
        text_extra_ref(el).map(|e| std::ptr::from_ref(e).addr()),
        el.vis.cold.rare_extra_get().map(|e| std::ptr::from_ref(e).addr()),
        el.cold.get().and_then(|c| c.a11y.more.as_ref()).map(crate::el::A11yMoreBox::rc_addr),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(slot) = shared_extra_seen.get_mut(&addr)
            && *slot != 0
        {
            *slot = 0;
            *remaining -= 1;
        }
    }
    if *remaining == 0 {
        return;
    }
    if let Some(p) = el.cold.get().and_then(|c| c.portal.as_deref())
        && visited.insert(std::ptr::from_ref(p).addr())
    {
        for entry in &p.portals {
            suppress_el_extras(&entry.content, visited, shared_extra_seen, remaining);
        }
    }
    if let Some(b) = el.cold.memo_ref()
        && visited.insert(std::ptr::from_ref(b).addr())
    {
        suppress_built_extras(b, visited, shared_extra_seen, remaining);
    }
    for child in &el.children {
        suppress_el_extras(child, visited, shared_extra_seen, remaining);
    }
}

fn suppress_built_extras(
    built: &super::Built,
    visited: &mut rune_core::HashSet<usize>,
    shared_extra_seen: &mut rune_core::HashMap<usize, usize>,
    remaining: &mut usize,
) {
    if *remaining == 0 {
        return;
    }
    suppress_el_extras(&built.root, visited, shared_extra_seen, remaining);
    if *remaining > 0
        && built.children.has_extra_tail
        && visited.insert(std::ptr::from_ref(built.children.as_ref()).addr())
    {
        for child in &built.children.children {
            suppress_el_extras(child, visited, shared_extra_seen, remaining);
        }
    }
}

fn walk_outer_for_inner_memos(
    el: &El,
    visited: &mut rune_core::HashSet<usize>,
    shared_extra_seen: &mut rune_core::HashMap<usize, usize>,
    remaining: &mut usize,
) {
    if *remaining == 0 {
        return;
    }
    if let Some(b) = el.cold.memo_ref()
        && visited.insert(std::ptr::from_ref(b).addr())
    {
        suppress_built_extras(b, visited, shared_extra_seen, remaining);
    }
    if let Some(p) = el.cold.get().and_then(|c| c.portal.as_deref())
        && !visited.contains(&std::ptr::from_ref(p).addr())
    {
        for entry in &p.portals {
            walk_outer_for_inner_memos(&entry.content, visited, shared_extra_seen, remaining);
        }
    }
    for child in &el.children {
        walk_outer_for_inner_memos(child, visited, shared_extra_seen, remaining);
    }
}

/// Zeros any pending `shared_extra_seen` entry owned by a wrapped or nested inner [`Built`]
/// (including its descendants and nested memos), without suppressing outer-owned siblings.
/// Skips inner memos whose `Shared::has_extra_tail` is false and stops as soon as `remaining == 0`.
#[cold]
#[inline(never)]
pub(super) fn suppress_inner_memo_extras(
    root: &El,
    children: &[El],
    wrapped: Option<&super::Built>,
    has_nested_memo: bool,
    shared_extra_seen: &mut rune_core::HashMap<usize, usize>,
) {
    let mut remaining = shared_extra_seen.values().filter(|&&v| v != 0).count();
    if remaining == 0 {
        return;
    }
    let mut visited = rune_core::HashSet::default();
    if let Some(wb) = wrapped
        && visited.insert(std::ptr::from_ref(wb).addr())
    {
        suppress_built_extras(wb, &mut visited, shared_extra_seen, &mut remaining);
    }
    if remaining == 0 || !has_nested_memo {
        return;
    }
    walk_outer_for_inner_memos(root, &mut visited, shared_extra_seen, &mut remaining);
    if wrapped.is_none() {
        for child in children {
            walk_outer_for_inner_memos(child, &mut visited, shared_extra_seen, &mut remaining);
        }
    }
}

#[inline]
fn cold_portal_may_share(slot: &crate::el::ElColdSlot, c: &crate::el::ElCold) -> bool {
    if c.rare.strong_count() > 1 {
        return true;
    }
    let Some(rc) = slot.0.as_ref() else {
        return false;
    };
    if std::rc::Rc::strong_count(rc) > 1 {
        return true;
    }
    match rc.as_ref() {
        crate::el::ElColdSlotInner::Memo(b) => {
            b.root.cold.0.as_ref().is_some_and(|inner| std::rc::Rc::strong_count(inner) > 1)
        }
        crate::el::ElColdSlotInner::Cold(_) => false,
    }
}

/// Read-only portal content flag scan used only when `el.cold` is pointer-shared with an inner
/// `Built::root` and must not be cloned via `Cold::get_mut_if_some`.
///
/// Allocates `visited` lazily on the first nested shared `ElPortalCold` so single-level or
/// uniquely owned portals allocate zero bytes while shared portal/memo DAGs stay `O(N)`.
/// Exits early as soon as every bit in `SealFlags::PORTAL_PROPAGATE` is set.
fn scan_portal_content_flags(
    el: &El,
    flags: &mut SealFlags,
    visited: &mut Option<rune_core::HashSet<usize>>,
) {
    if flags.has_all(SealFlags::PORTAL_PROPAGATE) {
        return;
    }
    flags.insert_if(SealFlags::HAS_PIXELS, own_has_pixels(el));
    flags.insert_if(SealFlags::HAS_SURFACE, el.vis.cold.get().is_some_and(|v| v.has_surface()));
    flags.insert_if(SealFlags::HAS_EXTRA_TAIL, el_has_own_extra_tail(el));
    flags.insert_if(SealFlags::HAS_INPUT_OR_IME, el.flags.has(crate::el::ElFlags::IME_CURSOR));
    if let Some(b) = el.cold.memo_ref() {
        let m = &b.children;
        flags.insert_if(SealFlags::FOCUSED_INPUT, m.focused_input);
        flags.insert_if(SealFlags::HAS_INPUT_OR_IME, m.focused_input || m.has_input_or_ime);
        flags.insert_if(SealFlags::HAS_PATH_BIND, m.has_path_bind);
        flags.insert_if(SealFlags::HAS_PIXELS, m.has_pixels);
        flags.insert_if(SealFlags::HAS_SURFACE, m.has_surface);
        flags.insert_if(SealFlags::HAS_RETAINED, m.has_retained);
        flags.insert_if(SealFlags::HAS_NESTED_MEMO, true);
        flags.insert_if(SealFlags::HAS_EXTRA_TAIL, built_has_extra_tail(b));
    }
    if let Some(c) = el.cold.get() {
        flags.insert_if(SealFlags::FOCUSED_INPUT, c.input.as_ref().is_some_and(|i| i.edit.focused));
        flags.insert_if(SealFlags::HAS_INPUT_OR_IME, c.input.is_some());
        flags.insert_if(SealFlags::HAS_PATH_BIND, c.on_path.is_some());
        flags.insert_if(SealFlags::HAS_RETAINED, c.retained.is_some());
        if flags.has_all(SealFlags::PORTAL_PROPAGATE) {
            return;
        }
        if let Some(p) = c.portal.as_deref() {
            if let Some(bits) = p.cached_portal_flags() {
                *flags = flags.union(SealFlags::from_bits(bits));
                if flags.has_all(SealFlags::PORTAL_PROPAGATE) {
                    return;
                }
            } else if !cold_portal_may_share(&el.cold, c)
                || visited.get_or_insert_default().insert(std::ptr::from_ref(p).addr())
            {
                for entry in &p.portals {
                    scan_portal_content_flags(&entry.content, flags, visited);
                    if flags.has_all(SealFlags::PORTAL_PROPAGATE) {
                        return;
                    }
                }
            }
        }
    }
    if flags.has_all(SealFlags::PORTAL_PROPAGATE) {
        return;
    }
    for child in &el.children {
        scan_portal_content_flags(child, flags, visited);
        if flags.has_all(SealFlags::PORTAL_PROPAGATE) {
            return;
        }
    }
}

pub(super) struct DeferredHandlers {
    handlers: crate::cold::Cold<crate::el::Handlers>,
    shared: crate::cold::Cold<crate::el::Handlers>,
    shared_mid: bool,
    shared_rare: bool,
}

/// Inherited memo-sealing context propagated down non-portal children (portals reset `flow`
/// while keeping `secure`, matching `flatten/portal.rs`).
#[derive(Clone, Copy, Default)]
pub(super) struct SealCtx {
    pub(super) flow: Option<crate::el::Flow>,
    pub(super) secure: bool,
}

pub(super) enum SealWork<'a> {
    Children(std::slice::IterMut<'a, El>, SealFlags, SealCtx),
    Portals(std::slice::IterMut<'a, crate::el::portal::PortalEntry>, SealFlags, bool),
    FinishPortal {
        slot: &'a mut u16,
        outer_flags: SealFlags,
        outer_mask: SealFlags,
    },
    Handlers(DeferredHandlers),
}

/// Resolves the explicit, content-independent [`Flow`](crate::el::Flow) inside `el` when an
/// ancestor or `el` itself sets `El::dir(Ltr | Rtl)` inside the memo without crossing an
/// `InputSpec`, `TextDir::ByteOrder`, or `Direction::Auto`.
#[inline]
pub(in crate::memo) fn explicit_child_flow(
    el: &El,
    parent_flow: Option<crate::el::Flow>,
) -> Option<crate::el::Flow> {
    if el.cold.input.is_some()
        || el.text.as_ref().is_some_and(|t| t.dir() == crate::el::TextDir::ByteOrder)
    {
        return None;
    }
    match el.flags.dir() {
        Some(crate::Direction::Ltr) => Some(crate::el::Flow::Ltr),
        Some(crate::Direction::Rtl) => Some(crate::el::Flow::Rtl),
        Some(crate::Direction::Auto) => None,
        None => parent_flow,
    }
}

/// Returns whether `el` marks itself (or its text/input) as secure, matching `flatten/enter.rs`.
#[inline]
pub(super) fn el_is_secure(el: &El) -> bool {
    el.cold.get().is_some_and(|c| {
        c.a11y.secure || c.input.as_deref().is_some_and(|i| i.secure || i.edit.is_secure())
    }) || el.text.as_deref().is_some_and(|t| t.redacted)
}

#[inline]
fn account_handlers(
    h: &crate::el::Handlers,
    shared: Option<&crate::el::Handlers>,
    shared_mid: bool,
    shared_rare: bool,
    closure_seen: &mut rune_core::HashSet<usize>,
) -> (usize, usize) {
    if let Some(sh) = shared {
        // Pre-seed shared closure pointers so CoW-cloned `Handlers` never double-count
        // closures inherited from a wrapped inner memo.
        let _ = sh.seal_heap_bytes(false, false, closure_seen);
    }
    h.seal_heap_bytes(shared_mid, shared_rare, closure_seen)
}

#[inline]
fn push_seal_portal_descendants<'a>(
    el: &'a mut El,
    mask: SealFlags,
    child_ctx: SealCtx,
    total_flags: &mut SealFlags,
    deferred_handlers: Option<DeferredHandlers>,
    work: &mut Vec<SealWork<'a>>,
) {
    // LIFO order runs `p.portals` -> `FinishPortal` -> deferred host `handlers` -> `el.children`,
    // matching the original recursive `seal_memo_el` order for `closure_seen` deduplication while
    // stamping `p.sealed_flags` with `p.portals`'s propagated flags alone.
    if !el.children.is_empty() {
        work.push(SealWork::Children(el.children.iter_mut(), mask, child_ctx));
    }
    if let Some(deferred) = deferred_handlers {
        work.push(SealWork::Handlers(deferred));
    }
    if let Some(r) = el.cold.rare_get_mut_if_some()
        && let Some(p) = r.portal.as_deref_mut()
        && !p.portals.is_empty()
    {
        work.push(SealWork::FinishPortal {
            slot: &mut p.sealed_flags,
            outer_flags: *total_flags,
            outer_mask: mask,
        });
        *total_flags = SealFlags::EMPTY;
        work.push(SealWork::Portals(p.portals.iter_mut(), SealFlags::PORTAL_PROPAGATE, child_ctx.secure));
    }
}

/// Single-pass subtree sealing for [`Built::new`](super::Built::new): prekeys plain text shapes
/// at `scale`, shrinks immutable `Vec` / `String` doubling slack on uniquely owned containers,
/// checks duplicate sibling keys, computes every cached subtree flag, and accumulates
/// `(own_heap_bytes, max_nested_subtree_bytes)` in one iterative DFS walk.
///
/// Excludes `size_of::<El>()` for `el` itself (counted by the enclosing `Box<[El]>` / `Vec<El>`
/// or `Built`) and skips root allocations shared by pointer identity with an inner memo
/// placeholder (`shared_root` or `el.cold.memo_ref()`) so totals across `MemoCache::entries` never
/// double-count; nested `Built::max_subtree_bytes` propagates upward so enclosing cold parents
/// of an oversized memo drop alongside it. `shared_extra_seen` deduplicates potentially shared
/// `Rc<TextExtra>` and `Rc<VisualRareExtra>` tails order-independently (`addr -> charged_bytes`,
/// overwritten with `0` when owned by a wrapped or nested inner memo); callers sum its values once
/// after sealing the whole `Built`. Uniquely owned tails are charged directly without touching
/// `shared_extra_seen`.
///
/// Reuses `work` across siblings and traverses children and uniquely owned inline portal entries
/// iteratively so deep element chains (e.g. Markdown's 510-blockquote cap -> ~1,020 nested `El`s)
/// stay `O(1)` in call stack even when `rune-el` compiles at `opt-level = 0` in tests.
#[allow(clippy::too_many_arguments)]
pub(super) fn seal_memo_el_with<'a>(
    el: &'a mut El,
    scale: f32,
    initial_ctx: SealCtx,
    shared_root: Option<&El>,
    hashes: &mut Vec<u64>,
    closure_seen: &mut rune_core::HashSet<usize>,
    shared_extra_seen: &mut rune_core::HashMap<usize, usize>,
    work: &mut Vec<SealWork<'a>>,
) -> SubtreeSeal {
    work.clear();
    let mut cur = el;
    let mut cur_ctx = initial_ctx;
    let mut shared = shared_root;
    let mut mask = SealFlags::ALL;
    let mut total = SubtreeSeal::default();
    loop {
        let node_ctx = SealCtx {
            flow: explicit_child_flow(cur, cur_ctx.flow),
            secure: cur_ctx.secure || el_is_secure(cur),
        };
        let (ns, has_portals, deferred_handlers) = seal_memo_node(
            cur, scale, node_ctx, shared, hashes, closure_seen, shared_extra_seen,
        );
        shared = None;
        total.flags = total.flags.union(ns.flags.intersect(mask));
        total.own_bytes = total.own_bytes.saturating_add(ns.own_bytes);
        total.closure_extra = total.closure_extra.saturating_add(ns.closure_extra);
        total.max_sub = total.max_sub.max(ns.max_sub);
        if has_portals {
            push_seal_portal_descendants(
                cur, mask, node_ctx, &mut total.flags, deferred_handlers, work,
            );
        } else {
            debug_assert!(deferred_handlers.is_none());
            if let Some((first, rest)) = cur.children.split_first_mut() {
                if !rest.is_empty() {
                    work.push(SealWork::Children(rest.iter_mut(), mask, node_ctx));
                }
                cur = first;
                cur_ctx = node_ctx;
                continue;
            }
        }
        let mut next_item = None;
        while let Some(task) = work.pop() {
            match task {
                SealWork::Children(mut it, next_mask, next_ctx) => {
                    if let Some(child) = it.next() {
                        if !it.as_slice().is_empty() {
                            work.push(SealWork::Children(it, next_mask, next_ctx));
                        }
                        next_item = Some((child, next_mask, next_ctx));
                        break;
                    }
                }
                SealWork::Portals(mut it, next_mask, portal_secure) => {
                    if let Some(entry) = it.next() {
                        if !it.as_slice().is_empty() {
                            work.push(SealWork::Portals(it, next_mask, portal_secure));
                        }
                        next_item = Some((&mut entry.content, next_mask, SealCtx { flow: None, secure: portal_secure }));
                        break;
                    }
                }
                SealWork::FinishPortal { slot, outer_flags, outer_mask } => {
                    let portal_flags = total.flags.intersect(SealFlags::PORTAL_PROPAGATE);
                    debug_assert_eq!(total.flags.bits(), portal_flags.bits());
                    *slot = crate::el::ElPortalCold::SEALED_VALID | portal_flags.bits();
                    total.flags = outer_flags.union(portal_flags.intersect(outer_mask));
                }
                SealWork::Handlers(deferred) => {
                    if let Some(h) = deferred.handlers.get() {
                        let (own, extra) = account_handlers(
                            h,
                            deferred.shared.get(),
                            deferred.shared_mid,
                            deferred.shared_rare,
                            closure_seen,
                        );
                        total.own_bytes = total.own_bytes.saturating_add(own);
                        total.closure_extra = total.closure_extra.saturating_add(extra);
                    }
                }
            }
        }
        let Some((next_el, next_mask, next_ctx)) = next_item else {
            return total;
        };
        cur = next_el;
        mask = next_mask;
        cur_ctx = next_ctx;
    }
}

#[doc(hidden)] pub fn seal_memo_el(
    el: &mut El,
    scale: f32,
    shared_root: Option<&El>,
    hashes: &mut Vec<u64>,
    closure_seen: &mut rune_core::HashSet<usize>,
    shared_extra_seen: &mut rune_core::HashMap<usize, usize>,
) -> SubtreeSeal {
    let mut work = Vec::new();
    seal_memo_el_with(
        el, scale, SealCtx::default(), shared_root, hashes, closure_seen, shared_extra_seen, &mut work,
    )
}

fn seal_memo_node(
    el: &mut El,
    scale: f32,
    node_ctx: SealCtx,
    shared_root: Option<&El>,
    hashes: &mut Vec<u64>,
    closure_seen: &mut rune_core::HashSet<usize>,
    shared_extra_seen: &mut rune_core::HashMap<usize, usize>,
) -> (SubtreeSeal, bool, Option<DeferredHandlers>) {
    if let Some(t) = el.text.as_mut() {
        crate::el::TextSpec::seal_for_memo(
            t, scale, el.cold.input.is_some(), node_ctx.flow, node_ctx.secure,
        );
    }
    if el.children.capacity() > el.children.len() {
        el.children.shrink_to_fit();
    }

    let mut flags = SealFlags::EMPTY;
    let mut closure_extra = 0usize;
    let max_sub = el.cold.memo_ref().map_or(0, |b| b.max_subtree_bytes);
    let mut seal_portals = false;
    let (cold_shared, cold_rare_shared, a11y_more_shared) = {
        let shared = shared_root.or_else(|| el.cold.memo_ref().map(|b| &b.root));
        let cs = shared.is_some_and(|r| crate::el::ElColdSlot::cold_ptr_eq(&el.cold, &r.cold));
        let (crs, ams) = if cs {
            (true, true)
        } else if let (Some(c), Some(sc)) = (el.cold.get(), shared.and_then(|r| r.cold.get())) {
            (
                crate::cold::Cold::ptr_eq(&c.rare, &sc.rare),
                matches!((c.a11y.more.as_ref(), sc.a11y.more.as_ref()), (Some(a), Some(b)) if a.rc_addr() == b.rc_addr()),
            )
        } else {
            (false, false)
        };
        (cs, crs, ams)
    };
    let has_portal_entries = el
        .cold
        .get()
        .is_some_and(|c| c.portal.as_deref().is_some_and(|p| !p.portals.is_empty()));
    if has_portal_entries {
        if !cold_rare_shared {
            if let Some(r) = el.cold.rare_get_mut_if_some()
                && let Some(p) = r.portal.as_deref_mut()
            {
                if p.portals.capacity() > p.portals.len() {
                    p.portals.shrink_to_fit();
                }
                seal_portals = true;
            }
        } else if let Some(c) = el.cold.get()
            && let Some(p) = c.portal.as_deref()
        {
            if let Some(bits) = p.cached_portal_flags() {
                flags = flags.union(SealFlags::from_bits(bits));
            } else {
                let mut visited = None;
                for entry in &p.portals {
                    scan_portal_content_flags(&entry.content, &mut flags, &mut visited);
                    if flags.has_all(SealFlags::PORTAL_PROPAGATE) {
                        break;
                    }
                }
            }
        }
    }

    let mut bytes = vec_cap_bytes(&el.children);
    let shared = shared_root.or_else(|| el.cold.memo_ref().map(|b| &b.root));
    if let Some(k) = el.key.shared_str() {
        bytes = bytes.saturating_add(k.len());
    }
    if el_has_own_extra_tail(el) {
        flags.insert_if(SealFlags::HAS_EXTRA_TAIL, true);
    }
    if el.flags.has(crate::el::ElFlags::IME_CURSOR) {
        flags.insert_if(SealFlags::HAS_INPUT_OR_IME, true);
    }
    if let Some(b) = el.cold.memo_ref() {
        let m = &b.children;
        flags.insert_if(SealFlags::FOCUSED_INPUT, m.focused_input);
        flags.insert_if(SealFlags::HAS_INPUT_OR_IME, m.focused_input || m.has_input_or_ime);
        flags.insert_if(SealFlags::DUPLICATE_KEYS, m.duplicate_keys);
        flags.insert_if(SealFlags::HAS_PORTAL, m.has_portal);
        flags.insert_if(SealFlags::HAS_OVERLAY_TARGET, m.has_overlay_target);
        flags.insert_if(SealFlags::NOT_REUSABLE, !m.reusable || m.duplicate_keys);
        flags.insert_if(SealFlags::HAS_PATH_BIND, m.has_path_bind);
        flags.insert_if(SealFlags::HAS_PIXELS, m.has_pixels);
        flags.insert_if(SealFlags::HAS_SURFACE, m.has_surface);
        flags.insert_if(SealFlags::HAS_RETAINED, m.has_retained);
        flags.insert_if(SealFlags::HAS_NESTED_MEMO, true);
        flags.insert_if(SealFlags::HAS_EXTRA_TAIL, built_has_extra_tail(b));
    }
    if let Some(st) = shared.and_then(|r| r.text.as_ref())
        && let Some(stc) = st.cold.get()
        && let Some(str_rare) = stc.rare.get()
        && let Some(sex) = str_rare.extra.get()
        && may_share_text_extra(st, stc, str_rare)
    {
        // Mark wrapped/nested-memo tails as `0` so sibling order cannot double-count or double-refund.
        shared_extra_seen.insert(std::ptr::from_ref(sex).addr(), 0);
    }
    if let Some(ts) = el.text.as_ref() {
        let t = &**ts;
        if t.redacted {
            flags.insert_if(SealFlags::NOT_REUSABLE, true);
        }
        if let Some(tc) = t.cold.get()
            && tc.pills.iter().any(crate::text::PillChip::has_image)
        {
            flags.insert_if(SealFlags::HAS_PIXELS, true);
        }
        let text_shared = shared.is_some_and(|r| {
            r.text.as_ref().is_some_and(|st| crate::cold::SharedBox::ptr_eq(ts, st))
        });
        if !text_shared {
            bytes = bytes
                .saturating_add(std::mem::size_of::<crate::el::TextSpec>())
                .saturating_add(t.content.capacity())
                .saturating_add(t.spans.owned_heap_bytes());
            if let Some(tc) = t.cold.get() {
                bytes = bytes.saturating_add(std::mem::size_of_val(tc)).saturating_add(tc.isolates_heap_bytes());
                if let Some(prefix) = &tc.copy_prefix {
                    bytes = bytes.saturating_add(prefix.len());
                }
                if let Some(tr) = tc.rare.get() {
                    let may_share = tr.extra.get().is_some() && may_share_text_extra(ts, tc, tr);
                    bytes = bytes.saturating_add(text_rare_heap_bytes(
                        tr,
                        may_share,
                        shared_extra_seen,
                    ));
                }
            }
        }
    }
    if let Some(sv) = shared
        && let Some(sex) = sv.vis.cold.extra_get()
        && let Some(svc) = sex.cold.get()
        && let Some(svr) = svc.rare.get()
        && let Some(svre) = svr.extra.get()
        && may_share_visual_rare_extra(&sv.vis.cold, sex, svc, svr)
    {
        // Mark wrapped/nested-memo tails as `0` so sibling order cannot double-count or double-refund.
        shared_extra_seen.insert(std::ptr::from_ref(svre).addr(), 0);
    }
    if let Some(ex) = el.vis.cold.extra_get() {
        if !shared
            .is_some_and(|r| crate::el::VisualColdSlot::extra_ptr_eq(&el.vis.cold, &r.vis.cold))
        {
            bytes = bytes.saturating_add(std::mem::size_of_val(ex));
        }
        if let Some(vc) = ex.cold.get() {
            if let Some(vre) = vc.rare.get().and_then(|vr| vr.extra.get()) {
                if vre.pixels.is_some() || vre.image_menu.is_some() {
                    flags.insert_if(SealFlags::HAS_PIXELS, true);
                }
                if vc.has_surface() {
                    flags.insert_if(SealFlags::HAS_SURFACE, true);
                }
            }
            if !shared
                .is_some_and(|r| crate::el::VisualColdSlot::cold_ptr_eq(&el.vis.cold, &r.vis.cold))
            {
                bytes = bytes.saturating_add(std::mem::size_of_val(vc));
                if let Some(vr) = vc.rare.get()
                    && !shared.is_some_and(|r| {
                        r.vis
                            .cold
                            .get()
                            .is_some_and(|svc| crate::cold::Cold::ptr_eq(&vc.rare, &svc.rare))
                    })
                {
                    let may_share = vr.extra.get().is_some()
                        && may_share_visual_rare_extra(&el.vis.cold, ex, vc, vr);
                    bytes = bytes
                        .saturating_add(2 * std::mem::size_of::<usize>())
                        .saturating_add(visual_rare_heap_bytes(vr, may_share, shared_extra_seen));
                }
            }
        }
    }
    let mut deferred_handlers = None;
    if let Some(h) = el.handlers.get() {
        if h.rare_get().is_some_and(|r| r.modal.is_some()) {
            flags.insert_if(SealFlags::NOT_REUSABLE, true);
        }
        if !shared.is_some_and(|r| crate::cold::Cold::ptr_eq(&el.handlers, &r.handlers)) {
            let shared_mid = shared.is_some_and(|r| {
                r.handlers
                    .get()
                    .is_some_and(|sh| crate::cold::Cold::ptr_eq(&h.mid, &sh.mid))
            });
            let shared_rare = shared_mid
                || shared.is_some_and(|r| {
                    r.handlers.get().is_some_and(|sh| {
                        matches!(
                            (h.mid.get(), sh.mid.get()),
                            (Some(m), Some(sm)) if crate::cold::Cold::ptr_eq(&m.rare, &sm.rare)
                        )
                    })
                });
            if seal_portals {
                // Defer host handler accounting until after uniquely owned `p.portals` finish
                // sealing so `closure_seen` deduplication matches the original recursive walk.
                deferred_handlers = Some(DeferredHandlers {
                    handlers: el.handlers.clone(),
                    shared: shared.map_or(crate::cold::Cold::NONE, |r| r.handlers.clone()),
                    shared_mid,
                    shared_rare,
                });
            } else {
                let (own, extra) = account_handlers(
                    h,
                    shared.and_then(|r| r.handlers.get()),
                    shared_mid,
                    shared_rare,
                    closure_seen,
                );
                bytes = bytes.saturating_add(own);
                closure_extra = closure_extra.saturating_add(extra);
            }
        }
    }
    if let Some(sr) = shared
        && let Some(sm) = sr.cold.get().and_then(|sc| sc.a11y.more.as_ref())
        && (sm.strong_count() > 1 || cold_slot_shared(&sr.cold))
    {
        shared_extra_seen.insert(sm.rc_addr(), 0);
    }
    if let Some(c) = el.cold.get() {
        let mut cold_reusable =
            !c.a11y.secure && c.input.as_ref().is_none_or(|i| !i.edit.is_secure());
        if let Some(r) = c.rare.get() {
            let indexed = r.virtual_rows.is_some();
            cold_reusable &= (r.virtual_estimate.is_none() || indexed)
                && r.virtual_items.is_none()
                && r.retained.is_none()
                && (r.growth.is_none() || indexed)
                && r.aspect_fit <= 0.0
                && r.above.is_none()
                && r.portal.is_none();
            if r.on_path.is_some() {
                flags.insert_if(SealFlags::HAS_PATH_BIND, true);
            }
            if r.retained.is_some() {
                flags.insert_if(SealFlags::HAS_RETAINED, true);
            }
            if let Some(p) = r.portal.as_deref() {
                flags.insert_if(SealFlags::HAS_PORTAL, !p.portals.is_empty());
                flags.insert_if(SealFlags::HAS_OVERLAY_TARGET, p.overlay_target.is_some());
            }
        }
        if !cold_reusable {
            flags.insert_if(SealFlags::NOT_REUSABLE, true);
        }
        if let Some(inp) = c.input.as_deref() {
            flags.insert_if(SealFlags::HAS_INPUT_OR_IME, true);
            if inp.edit.focused {
                flags.insert_if(SealFlags::FOCUSED_INPUT, true);
            }
            if inp.has_pixel_closures() {
                flags.insert_if(SealFlags::HAS_PIXELS, true);
            }
        }
        if !cold_shared {
            bytes = bytes.saturating_add(cold_heap_bytes(c, cold_rare_shared, a11y_more_shared, cold_slot_shared(&el.cold), shared_extra_seen));
        }
    }

    if !flags.has(SealFlags::DUPLICATE_KEYS)
        && el.cold.get().is_none_or(|c| c.virtual_estimate.is_none())
        && !(el.memo_children().is_some() && el.children.is_empty())
    {
        let shared_kids: &[El] = el.memo_children().map_or(&[], |m| &m.children);
        if !crate::input::key_diagnostics::unique(shared_kids, &el.children, hashes) {
            flags.insert_if(SealFlags::DUPLICATE_KEYS, true);
        }
    }

    (
        SubtreeSeal {
            flags,
            own_bytes: bytes,
            closure_extra,
            max_sub,
        },
        seal_portals,
        deferred_handlers,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::el::{LineFill, TextCold, TextExtra, TextRare, VisualCold, VisualRare, VisualRareExtra, col, el, text};

    #[test]
    fn seal_memo_deduplicates_shared_text_extra_across_siblings_and_wrappers() {
        let make_base = || {
            let mut t = text("hello world");
            for _ in 0..32u32 {
                t = t.line_fill(LineFill::new(0, 5).bg(crate::Color::WHITE));
            }
            t.text_help(0..5, "x".repeat(4096))
                .on_link_hover(|_: &mut (), _, _, _| {})
        };
        let base = make_base();
        let expected_extra = 2 * std::mem::size_of::<usize>()
            + base
                .text
                .as_deref()
                .unwrap()
                .cold
                .rare
                .extra
                .get()
                .unwrap()
                .retained_bytes()
            + CLOSURE_BOX_BYTES;
        assert!(expected_extra > 4096 + std::mem::size_of::<TextExtra>());

        let a_shared = base.clone().key("a").uncopied(0..1);
        let b_shared = base.key("b").uncopied(2..3);
        assert_eq!(a_shared.text.as_deref().unwrap().cold.rare.strong_count(), 1);
        assert_eq!(a_shared.text.as_deref().unwrap().cold.rare.extra.strong_count(), 2);
        let (shared_built, _) =
            super::super::Built::new(col().child(a_shared).child(b_shared), 1.0, false, None);

        let a_distinct = make_base().key("a").uncopied(0..1);
        let b_distinct = make_base().key("b").uncopied(2..3);
        let (distinct_built, _) =
            super::super::Built::new(col().child(a_distinct).child(b_distinct), 1.0, false, None);

        assert_eq!(
            distinct_built.own_bytes - shared_built.own_bytes,
            expected_extra,
            "two siblings sharing Rc<TextExtra> must charge TextExtra once, not twice",
        );

        let inner_root = make_base();
        let mut outer_root = inner_root.clone().uncopied(0..1);
        let mut hashes = Vec::new();
        let mut seen = rune_core::HashSet::default();
        let mut extra_seen = rune_core::HashMap::default();
        let wrapped_seal = seal_memo_el(
            &mut outer_root,
            1.0,
            Some(&inner_root),
            &mut hashes,
            &mut seen,
            &mut extra_seen,
        );
        assert_eq!(extra_seen.values().copied().sum::<usize>(), 0);
        let mut unshared_outer = make_base().uncopied(0..1);
        let mut hashes = Vec::new();
        let mut seen = rune_core::HashSet::default();
        let mut extra_seen = rune_core::HashMap::default();
        let unshared_seal = seal_memo_el(
            &mut unshared_outer,
            1.0,
            None,
            &mut hashes,
            &mut seen,
            &mut extra_seen,
        );
        assert_eq!(
            unshared_seal.own_bytes - wrapped_seal.own_bytes,
            expected_extra,
            "wrapped memo sharing Rc<TextExtra> must skip counting TextExtra",
        );
        assert!(
            wrapped_seal.own_bytes
                >= std::mem::size_of::<TextCold>() + std::mem::size_of::<TextRare>()
        );

        // Sibling ordering against a nested inner memo placeholder must not affect `own_bytes`,
        // and multiple inner memos referencing the same `Rc<TextExtra>` must not double-subtract.
        let (inner_built, _) = super::super::Built::new(make_base(), 1.0, false, None);
        let (clone_first, _) = super::super::Built::new(
            col()
                .child(inner_built.root.clone().key("c").uncopied(0..1))
                .child(inner_built.placeholder(Some(std::rc::Rc::from("m")))),
            1.0,
            false,
            None,
        );
        let (memo_first, _) = super::super::Built::new(
            col()
                .child(inner_built.placeholder(Some(std::rc::Rc::from("m"))))
                .child(inner_built.root.clone().key("c").uncopied(0..1)),
            1.0,
            false,
            None,
        );
        let (distinct_sib, _) = super::super::Built::new(
            col()
                .child(make_base().key("c").uncopied(0..1))
                .child(inner_built.placeholder(Some(std::rc::Rc::from("m")))),
            1.0,
            false,
            None,
        );
        assert_eq!(
            clone_first.own_bytes, memo_first.own_bytes,
            "sibling order between CoW-cloned text and nested memo must match exactly",
        );
        assert_eq!(
            distinct_sib.own_bytes - clone_first.own_bytes,
            expected_extra,
            "nested memo must suppress charging shared TextExtra on preceding sibling",
        );
        let (two_memos, _) = super::super::Built::new(
            col()
                .child(inner_built.root.clone().key("c").uncopied(0..1))
                .child(inner_built.placeholder(Some(std::rc::Rc::from("m1"))))
                .child(inner_built.placeholder(Some(std::rc::Rc::from("m2")))),
            1.0,
            false,
            None,
        );
        let (two_memos_distinct, _) = super::super::Built::new(
            col()
                .child(make_base().key("c").uncopied(0..1))
                .child(inner_built.placeholder(Some(std::rc::Rc::from("m1"))))
                .child(inner_built.placeholder(Some(std::rc::Rc::from("m2")))),
            1.0,
            false,
            None,
        );
        assert_eq!(
            two_memos_distinct.own_bytes - two_memos.own_bytes,
            expected_extra,
            "two inner memos referencing the same TextExtra must not double-subtract",
        );

        // Unique TextExtra leaves `shared_extra_seen` unallocated (zero map overhead).
        let mut unique = make_base();
        let mut hashes = Vec::new();
        let mut seen = rune_core::HashSet::default();
        let mut extra_seen = rune_core::HashMap::default();
        let unique_seal =
            seal_memo_el(&mut unique, 1.0, None, &mut hashes, &mut seen, &mut extra_seen);
        assert!(unique_seal.own_bytes >= expected_extra);
        assert_eq!(seen.capacity(), 0);
        assert_eq!(extra_seen.capacity(), 0);
    }

    #[test]
    fn seal_memo_deduplicates_shared_visual_rare_extra_across_siblings_and_wrappers() {
        let make_base = || {
            el().cutout_circles((0..64).map(|i| ([i as f32, 0.0], 2.0, 4.0)))
                .outline(1.0, 2.0, crate::Color::WHITE)
                .backdrop_blur(4.0)
        };
        let base = make_base();
        let expected_extra = 2 * std::mem::size_of::<usize>()
            + base.vis.cold.rare_extra_get().unwrap().retained_bytes();
        assert!(expected_extra >= 64 * std::mem::size_of::<[f32; 4]>() + std::mem::size_of::<VisualRareExtra>());

        let a_shared = base.clone().key("a").offset(1.0, 2.0);
        let b_shared = base.key("b").offset(3.0, 4.0);
        assert_eq!(a_shared.vis.cold.get().unwrap().rare.strong_count(), 1);
        assert_eq!(a_shared.vis.cold.rare_get().unwrap().extra.strong_count(), 2);
        let (shared_built, _) =
            super::super::Built::new(col().child(a_shared).child(b_shared), 1.0, false, None);

        let a_distinct = make_base().key("a").offset(1.0, 2.0);
        let b_distinct = make_base().key("b").offset(3.0, 4.0);
        let (distinct_built, _) =
            super::super::Built::new(col().child(a_distinct).child(b_distinct), 1.0, false, None);

        assert_eq!(
            distinct_built.own_bytes - shared_built.own_bytes,
            expected_extra,
            "two siblings sharing Rc<VisualRareExtra> must charge VisualRareExtra once, not twice",
        );

        let inner_root = make_base();
        let mut outer_root = inner_root.clone().offset(1.0, 2.0);
        let mut hashes = Vec::new();
        let mut seen = rune_core::HashSet::default();
        let mut extra_seen = rune_core::HashMap::default();
        let wrapped_seal = seal_memo_el(
            &mut outer_root,
            1.0,
            Some(&inner_root),
            &mut hashes,
            &mut seen,
            &mut extra_seen,
        );
        assert_eq!(extra_seen.values().copied().sum::<usize>(), 0);
        let mut unshared_outer = make_base().offset(1.0, 2.0);
        let mut hashes = Vec::new();
        let mut seen = rune_core::HashSet::default();
        let mut extra_seen = rune_core::HashMap::default();
        let unshared_seal = seal_memo_el(
            &mut unshared_outer,
            1.0,
            None,
            &mut hashes,
            &mut seen,
            &mut extra_seen,
        );
        assert_eq!(
            unshared_seal.own_bytes - wrapped_seal.own_bytes,
            expected_extra,
            "wrapped memo sharing Rc<VisualRareExtra> must skip counting VisualRareExtra",
        );
        assert!(
            wrapped_seal.own_bytes
                >= std::mem::size_of::<VisualCold>() + std::mem::size_of::<VisualRare>()
        );

        // Sibling ordering against a nested inner memo placeholder must not affect `own_bytes`,
        // and multiple inner memos referencing the same `Rc<VisualRareExtra>` must not double-subtract.
        let (inner_built, _) = super::super::Built::new(make_base(), 1.0, false, None);
        let (clone_first, _) = super::super::Built::new(
            col()
                .child(inner_built.root.clone().key("c").offset(1.0, 2.0))
                .child(inner_built.placeholder(Some(std::rc::Rc::from("m")))),
            1.0,
            false,
            None,
        );
        let (memo_first, _) = super::super::Built::new(
            col()
                .child(inner_built.placeholder(Some(std::rc::Rc::from("m"))))
                .child(inner_built.root.clone().key("c").offset(1.0, 2.0)),
            1.0,
            false,
            None,
        );
        let (distinct_sib, _) = super::super::Built::new(
            col()
                .child(make_base().key("c").offset(1.0, 2.0))
                .child(inner_built.placeholder(Some(std::rc::Rc::from("m")))),
            1.0,
            false,
            None,
        );
        assert_eq!(
            clone_first.own_bytes, memo_first.own_bytes,
            "sibling order between CoW-cloned visual and nested memo must match exactly",
        );
        assert_eq!(
            distinct_sib.own_bytes - clone_first.own_bytes,
            expected_extra,
            "nested memo must suppress charging shared VisualRareExtra on preceding sibling",
        );
        // Two distinct `Built` inner memos referencing the same `Rc<VisualRareExtra>` must not
        // double-subtract when paired with a CoW-cloned sibling.
        let (inner_a, _) = super::super::Built::new(
            inner_built.root.clone().key("a").offset(5.0, 0.0),
            1.0,
            false,
            None,
        );
        let (inner_b, _) = super::super::Built::new(
            inner_built.root.clone().key("b").offset(6.0, 0.0),
            1.0,
            false,
            None,
        );
        assert_ne!(inner_a.id, inner_b.id);
        let (two_memos, _) = super::super::Built::new(
            col()
                .child(inner_built.root.clone().key("c").offset(1.0, 2.0))
                .child(inner_a.placeholder(Some(std::rc::Rc::from("m1"))))
                .child(inner_b.placeholder(Some(std::rc::Rc::from("m2")))),
            1.0,
            false,
            None,
        );
        let (two_memos_distinct, _) = super::super::Built::new(
            col()
                .child(make_base().key("c").offset(1.0, 2.0))
                .child(inner_a.placeholder(Some(std::rc::Rc::from("m1"))))
                .child(inner_b.placeholder(Some(std::rc::Rc::from("m2")))),
            1.0,
            false,
            None,
        );
        assert_eq!(
            two_memos_distinct.own_bytes - two_memos.own_bytes,
            expected_extra,
            "two distinct inner memos referencing the same VisualRareExtra must not double-subtract",
        );

        // A sibling sharing `Rc<VisualRareExtra>` with a *descendant* of an inner memo (not its root)
        // must also be suppressed in both `[cloned, inner_memo]` and `[inner_memo, cloned]` orders,
        // while `Shared::has_extra_tail` keeps `Shared` at 32 B on 64-bit.
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<super::super::Shared>(), 32);
        let (nested_inner, _) = super::super::Built::new(
            col().child(make_base().key("leaf")),
            1.0,
            false,
            None,
        );
        assert!(nested_inner.children.has_extra_tail);
        let (plain_inner, _) = super::super::Built::new(col().child(el().key("p")), 1.0, false, None);
        assert!(!plain_inner.children.has_extra_tail);
        let leaf_clone = || nested_inner.children.children[0].clone().key("sib").offset(1.0, 2.0);
        let (desc_clone_first, _) = super::super::Built::new(
            col()
                .child(leaf_clone())
                .child(nested_inner.placeholder(Some(std::rc::Rc::from("m")))),
            1.0,
            false,
            None,
        );
        let (desc_memo_first, _) = super::super::Built::new(
            col()
                .child(nested_inner.placeholder(Some(std::rc::Rc::from("m"))))
                .child(leaf_clone()),
            1.0,
            false,
            None,
        );
        let (desc_distinct, _) = super::super::Built::new(
            col()
                .child(make_base().key("sib").offset(1.0, 2.0))
                .child(nested_inner.placeholder(Some(std::rc::Rc::from("m")))),
            1.0,
            false,
            None,
        );
        assert_eq!(
            desc_clone_first.own_bytes, desc_memo_first.own_bytes,
            "descendant-shared VisualRareExtra must be order-independent",
        );
        assert_eq!(
            desc_distinct.own_bytes - desc_clone_first.own_bytes,
            expected_extra,
            "inner memo descendant must suppress charging shared VisualRareExtra on sibling",
        );

        // Two siblings sharing a tail with each other (NOT inside the inner memo) still charge once.
        let outside = make_base();
        let (outside_shared, _) = super::super::Built::new(
            col()
                .child(outside.clone().key("x").offset(1.0, 0.0))
                .child(outside.key("y").offset(2.0, 0.0))
                .child(plain_inner.placeholder(Some(std::rc::Rc::from("p")))),
            1.0,
            false,
            None,
        );
        let (outside_distinct, _) = super::super::Built::new(
            col()
                .child(make_base().key("x").offset(1.0, 0.0))
                .child(make_base().key("y").offset(2.0, 0.0))
                .child(plain_inner.placeholder(Some(std::rc::Rc::from("p")))),
            1.0,
            false,
            None,
        );
        assert_eq!(
            outside_distinct.own_bytes - outside_shared.own_bytes,
            expected_extra,
            "outer-only sibling-shared tail must remain charged once alongside a plain inner memo",
        );

        // Unique VisualRareExtra leaves `shared_extra_seen` unallocated (zero map overhead).
        let mut unique = make_base();
        let mut hashes = Vec::new();
        let mut seen = rune_core::HashSet::default();
        let mut extra_seen = rune_core::HashMap::default();
        let unique_seal =
            seal_memo_el(&mut unique, 1.0, None, &mut hashes, &mut seen, &mut extra_seen);
        assert!(unique_seal.own_bytes >= expected_extra);
        assert_eq!(seen.capacity(), 0);
        assert_eq!(extra_seen.capacity(), 0);
    }

    #[test]
    fn scan_portal_deduplicates_depth_32_memo_and_shared_el_dags() {
        const POPOVERS: crate::el::OverlayTarget = crate::el::OverlayTarget::new("test-popovers");

        let build_memo_dag = |leaf: El| {
            let (mut m, _) = super::super::Built::new(el().portal(POPOVERS, leaf), 1.0, false, None);
            for _ in 0..32 {
                let body = crate::el::row()
                    .child(m.placeholder(Some(std::rc::Rc::from("a"))))
                    .child(m.placeholder(Some(std::rc::Rc::from("b"))));
                m = super::super::Built::new(el().portal(POPOVERS, body), 1.0, false, None).0;
            }
            m
        };

        // Empty-leaf depth-32 portal-bearing memo DAG reads sealed `ElPortalCold::sealed_flags`
        // in O(1) without allocating `visited` or setting stray flags (`HAS_EXTRA_TAIL` is
        // conservatively true because portal roots set it in `built_has_extra_tail`).
        let empty_memo = build_memo_dag(el());
        assert!(empty_memo.has_portal);
        assert!(!empty_memo.reusable);
        assert!(!empty_memo.has_path_bind);
        assert!(!empty_memo.has_pixels);
        assert!(!empty_memo.has_surface);
        assert!(!empty_memo.has_retained);
        assert!(!empty_memo.has_overlay_target);
        assert!(!empty_memo.children.focused_input);
        assert!(!empty_memo.children.has_input_or_ime);
        assert!(!empty_memo.children.duplicate_keys);
        let mut flags = SealFlags::EMPTY;
        let mut visited = None;
        let top_content = &empty_memo.root.cold.get().unwrap().portal.as_deref().unwrap().portals[0].content;
        scan_portal_content_flags(top_content, &mut flags, &mut visited);
        assert_eq!(flags.0, SealFlags::HAS_NESTED_MEMO.0 | SealFlags::HAS_EXTRA_TAIL.0);
        assert!(visited.is_none());

        // A flag on the deepest leaf (directly or inside a nested memo's children) still
        // propagates through all 32 shared portal-memo levels and direct root wrapping.
        let bound_memo = build_memo_dag(el().bind_path(|_, _| {}));
        assert!(bound_memo.has_path_bind);
        assert!(!bound_memo.has_pixels && !bound_memo.has_surface && !bound_memo.has_retained);
        let (wrapped_bound, _) = super::super::Built::new(
            bound_memo.placeholder(None).offset(1.0, 0.0),
            1.0,
            false,
            None,
        );
        assert!(wrapped_bound.has_path_bind);
        let (leaf_memo, _) =
            super::super::Built::new(col().child(el().bind_path(|_, _| {})), 1.0, false, None);
        let nested_leaf_memo =
            build_memo_dag(leaf_memo.placeholder(Some(std::rc::Rc::from("leaf"))));
        assert!(nested_leaf_memo.has_path_bind);

        // Plain cloned-`El` depth-32 portal DAG (no `Memo`), including CoW-split `ElCold` sharing
        // `Cold<ElRare>`: empty leaf keeps `SealFlags::EMPTY` (no false `HAS_EXTRA_TAIL`), while a
        // deep `TextExtra` tail propagates cleanly.
        let build_el_dag = |leaf: El, split_cold: bool| {
            let mut node = el().portal(POPOVERS, leaf);
            for _ in 0..32 {
                let mut a = node.clone().key("a");
                let b = node.key("b");
                if split_cold {
                    a.cold.get_mut().trace_name = Some("split");
                }
                node = el().portal(POPOVERS, crate::el::row().child(a).child(b));
            }
            node
        };
        let empty_el = build_el_dag(el(), false);
        let mut flags = SealFlags::EMPTY;
        let mut visited = None;
        scan_portal_content_flags(&empty_el, &mut flags, &mut visited);
        assert_eq!(flags.0, SealFlags::EMPTY.0);
        assert_eq!(visited.as_ref().map(|s| s.len()), Some(32));

        let tail_el = build_el_dag(text("leaf").text_help(0..4, "tip"), true);
        let mut flags = SealFlags::EMPTY;
        let mut visited = None;
        scan_portal_content_flags(&tail_el, &mut flags, &mut visited);
        assert_eq!(flags.0, SealFlags::HAS_EXTRA_TAIL.0);
        assert_eq!(visited.as_ref().map(|s| s.len()), Some(32));

        // Skipping a previously visited `ElPortalCold` still checks the second host's own flags.
        let first_host = el().portal(POPOVERS, el()).key("h1");
        let second_host = first_host
            .clone()
            .key("h2")
            .cutout_circles([([0.0, 0.0], 2.0, 4.0)])
            .outline(1.0, 2.0, crate::Color::WHITE)
            .backdrop_blur(4.0);
        let mut flags = SealFlags::EMPTY;
        let mut visited = None;
        scan_portal_content_flags(
            &crate::el::row().child(first_host).child(second_host),
            &mut flags,
            &mut visited,
        );
        assert_eq!(flags.0, SealFlags::HAS_EXTRA_TAIL.0);
        assert_eq!(visited.as_ref().map(|s| s.len()), Some(1));

        // A single surviving memo placeholder paired with a clone of `Built::root` shares
        // `root.cold` (`Memo` rc strong_count == 1, inner `Cold` rc strong_count == 2):
        // `cold_portal_may_share` still reports sharing while sealed flags avoid allocating
        // `visited`.
        let (only_memo, _) =
            super::super::Built::new(el().portal(POPOVERS, el()), 1.0, false, None);
        let root_clone = only_memo.root.clone().key("r");
        let holder = only_memo.placeholder(Some(std::rc::Rc::from("h")));
        drop(only_memo);
        assert!(cold_portal_may_share(&holder.cold, holder.cold.get().unwrap()));
        assert!(cold_portal_may_share(&root_clone.cold, root_clone.cold.get().unwrap()));
        let mut flags = SealFlags::EMPTY;
        let mut visited = None;
        scan_portal_content_flags(
            &crate::el::row().child(holder).child(root_clone),
            &mut flags,
            &mut visited,
        );
        assert_eq!(flags.0, SealFlags::HAS_NESTED_MEMO.0 | SealFlags::HAS_EXTRA_TAIL.0);
        assert!(visited.is_none());

        // Unique portals, nested non-portal memos, and `overlay_target`-only shared nodes leave
        // `visited` unallocated (`None`), and a saturated `PORTAL_PROPAGATE` mask exits early.
        let (plain_memo, _) = super::super::Built::new(col().child(el()), 1.0, false, None);
        let shared_target = el().overlay_target(POPOVERS);
        let unique_tree = el().portal(
            POPOVERS,
            col()
                .child(plain_memo.placeholder(Some(std::rc::Rc::from("p"))))
                .child(shared_target.clone().key("t1"))
                .child(shared_target.key("t2"))
                .child(el().portal(POPOVERS, el())),
        );
        let mut flags = SealFlags::EMPTY;
        let mut visited = None;
        scan_portal_content_flags(&unique_tree, &mut flags, &mut visited);
        assert!(visited.is_none());
        assert_eq!(flags.0, SealFlags::HAS_NESTED_MEMO.0);

        let mut full_flags = SealFlags::PORTAL_PROPAGATE;
        let mut visited = None;
        scan_portal_content_flags(&empty_el, &mut full_flags, &mut visited);
        assert!(visited.is_none());
        assert_eq!(full_flags.0, SealFlags::PORTAL_PROPAGATE.0);
    }

    #[test]
    fn seal_memo_handles_deep_nesting_and_portal_flag_masks_iteratively() {
        const POPOVERS: crate::el::OverlayTarget = crate::el::OverlayTarget::new("deep-popovers");

        let mut tree = el().portal(
            POPOVERS,
            col()
                .child(el().key("dup"))
                .child(el().key("dup"))
                .child(el().overlay_target(POPOVERS))
                .child(el().bind_path(|_, _| {})),
        );
        for _ in 0..2_048 {
            tree = crate::el::row().child(el()).child(col().child(tree));
        }
        let (built, _) = super::super::Built::new(tree, 1.0, false, None);
        assert!(built.has_portal);
        assert!(built.has_path_bind);
        assert!(!built.has_overlay_target);
        assert!(!built.children.duplicate_keys);
        assert!(!built.reusable);
        assert!(built.own_bytes >= 2_048 * 3 * std::mem::size_of::<El>());
    }

    #[test]
    fn seal_memo_accounts_portals_before_host_handlers_before_children() {
        const POPOVERS: crate::el::OverlayTarget = crate::el::OverlayTarget::new("order-popovers");

        let payload = [9u8; 256];
        let shared_press = el().on_press(move |_: &mut ()| {
            std::hint::black_box(payload);
        });
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let portal_first = (rc_hdr + 256) - CLOSURE_BOX_BYTES;
        let host_first = (2 * rc_hdr + 256) - 2 * CLOSURE_BOX_BYTES;
        #[cfg(target_pointer_width = "64")]
        assert_eq!((portal_first, host_first), (208, 160));

        // Portal shares the host's 256 B `on_press` while the host also adds an empty
        // `on_secondary_press`: portal seals first (`208` B on 64-bit, not `160` B).
        let host_with_portal = shared_press
            .clone()
            .on_secondary_press(|_: &mut (), _, _| {})
            .portal(POPOVERS, shared_press.clone());
        let (nested_portal_built, _) =
            super::super::Built::new(col().child(host_with_portal.clone()), 1.0, false, None);
        assert_eq!(nested_portal_built.closure_extra_bytes, portal_first);
        let (root_portal_built, _) =
            super::super::Built::new(host_with_portal, 1.0, false, None);
        assert_eq!(root_portal_built.closure_extra_bytes, portal_first);

        // Wrapped inner memo placeholder with an added portal still seals the portal before
        // pre-seeding the inner memo's shared handlers and accounting the host's handlers.
        let (inner, _) = super::super::Built::new(shared_press.clone(), 1.0, false, None);
        let wrapped_portal = inner
            .placeholder(None)
            .on_secondary_press(|_: &mut (), _, _| {})
            .portal(POPOVERS, shared_press.clone());
        let (wrapped_built, _) =
            super::super::Built::new(col().child(wrapped_portal), 1.0, false, None);
        assert_eq!(wrapped_built.closure_extra_bytes, portal_first);

        // With an empty portal and `shared_press` on a child, deferred host handlers still run
        // before `el.children` (`160` B on 64-bit, not `208` B).
        let host_then_child = shared_press
            .clone()
            .on_secondary_press(|_: &mut (), _, _| {})
            .portal(POPOVERS, el())
            .child(shared_press);
        let (host_child_built, _) =
            super::super::Built::new(col().child(host_then_child), 1.0, false, None);
        assert_eq!(host_child_built.closure_extra_bytes, host_first);
    }

    #[test]
    fn seal_memo_skips_prekey_for_isolates_and_non_bare_pills() {
        let bare_pill = crate::text::PillChip {
            start: 0,
            end: 5,
            icon: None,
            icon_anim_rate: None,
            icon_playback: None,
            image: None,
            bg: None,
            fg: None,
            ring: None,
            radius: None,
            pad_x: None,
            margin_x: None,
            bare: Some(Box::new(crate::text::BareIcon {
                size: 12.0,
                gap: 0.0,
                radius: 0.0,
                image: None,
                replace: None,
                label: None,
                help: None,
            })),
        };
        let mut with_bare = text("hello world");
        with_bare.text.as_mut().unwrap().cold.pills.push(bare_pill);

        let (plain_built, _) = super::super::Built::new(text("hello world"), 1.0, false, None);
        let plain_spec = plain_built.root.text.as_deref().unwrap();
        assert_eq!(
            plain_spec.shape(),
            Some((1.0f32.to_bits(), plain_spec.fresh_shape_key_for("hello world", 1.0))),
        );

        let (iso_built, _) = super::super::Built::new(
            text("hello world").isolate(0..5, crate::Direction::Ltr),
            1.0,
            false,
            None,
        );
        let iso_spec = iso_built.root.text.as_deref().unwrap();
        assert_eq!(iso_spec.content, "\u{2066}hello\u{2069} world");
        assert!(iso_spec.cold.get().unwrap().isolates.is_none());
        assert!(iso_spec.cold.rare.extra.is_empty());
        assert!(iso_spec.flags.has_sealed_isolates());
        assert_eq!(
            iso_spec.shape(),
            Some((1.0f32.to_bits(), iso_spec.fresh_shape_key_for("\u{2066}hello\u{2069} world", 1.0))),
        );

        let (pill_built, _) = super::super::Built::new(
            text("hello world").pill(0..5, crate::el::PillStyle::new()),
            1.0,
            false,
            None,
        );
        assert!(pill_built.root.text.as_deref().unwrap().shape().is_none());

        let (bare_built, _) = super::super::Built::new(with_bare, 1.0, false, None);
        assert!(bare_built.root.text.as_deref().unwrap().shape().is_some());
    }

    #[test]
    fn seal_memo_preapplies_explicit_dir_only_when_safe() {
        use crate::Direction;
        use crate::cold::SharedBox;
        use crate::el::{Flow, OverlayTarget, TextDir, text_input};
        const POPOVERS: OverlayTarget = OverlayTarget::new("seal-dir-popovers");

        // Pre-keyed text preserves a valid shape key when explicit `Ltr` is pre-applied.
        let mut prekeyed = text("hello").dir(Direction::Ltr);
        prekeyed.text.as_mut().unwrap().key_shape(2.0);
        let (pk_built, _) = super::super::Built::new(prekeyed, 2.0, false, None);
        let pk_spec = pk_built.root.text.as_deref().unwrap();
        assert_eq!(pk_spec.dir(), TextDir::Fixed(Flow::Ltr));
        assert_eq!(pk_spec.shape(), Some((2.0f32.to_bits(), pk_spec.fresh_shape_key_for("hello", 2.0))));

        // Root explicit `Ltr` flows into children; inner `Rtl` overrides; `Auto` clears;
        // `ByteOrder`, `Plaintext`, redacted, input, shared `TextSpec`, and portals stay untouched.
        let mut redacted = text("secret");
        redacted.text.as_mut().unwrap().redacted = true;
        let mut shared_orig = text("shared");
        shared_orig.text.as_mut().unwrap().key_shape(1.0);
        let shared_keep = shared_orig.text.as_ref().unwrap().clone();
        let edit = crate::edit::TextEdit::new("field");
        let tree = col()
            .dir(Direction::Ltr)
            .portal(POPOVERS, text("portal"))
            .child(text("inherited"))
            .child(col().dir(Direction::Rtl).child(text("inner_rtl")))
            .child(col().dir(Direction::Auto).child(text("under_auto")))
            .child(text("auto_leaf").dir(Direction::Auto))
            .child(text("byte_order").text_byte_order(true))
            .child(text("plaintext").dir_by_paragraph())
            .child(redacted)
            .child(text_input(&edit, crate::tok::TextStyle::new(14.0, 400.0)))
            .child(shared_orig)
            .child(text("hello world").isolate(0..5, Direction::Ltr))
            .child(text("hello world").pill(0..5, crate::el::PillStyle::new()));
        let (built, _) = super::super::Built::new(tree, 1.0, false, None);
        let kids = &built.children.children;
        let dir_of = |e: &El| e.text.as_deref().unwrap().dir();

        assert_eq!(dir_of(&kids[0]), TextDir::Fixed(Flow::Ltr));
        assert_eq!(dir_of(&kids[1].children[0]), TextDir::Fixed(Flow::Rtl));
        assert_eq!(dir_of(&kids[2].children[0]), TextDir::Auto);
        assert_eq!(dir_of(&kids[3]), TextDir::Auto);
        assert_eq!(dir_of(&kids[4]), TextDir::ByteOrder);
        assert_eq!(dir_of(&kids[5]), TextDir::Plaintext(None));
        assert_eq!(dir_of(&kids[6]), TextDir::Auto);
        assert_eq!(dir_of(&kids[7]), TextDir::Auto);
        assert!(SharedBox::ptr_eq(kids[8].text.as_ref().unwrap(), &shared_keep));
        assert_eq!(dir_of(&kids[8]), TextDir::Auto);
        // Isolated text gets explicit dir, sealed isolates, and prekey; non-bare pill stays unkeyed.
        assert_eq!(dir_of(&kids[9]), TextDir::Fixed(Flow::Ltr));
        let iso_kid = kids[9].text.as_deref().unwrap();
        assert_eq!(iso_kid.content, "\u{2066}hello\u{2069} world");
        assert!(iso_kid.cold.get().unwrap().isolates.is_none());
        assert_eq!(
            iso_kid.shape(),
            Some((1.0f32.to_bits(), iso_kid.fresh_shape_key_for("\u{2066}hello\u{2069} world", 1.0))),
        );
        assert_eq!(dir_of(&kids[10]), TextDir::Fixed(Flow::Ltr));
        assert!(kids[10].text.as_deref().unwrap().shape().is_none());
        let portal_leaf = &built.root.cold.portal.as_deref().unwrap().portals[0].content;
        assert_eq!(dir_of(portal_leaf), TextDir::Auto);

        // Undirected memo leaves `TextDir::Auto` untouched so an RTL outer parent wins later.
        let (undir, _) = super::super::Built::new(col().child(text("plain")), 1.0, false, None);
        assert_eq!(dir_of(&undir.children.children[0]), TextDir::Auto);
    }

    #[test]
    fn seal_memo_isolates_remaps_shrinks_and_respects_secure_and_sharing() {
        use crate::Direction;
        use crate::cold::SharedBox;
        use crate::el::{OverlayTarget, rich};
        use crate::text::{Span, SpanStyle};
        const POPOVERS: OverlayTarget = OverlayTarget::new("seal-iso-popovers");

        // Rich text with isolate and over-allocated TextRare vecs seals in place and trims slack.
        let mut item = rich("run npm now", vec![Span::new(4, 7).bold()])
            .isolate(4..7, Direction::Ltr);
        {
            let rare = &mut *item.text.as_mut().unwrap().cold.rare;
            rare.span_styles.reserve(16);
            rare.span_styles.push(SpanStyle::new(4, 7).letter_spacing(0.5));
            rare.uncopied.reserve(16);
            rare.uncopied.push((0, 1));
            rare.no_wrap_ranges.reserve(16);
            rare.no_wrap_ranges.push((4, 7));
        }
        let (built, _) = super::super::Built::new(item, 2.0, false, None);
        let spec = built.root.text.as_deref().unwrap();
        assert_eq!(spec.content, "run \u{2066}npm\u{2069} now");
        assert!(spec.flags.has_sealed_isolates());
        assert!(spec.cold.get().unwrap().isolates.is_none());
        assert!(spec.cold.rare.extra.is_empty());
        assert_eq!(spec.spans[0].start, 7);
        assert_eq!(spec.spans[0].end, 10);
        assert_eq!(spec.shape(), Some((2.0f32.to_bits(), spec.fresh_shape_key_for("run \u{2066}npm\u{2069} now", 2.0))));
        let rare = spec.cold.get().unwrap().rare.get().unwrap();
        assert_eq!(rare.span_styles.capacity(), rare.span_styles.len());
        assert_eq!(rare.uncopied.capacity(), rare.uncopied.len());
        assert_eq!(rare.no_wrap_ranges.capacity(), rare.no_wrap_ranges.len());

        // Shared `TextSpec` is never mutated in place or prekeyed.
        let shared_el = text("run npm now").isolate(4..7, Direction::Ltr);
        let keep = shared_el.text.as_ref().unwrap().clone();
        let (sb, _) = super::super::Built::new(shared_el, 1.0, false, None);
        let sspec = sb.root.text.as_deref().unwrap();
        assert!(SharedBox::ptr_eq(sb.root.text.as_ref().unwrap(), &keep));
        assert_eq!(sspec.content, "run npm now");
        assert_eq!(sspec.cold.isolates_slice(), &[(4, 7, Direction::Ltr)]);
        assert!(!sspec.flags.has_sealed_isolates());
        assert!(sspec.shape().is_none());

        // Shared `TextRare` on a unique `TextSpec` is not CoW-cloned to shrink.
        let mut slack = text("plain");
        slack.text.as_mut().unwrap().cold.rare.span_styles.reserve(16);
        let rare_keep = slack.text.as_deref().unwrap().cold.rare.clone();
        let (rb, _) = super::super::Built::new(slack, 1.0, false, None);
        assert!(crate::cold::Cold::ptr_eq(&rb.root.text.as_deref().unwrap().cold.rare, &rare_keep));
        assert!(rare_keep.get().unwrap().span_styles.capacity() >= 16);

        // `.secure()` root, ancestor, and portal owner skip seal-time `apply_isolates`.
        let (sec_built, _) = super::super::Built::new(
            col()
                .secure()
                .portal(POPOVERS, text("hello world").isolate(0..5, Direction::Ltr))
                .child(text("hello world").isolate(0..5, Direction::Ltr)),
            1.0,
            false,
            None,
        );
        let sec_child = sec_built.children.children[0].text.as_deref().unwrap();
        assert_eq!(sec_child.content, "hello world");
        assert_eq!(sec_child.cold.isolates_slice(), &[(0, 5, Direction::Ltr)]);
        assert!(!sec_child.flags.has_sealed_isolates());
        assert!(sec_child.shape().is_none());
        let sec_portal = sec_built.root.cold.portal.as_deref().unwrap().portals[0].content.text.as_deref().unwrap();
        assert_eq!(sec_portal.cold.isolates_slice(), &[(0, 5, Direction::Ltr)]);
        assert!(!sec_portal.flags.has_sealed_isolates());

        // Display projection (`text_case`) and `copy_edit` stay unsealed.
        let (cased_built, _) = super::super::Built::new(
            text("hello world").text_case(crate::TextCase::Uppercase).isolate(0..5, Direction::Ltr),
            1.0,
            false,
            None,
        );
        assert_eq!(cased_built.root.text.as_deref().unwrap().cold.isolates_slice(), &[(0, 5, Direction::Ltr)]);
        let mut with_ce = text("hello world").isolate(0..5, Direction::Ltr);
        with_ce.text.as_mut().unwrap().cold.copy_edit = Some(Box::new(crate::el::RichCopySpec {
            edit: crate::edit::TextEdit::new("hello world"),
            pill_replacements: Vec::new(),
            isolate_marks: Vec::new(),
        }));
        let (ce_built, _) = super::super::Built::new(with_ce, 1.0, false, None);
        assert_eq!(ce_built.root.text.as_deref().unwrap().cold.isolates_slice(), &[(0, 5, Direction::Ltr)]);
    }

    #[test]
    fn seal_memo_deduplicates_shared_a11y_more_across_siblings_and_wrappers() {
        let make_base = || el().description("shared accessibility details");
        let base = make_base();
        let expected = base.cold.a11y.heap_bytes();
        assert!(expected > std::mem::size_of::<crate::el::A11yMore>());

        let a_shared = base.clone().key("a").label_static("a");
        let b_shared = base.key("b").label_static("b");
        let (shared_built, _) =
            super::super::Built::new(col().child(a_shared).child(b_shared), 1.0, false, None);
        let (distinct_built, _) = super::super::Built::new(
            col().child(make_base().key("a").label_static("a"))
                .child(make_base().key("b").label_static("b")),
            1.0,
            false,
            None,
        );
        assert_eq!(distinct_built.own_bytes - shared_built.own_bytes, expected);

        // Wrapping a memo whose root has `a11y.more` and changing another `ElCold` field skips it.
        let (inner, _) = super::super::Built::new(make_base(), 1.0, false, None);
        let (wrapped, _) = super::super::Built::new(
            inner.placeholder(None).label_static("outer"),
            1.0,
            false,
            None,
        );
        let (plain_inner, _) = super::super::Built::new(el(), 1.0, false, None);
        let (wrapped_unshared, _) = super::super::Built::new(
            plain_inner.placeholder(None).description("shared accessibility details").label_static("outer"),
            1.0,
            false,
            None,
        );
        assert_eq!(wrapped_unshared.own_bytes - wrapped.own_bytes, expected);

        // Unique `a11y.more` leaves `shared_extra_seen` unallocated (zero map overhead).
        let mut unique = el().position_in_set(1, 5);
        let mut hashes = Vec::new();
        let mut seen = rune_core::HashSet::default();
        let mut extra_seen = rune_core::HashMap::default();
        let unique_seal =
            seal_memo_el(&mut unique, 1.0, None, &mut hashes, &mut seen, &mut extra_seen);
        assert!(unique_seal.own_bytes >= unique.cold.a11y.heap_bytes());
        assert_eq!(extra_seen.capacity(), 0);
    }
}

#[cfg(test)]
#[path = "seal_portal_tests.rs"]
mod seal_portal_tests;
