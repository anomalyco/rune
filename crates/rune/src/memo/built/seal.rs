//! Single-pass memo subtree sealing: text-shape prekeying, exact-fit container shrinking,
//! bitpacked subtree flag collection, duplicate sibling-key detection, and retained heap byte
//! accounting in one DFS traversal.

use super::own_has_pixels;
use crate::El;

/// Estimated heap allocation per boxed/`Rc` UI closure (`RcBox` header + typical captures).
pub(in crate::memo) const CLOSURE_BOX_BYTES: usize = 64;

#[inline]
fn vec_cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(std::mem::size_of::<T>())
}

#[inline]
pub(super) fn opt_box_bytes<T>(opt: &Option<Box<T>>) -> usize {
    if opt.is_some() {
        std::mem::size_of::<T>()
    } else {
        0
    }
}

/// Bitpacked subtree flags collected in one pass by [`seal_memo_el`].
#[derive(Clone, Copy, Default)]
pub(super) struct SealFlags(u16);

impl SealFlags {
    pub(super) const EMPTY: Self = Self(0);
    pub(super) const FOCUSED_INPUT: Self = Self(1 << 0);
    pub(super) const DUPLICATE_KEYS: Self = Self(1 << 1);
    pub(super) const HAS_PORTAL: Self = Self(1 << 2);
    pub(super) const HAS_OVERLAY_TARGET: Self = Self(1 << 3);
    pub(super) const NOT_REUSABLE: Self = Self(1 << 4);
    pub(super) const HAS_PATH_BIND: Self = Self(1 << 5);
    pub(super) const HAS_PIXELS: Self = Self(1 << 6);
    pub(super) const HAS_SURFACE: Self = Self(1 << 7);
    pub(super) const HAS_RETAINED: Self = Self(1 << 8);

    /// Flags that propagate out of an inline `El::portal` entry's content subtree.
    /// (`DUPLICATE_KEYS`, `HAS_PORTAL`, `HAS_OVERLAY_TARGET`, and `NOT_REUSABLE` do not:
    /// `scan_portal_flags` and `key_diagnostics::clean_with` do not descend into portal
    /// entries, and the portal host itself already sets `HAS_PORTAL` and `NOT_REUSABLE`.)
    const PORTAL_PROPAGATE: Self = Self(
        Self::FOCUSED_INPUT.0
            | Self::HAS_PATH_BIND.0
            | Self::HAS_PIXELS.0
            | Self::HAS_SURFACE.0
            | Self::HAS_RETAINED.0,
    );

    #[inline(always)]
    pub(super) const fn has(self, flag: Self) -> bool {
        (self.0 & flag.0) != 0
    }

    #[inline(always)]
    pub(super) const fn union(self, other: Self) -> Self {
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
pub(super) struct SubtreeSeal {
    pub(super) flags: SealFlags,
    pub(super) own_bytes: usize,
    pub(super) closure_extra: usize,
    pub(super) max_sub: usize,
}

fn text_rare_heap_bytes(tr: &crate::el::TextRare) -> usize {
    let link_closures = usize::from(tr.on_link.is_some())
        + usize::from(tr.on_link_secondary.is_some())
        + usize::from(tr.on_link_hover.is_some())
        + usize::from(tr.on_link_focus.is_some())
        + usize::from(tr.on_hover_offset.is_some());
    tr.retained_bytes()
        .saturating_add(link_closures.saturating_mul(CLOSURE_BOX_BYTES))
}

fn handlers_heap_bytes(h: &crate::el::Handlers, shared_rare: bool) -> usize {
    let mut bytes = std::mem::size_of_val(h);
    let mut closures = usize::from(h.on_press.is_some())
        + usize::from(h.on_secondary_press.is_some())
        + usize::from(h.on_hover.is_some())
        + usize::from(h.on_hover_change.is_some());
    let rc_hdr = 2 * std::mem::size_of::<usize>();
    if !shared_rare && let Some(r) = h.rare.get() {
        bytes = bytes
            .saturating_add(rc_hdr)
            .saturating_add(std::mem::size_of_val(r))
            .saturating_add(opt_box_bytes(&r.keymap))
            .saturating_add(opt_box_bytes(&r.drop))
            .saturating_add(opt_box_bytes(&r.app_drag))
            .saturating_add(opt_box_bytes(&r.app_drop))
            .saturating_add(r.app_drop.as_deref().map_or(0, |d| d.extra_heap_bytes()));
        closures += usize::from(r.on_a11y_action.is_some())
            + usize::from(r.on_magic_tap.is_some())
            + usize::from(r.on_paste.is_some())
            + usize::from(r.on_window_focus.is_some())
            + usize::from(r.on_spellcheck.is_some())
            + usize::from(r.on_spellcheck_languages.is_some())
            + usize::from(r.on_escape.is_some())
            + usize::from(r.on_back_gesture.is_some())
            + usize::from(r.key_layer.is_some())
            + usize::from(r.key_layer_up.is_some())
            + usize::from(r.menu_bar_key.is_some())
            + usize::from(r.menu_shortcut.is_some())
            + usize::from(r.menu_shortcut_fallback.is_some())
            + usize::from(r.on_double_press.is_some())
            + usize::from(r.on_middle_press.is_some())
            + usize::from(r.on_any_press.is_some())
            + usize::from(r.on_pressing_change.is_some())
            + usize::from(r.on_focus_change.is_some())
            + usize::from(r.on_focus_within_change.is_some())
            + usize::from(r.on_pointer_move.is_some())
            + usize::from(r.pointer_lock.is_some())
            + usize::from(r.on_drag.is_some())
            + usize::from(r.drag_out.is_some())
            + usize::from(r.on_drag_start.is_some())
            + usize::from(r.on_drag_end.is_some())
            + usize::from(r.on_at_bottom.is_some())
            + usize::from(r.on_scroll_snap.is_some())
            + usize::from(r.on_growth_settled.is_some())
            + usize::from(r.on_anim_complete.is_some())
            + usize::from(r.on_far_from_bottom.is_some())
            + usize::from(r.on_near_top.is_some())
            + usize::from(r.on_visible_rows.is_some())
            + usize::from(r.on_fully_visible_rows.is_some())
            + usize::from(r.on_visible_rows_detail.is_some())
            + usize::from(r.on_layout.is_some())
            + usize::from(r.on_screen_layout.is_some())
            + usize::from(r.on_drawn_layout.is_some())
            + usize::from(r.on_visible.is_some())
            + usize::from(r.on_mount.is_some())
            + usize::from(r.on_unmount.is_some())
            + usize::from(r.on_scroll_offset.is_some())
            + usize::from(r.selection_copy.is_some())
            + usize::from(r.selection_copy_html.is_some())
            + usize::from(r.virtual_document_copy.is_some())
            + usize::from(r.on_selection_change.is_some());
        if let Some(m) = &r.modal {
            closures += usize::from(m.dismiss.is_some());
            if let Some(scope) = &m.scope {
                bytes = bytes.saturating_add(scope.capacity());
            }
        }
        if let Some(acts) = r.custom_a11y_actions.as_deref() {
            bytes = bytes
                .saturating_add(std::mem::size_of_val(acts))
                .saturating_add(vec_cap_bytes(acts));
            for a in acts {
                bytes = bytes
                    .saturating_add(a.id.capacity())
                    .saturating_add(a.label.capacity());
            }
            closures += acts.len();
        }
        if let Some(mp) = r.modified_presses.as_deref() {
            bytes = bytes
                .saturating_add(std::mem::size_of_val(mp))
                .saturating_add(vec_cap_bytes(mp));
            closures += mp.len();
        }
        if let Some(g) = r.gestures.as_deref() {
            bytes = bytes
                .saturating_add(std::mem::size_of_val(g))
                .saturating_add(opt_box_bytes(&g.gesture_arena));
            closures += usize::from(g.wheel.is_some())
                + usize::from(g.magnify.is_some())
                + usize::from(g.rotate.is_some())
                + usize::from(g.smart_magnify.is_some())
                + usize::from(g.button.is_some())
                + usize::from(g.touch.is_some())
                + if g.gesture_arena.is_some() { 2 } else { 0 };
        }
        if let Some(ed) = r.edge_drags.as_deref() {
            bytes = bytes.saturating_add(std::mem::size_of_val(ed));
            closures += ed.0.iter().filter(|e| e.is_some()).count();
        }
        if let Some(lp) = r.long_press.as_deref() {
            bytes = bytes.saturating_add(std::mem::size_of_val(lp));
            closures += usize::from(lp.on_press.is_some()) + usize::from(lp.on_drag.is_some());
        }
        if let Some(scm) = r.system_context_menu.as_deref() {
            bytes = bytes.saturating_add(std::mem::size_of_val(scm));
            closures += 2;
        }
        if let Some(sm) = r.selection_menu.as_deref() {
            bytes = bytes.saturating_add(std::mem::size_of_val(sm));
            closures += 2;
        }
        if let Some(io) = r.on_intersection.as_deref() {
            bytes = bytes.saturating_add(std::mem::size_of_val(io));
            closures += 1;
        }
    }
    bytes.saturating_add(closures.saturating_mul(CLOSURE_BOX_BYTES))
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
    if let Some(m) = el.memo_children() {
        flags.insert_if(SealFlags::FOCUSED_INPUT, m.focused_input);
        flags.insert_if(SealFlags::HAS_PATH_BIND, m.has_path_bind);
        flags.insert_if(SealFlags::HAS_PIXELS, m.has_pixels);
        flags.insert_if(SealFlags::HAS_SURFACE, m.has_surface);
        flags.insert_if(SealFlags::HAS_RETAINED, m.has_retained);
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
/// of an oversized memo drop alongside it.
pub(super) fn seal_memo_el(
    el: &mut El,
    scale: f32,
    shared_root: Option<&El>,
    hashes: &mut Vec<u64>,
    closure_seen: &mut crate::runtime::HashSet<usize>,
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
                    let ps = seal_memo_el(&mut entry.content, scale, None, hashes, closure_seen);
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
    if let Some(m) = el.memo_children() {
        flags.insert_if(SealFlags::FOCUSED_INPUT, m.focused_input);
        flags.insert_if(SealFlags::DUPLICATE_KEYS, m.duplicate_keys);
        flags.insert_if(SealFlags::HAS_PORTAL, m.has_portal);
        flags.insert_if(SealFlags::HAS_OVERLAY_TARGET, m.has_overlay_target);
        flags.insert_if(SealFlags::NOT_REUSABLE, !m.reusable || m.duplicate_keys);
        flags.insert_if(SealFlags::HAS_PATH_BIND, m.has_path_bind);
        flags.insert_if(SealFlags::HAS_PIXELS, m.has_pixels);
        flags.insert_if(SealFlags::HAS_SURFACE, m.has_surface);
        flags.insert_if(SealFlags::HAS_RETAINED, m.has_retained);
    }
    if let Some(t) = el.text.as_deref() {
        if t.redacted {
            flags.insert_if(SealFlags::NOT_REUSABLE, true);
        }
        if let Some(tc) = t.cold.get()
            && tc.pills.iter().any(crate::text::PillChip::has_image)
        {
            flags.insert_if(SealFlags::HAS_PIXELS, true);
        }
        let text_shared = shared.is_some_and(|r| {
            matches!((&el.text, &r.text), (Some(a), Some(b)) if crate::cold::SharedBox::ptr_eq(a, b))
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
                    bytes = bytes.saturating_add(text_rare_heap_bytes(tr));
                }
            }
        }
    }
    if let Some(ex) = el.vis.cold.extra_get() {
        if !shared
            .is_some_and(|r| crate::el::VisualColdSlot::extra_ptr_eq(&el.vis.cold, &r.vis.cold))
        {
            bytes = bytes.saturating_add(std::mem::size_of_val(ex));
        }
        if let Some(vc) = ex.cold.get() {
            if let Some(vr) = vc.rare.get() {
                if vr.pixels.is_some() || vr.image_menu.is_some() {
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
                    bytes = bytes
                        .saturating_add(2 * std::mem::size_of::<usize>())
                        .saturating_add(vr.retained_bytes());
                }
            }
        }
    }
    if let Some(h) = el.handlers.get() {
        if h.rare.get().is_some_and(|r| r.modal.is_some()) {
            flags.insert_if(SealFlags::NOT_REUSABLE, true);
        }
        if !shared.is_some_and(|r| crate::cold::Cold::ptr_eq(&el.handlers, &r.handlers)) {
            let shared_rare = shared.is_some_and(|r| {
                r.handlers
                    .get()
                    .is_some_and(|sh| crate::cold::Cold::ptr_eq(&h.rare, &sh.rare))
            });
            if let Some(sh) = shared.and_then(|r| r.handlers.get()) {
                // Pre-seed shared closure pointers so CoW-cloned `Handlers` never double-count
                // closures inherited from a wrapped inner memo.
                let _ = sh.memo_closure_extra_bytes(false, closure_seen);
            }
            bytes = bytes.saturating_add(handlers_heap_bytes(h, shared_rare));
            closure_extra = closure_extra
                .saturating_add(h.memo_closure_extra_bytes(shared_rare, closure_seen));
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
        let cs = seal_memo_el(child, scale, None, hashes, closure_seen);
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
