//! Outlined cold memo-sealing paths: rare and cold heap-byte accounting, shared-tail
//! suppression across wrapped and nested memos, and inline-portal flag scanning and worklist
//! staging.

#![forbid(unsafe_code)]

use super::super::{Built, own_has_pixels};
use super::{
    CLOSURE_BOX_BYTES, DeferredHandlers, SealCtx, SealFlags, SealWork, built_has_extra_tail,
    el_has_own_extra_tail, opt_box_bytes, text_extra_ref, vec_cap_bytes,
};
use crate::El;

fn text_extra_heap_bytes(ex: &crate::el::TextExtra) -> usize {
    let link_closures = usize::from(ex.on_link_hover.is_some())
        + usize::from(ex.on_link_focus.is_some())
        + usize::from(ex.on_hover_offset.is_some());
    (2 * std::mem::size_of::<usize>())
        .saturating_add(ex.retained_bytes())
        .saturating_add(link_closures.saturating_mul(CLOSURE_BOX_BYTES))
}

#[cold]
#[inline(never)]
pub(super) fn text_rare_heap_bytes(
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

#[cold]
#[inline(never)]
pub(super) fn visual_rare_heap_bytes(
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

#[cold]
#[inline(never)]
pub(super) fn cold_heap_bytes(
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
    built: &Built,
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
pub(in crate::memo::built) fn suppress_inner_memo_extras(
    root: &El,
    children: &[El],
    wrapped: Option<&Built>,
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
pub(super) fn cold_portal_may_share(slot: &crate::el::ElColdSlot, c: &crate::el::ElCold) -> bool {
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
#[cold]
#[inline(never)]
pub(super) fn scan_portal_content_flags(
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

#[cold]
#[inline(never)]
pub(super) fn prepare_portal_entries(
    el: &mut El,
    cold_rare_shared: bool,
    flags: &mut SealFlags,
) -> bool {
    if !cold_rare_shared {
        if let Some(r) = el.cold.rare_get_mut_if_some()
            && let Some(p) = r.portal.as_deref_mut()
        {
            if p.portals.capacity() > p.portals.len() {
                p.portals.shrink_to_fit();
            }
            return true;
        }
    } else if let Some(c) = el.cold.get()
        && let Some(p) = c.portal.as_deref()
    {
        if let Some(bits) = p.cached_portal_flags() {
            *flags = flags.union(SealFlags::from_bits(bits));
        } else {
            let mut visited = None;
            for entry in &p.portals {
                scan_portal_content_flags(&entry.content, flags, &mut visited);
                if flags.has_all(SealFlags::PORTAL_PROPAGATE) {
                    break;
                }
            }
        }
    }
    false
}

#[cold]
#[inline(never)]
pub(super) fn push_seal_portal_descendants<'a>(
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
