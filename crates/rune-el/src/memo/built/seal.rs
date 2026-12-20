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
            | Self::HAS_NESTED_MEMO.0,
    );

    #[inline(always)]
    #[doc(hidden)] pub const fn has(self, flag: Self) -> bool {
        (self.0 & flag.0) != 0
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

fn cold_heap_bytes(c: &crate::el::ElCold, shared_rare: bool) -> usize {
    let mut bytes = std::mem::size_of::<crate::el::ElColdSlotInner>();
    if let Some(f) = c.focus.get() {
        bytes = bytes
            .saturating_add(std::mem::size_of_val(f))
            .saturating_add(
                usize::from(f.on_group_move.is_some()).saturating_mul(CLOSURE_BOX_BYTES),
            );
    }
    if let Some(lbl) = &c.label {
        bytes = bytes.saturating_add(lbl.len());
    }
    if let Some(help) = &c.help {
        bytes = bytes.saturating_add(help.len());
    }
    if let Some(inp) = c.input.as_deref() {
        bytes = bytes
            .saturating_add(std::mem::size_of_val(inp))
            .saturating_add(inp.edit.text.capacity())
            .saturating_add(inp.placeholder.capacity());
    }
    let rc_hdr = 2 * std::mem::size_of::<usize>();
    if !shared_rare && let Some(r) = c.rare.get() {
        bytes = bytes
            .saturating_add(rc_hdr)
            .saturating_add(std::mem::size_of_val(r))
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
            .saturating_add(opt_box_bytes(&r.retained_layer));
        if let Some(boundary) = &r.above_boundary {
            bytes = bytes.saturating_add(boundary.capacity());
        }
        if let Some(ws) = r.wheel_scrolls.as_deref() {
            bytes = bytes.saturating_add(ws.len());
        }
        if let Some(rs) = r.virtual_rows.as_deref() {
            // `RowSource` owns two boxed closures (`key` + `build`).
            bytes = bytes
                .saturating_add(std::mem::size_of_val(rs))
                .saturating_add(2 * CLOSURE_BOX_BYTES);
        }
        let cold_closures = usize::from(r.on_path.is_some())
            + usize::from(r.virtual_row_heights.is_some())
            + usize::from(r.virtual_row_estimates.is_some())
            + usize::from(r.virtual_row_set_pos.is_some())
            + usize::from(r.virtual_row_labels.is_some())
            + usize::from(r.virtual_items.is_some());
        bytes = bytes.saturating_add(cold_closures.saturating_mul(CLOSURE_BOX_BYTES));
        if let Some(sh) = r.virtual_sticky_headers.as_deref() {
            bytes = bytes.saturating_add(sh.len().saturating_mul(std::mem::size_of::<(usize, u8)>()));
        }
        if let Some(fr) = r.virtual_grid_full_rows.as_deref() {
            bytes = bytes.saturating_add(
                fr.len()
                    .saturating_mul(std::mem::size_of::<crate::el::virtual_list::GridFullRow>()),
            );
        }
        if let Some(target) = &r.help_cut_target {
            bytes = bytes.saturating_add(target.capacity());
        }
        if let Some(anchor) = &r.help_anchor {
            bytes = bytes.saturating_add(anchor.capacity());
        }
        if let Some(lc) = r.large_content.as_deref() {
            bytes = bytes.saturating_add(lc.heap_bytes());
        }
        if let Some(p) = r.portal.as_deref() {
            bytes = bytes
                .saturating_add(std::mem::size_of_val(p))
                .saturating_add(vec_cap_bytes(&p.portals));
        }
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
    el.vis.cold.rare_extra_get().is_some() || text_extra_ref(el).is_some()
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

/// Read-only portal content flag scan used only when `el.cold` is pointer-shared with an inner
/// `Built::root` and must not be cloned via `Cold::get_mut_if_some`.
fn scan_portal_content_flags(el: &El) -> SealFlags {
    let mut flags = SealFlags::EMPTY;
    if own_has_pixels(el) {
        flags.insert_if(SealFlags::HAS_PIXELS, true);
    }
    if el.vis.cold.get().is_some_and(|v| v.has_surface()) {
        flags.insert_if(SealFlags::HAS_SURFACE, true);
    }
    if el_has_own_extra_tail(el) {
        flags.insert_if(SealFlags::HAS_EXTRA_TAIL, true);
    }
    if let Some(c) = el.cold.get() {
        if c.input.as_ref().is_some_and(|i| i.edit.focused) {
            flags.insert_if(SealFlags::FOCUSED_INPUT, true);
        }
        if c.on_path.is_some() {
            flags.insert_if(SealFlags::HAS_PATH_BIND, true);
        }
        if c.retained.is_some() {
            flags.insert_if(SealFlags::HAS_RETAINED, true);
        }
        if let Some(p) = c.portal.as_deref() {
            for entry in &p.portals {
                flags = flags.union(scan_portal_content_flags(&entry.content));
            }
        }
    }
    if let Some(b) = el.cold.memo_ref() {
        let m = &b.children;
        flags.insert_if(SealFlags::FOCUSED_INPUT, m.focused_input);
        flags.insert_if(SealFlags::HAS_PATH_BIND, m.has_path_bind);
        flags.insert_if(SealFlags::HAS_PIXELS, m.has_pixels);
        flags.insert_if(SealFlags::HAS_SURFACE, m.has_surface);
        flags.insert_if(SealFlags::HAS_RETAINED, m.has_retained);
        flags.insert_if(SealFlags::HAS_NESTED_MEMO, true);
        flags.insert_if(SealFlags::HAS_EXTRA_TAIL, built_has_extra_tail(b));
    }
    for child in &el.children {
        flags = flags.union(scan_portal_content_flags(child));
    }
    flags
}

/// Single-pass subtree sealing for [`Built::new`](super::Built::new): prekeys plain text shapes
/// at `scale`, shrinks immutable `Vec` / `String` doubling slack on uniquely owned containers,
/// checks duplicate sibling keys, computes every cached subtree flag, and accumulates
/// `(own_heap_bytes, max_nested_subtree_bytes)` in one DFS walk.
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
#[doc(hidden)] pub fn seal_memo_el(
    el: &mut El,
    scale: f32,
    shared_root: Option<&El>,
    hashes: &mut Vec<u64>,
    closure_seen: &mut rune_core::HashSet<usize>,
    shared_extra_seen: &mut rune_core::HashMap<usize, usize>,
) -> SubtreeSeal {
    // Prekey plain, non-input, non-cased text shapes at `scale` while uniquely owned.
    if el.cold.input.is_none()
        && let Some(t) = el.text.as_ref()
        && !t.redacted
        && !t.has_display_projection()
        && t.cold.rings.is_empty()
        && t.shape().is_none_or(|s| s.0 != scale.to_bits())
        && let Some(t) = el.text.as_mut()
    {
        t.key_shape(scale);
    }

    // Tighten immutable doubling slack on uniquely owned text and child containers before
    // recording retained heap bytes.
    if let Some(t) = el.text.as_mut()
        && t.strong_count() == 1
    {
        let shrink_content = t.content.capacity() > t.content.len();
        let shrink_spans = t.spans.capacity() > t.spans.len();
        if shrink_content || shrink_spans {
            let inner: &mut crate::el::TextSpec = t;
            if shrink_content {
                inner.content.shrink_to_fit();
            }
            if shrink_spans {
                inner.spans.shrink_to_fit();
            }
        }
    }
    if el.children.capacity() > el.children.len() {
        el.children.shrink_to_fit();
    }

    let mut flags = SealFlags::EMPTY;
    let mut portal_bytes = 0usize;
    let mut closure_extra = 0usize;
    let mut max_sub = el.cold.memo_ref().map_or(0, |b| b.max_subtree_bytes);
    let (cold_shared, cold_rare_shared) = {
        let shared = shared_root.or_else(|| el.cold.memo_ref().map(|b| &b.root));
        let cs = shared.is_some_and(|r| crate::el::ElColdSlot::cold_ptr_eq(&el.cold, &r.cold));
        let crs = cs
            || shared.is_some_and(|r| {
                matches!(
                    (el.cold.get(), r.cold.get()),
                    (Some(c), Some(sc)) if crate::cold::Cold::ptr_eq(&c.rare, &sc.rare)
                )
            });
        (cs, crs)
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
                for entry in &mut p.portals {
                    let ps = seal_memo_el(&mut entry.content, scale, None, hashes, closure_seen, shared_extra_seen);
                    flags = flags.union(ps.flags.intersect(SealFlags::PORTAL_PROPAGATE));
                    portal_bytes = portal_bytes.saturating_add(ps.own_bytes);
                    closure_extra = closure_extra.saturating_add(ps.closure_extra);
                    max_sub = max_sub.max(ps.max_sub);
                }
            }
        } else if let Some(c) = el.cold.get()
            && let Some(p) = c.portal.as_deref()
        {
            for entry in &p.portals {
                flags = flags.union(scan_portal_content_flags(&entry.content));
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
    if let Some(b) = el.cold.memo_ref() {
        let m = &b.children;
        flags.insert_if(SealFlags::FOCUSED_INPUT, m.focused_input);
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
                bytes = bytes.saturating_add(std::mem::size_of_val(tc));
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
            if let Some(sh) = shared.and_then(|r| r.handlers.get()) {
                // Pre-seed shared closure pointers so CoW-cloned `Handlers` never double-count
                // closures inherited from a wrapped inner memo.
                let _ = sh.seal_heap_bytes(false, false, closure_seen);
            }
            let (own, extra) = h.seal_heap_bytes(shared_mid, shared_rare, closure_seen);
            bytes = bytes.saturating_add(own);
            closure_extra = closure_extra.saturating_add(extra);
        }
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
            if inp.edit.focused {
                flags.insert_if(SealFlags::FOCUSED_INPUT, true);
            }
            if inp.has_pixel_closures() {
                flags.insert_if(SealFlags::HAS_PIXELS, true);
            }
        }
        if !cold_shared {
            bytes = bytes
                .saturating_add(cold_heap_bytes(c, cold_rare_shared))
                .saturating_add(portal_bytes);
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

    for child in &mut el.children {
        let cs = seal_memo_el(child, scale, None, hashes, closure_seen, shared_extra_seen);
        flags = flags.union(cs.flags);
        bytes = bytes.saturating_add(cs.own_bytes);
        closure_extra = closure_extra.saturating_add(cs.closure_extra);
        max_sub = max_sub.max(cs.max_sub);
    }

    SubtreeSeal {
        flags,
        own_bytes: bytes,
        closure_extra,
        max_sub,
    }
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
}
