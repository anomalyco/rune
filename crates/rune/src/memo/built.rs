//! Cached subtree representation ([`Built`], [`Shared`]), placeholder expansion on [`El`],
//! and flatten-reusability and text-prekeying checks.

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::El;
use crate::el::ElFlags;

/// The children a memo's placeholders share.
#[derive(Clone)]
pub(crate) struct Shared {
    pub(crate) children: Vec<El>,
    /// Whether a focused field is among them, so an offscreen virtual row that has none isn't
    /// searched for one.
    pub(crate) focused_input: bool,
    /// Whether two siblings anywhere among them share a key, so the per-commit key check can
    /// skip a memo without any.
    pub(crate) duplicate_keys: bool,
    /// Whether any descendant uses `virtualize` or `virtual_rows`.
    pub(crate) has_virtual: bool,
    /// Whether any descendant carries an inline [`El::portal`] attachment.
    pub(crate) has_portal: bool,
    /// Whether any descendant declares an [`El::overlay_target`] host.
    pub(crate) has_overlay_target: bool,
    /// Whether every descendant can reuse its flattened `Node` and Taffy subtree across commits.
    pub(crate) reusable: bool,
    /// Whether any descendant carries a path-bound hook (`El::bind_path`), so moving the memo
    /// to a different parent path must re-flatten rather than rebasing stale handlers.
    pub(crate) has_path_bind: bool,
    /// Whether any descendant holds a `Pixels` / `Image` handle (`El::pixels`, `El::image_menu`,
    /// inline/pill image, or `El::pill_image`).
    pub(crate) has_pixels: bool,
    /// Whether any descendant holds a `NativeSurface` / video stream handle (`El::native_surface` / `El::video`).
    pub(crate) has_surface: bool,
    /// Whether any descendant mounts a [`RetainedRegion`](super::retained::RetainedRegion).
    pub(crate) has_retained: bool,
}

impl El {
    /// Every child: those shared with a memo cache, then the element's own.
    pub(crate) fn all_children(&self) -> impl Iterator<Item = &El> {
        self.memo_children().into_iter().flat_map(|c| c.children.iter()).chain(&self.children)
    }

    /// The children shared with a memo cache, which come before `children`.
    #[inline]
    pub(crate) fn memo_children(&self) -> Option<&Rc<Shared>> {
        self.memo.as_ref().map(|b| &b.children)
    }

    /// The cached subtree this placeholder is, unless it was expanded or given extra children.
    #[inline]
    pub(crate) fn memo_built(&self) -> Option<&Rc<Built>> {
        self.memo.as_ref().filter(|_| !self.flags.has(ElFlags::MEMO_EXTENDED))
    }

    /// Copies in the children shared with a memo cache, so the element owns all of them.
    pub(crate) fn expand_memo(&mut self) {
        let whole = !self.flags.has(ElFlags::MEMO_EXTENDED);
        self.flags.set(ElFlags::MEMO_EXTENDED, false);
        if let Some(built) = self.memo.take() {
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
            let shared = Rc::unwrap_or_clone(built.children.clone()).children;
            let own = std::mem::replace(&mut self.children, shared);
            self.children.extend(own);
        }
    }
}

pub(crate) fn el_flatten_reusable(e: &El) -> bool {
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
        && !c.a11y.secure
        && c.input.as_ref().is_none_or(|i| !i.edit.is_secure())
        && e.handlers.get().is_none_or(|h| h.modal.is_none())
        && e.text.as_ref().is_none_or(|t| !t.redacted)
        && e.memo_children().is_none_or(|m| m.reusable && !m.duplicate_keys)
        && e.children.iter().all(el_flatten_reusable)
}

/// Precomputes `shape` on plain, non-input, non-cased text specs at `scale` while the freshly
/// built subtree is still uniquely owned, so flattening never has to copy a shared `TextSpec`.
fn prekey_text_shapes(el: &mut El, scale: f32) {
    if el.cold.input.is_none()
        && let Some(t) = &el.text
        && !t.redacted
        && !t.has_display_projection()
        && t.cold.rings.is_empty()
        && t.shape().is_none_or(|s| s.0 != scale.to_bits())
        && let Some(t) = &mut el.text
    {
        t.key_shape(scale);
    }
    if let Some(c) = el.cold.get_mut_if_some()
        && let Some(p) = c.portal.as_deref_mut()
    {
        for entry in &mut p.portals {
            prekey_text_shapes(&mut entry.content, scale);
        }
    }
    for child in &mut el.children {
        prekey_text_shapes(child, scale);
    }
}

fn children_portal_flags(children: &[El]) -> (bool, bool) {
    let (mut has_portal, mut has_target) = (false, false);
    for child in children {
        let (p, t) = crate::el::portal::scan_portal_flags(child);
        has_portal |= p;
        has_target |= t;
        if has_portal && has_target {
            break;
        }
    }
    (has_portal, has_target)
}

fn has_path_bind(el: &El) -> bool {
    el.cold.get().is_some_and(|c| {
        c.on_path.is_some()
            || c.portal.as_deref().is_some_and(|p| p.portals.iter().any(|e| has_path_bind(&e.content)))
    })
        || el.memo_children().is_some_and(|m| m.has_path_bind)
        || el.children.iter().any(has_path_bind)
}

/// Whether `el` itself (excluding children) holds a `Pixels` / `Image` handle.
fn own_has_pixels(el: &El) -> bool {
    el.vis.cold.get().is_some_and(|v| v.pixels.is_some() || v.image_menu.is_some())
        || el.text.as_ref().is_some_and(|t| t.cold.pills.iter().any(crate::text::PillChip::has_image))
        || el.cold.get().is_some_and(|c| c.input.as_deref().is_some_and(crate::el::InputSpec::has_pixel_closures))
}

/// Whether `el` or anything under it holds a `Pixels` / `Image` handle.
pub(crate) fn el_has_pixels(el: &El) -> bool {
    own_has_pixels(el)
        || el.cold.get().is_some_and(|c| c.portal.as_deref().is_some_and(|p| p.portals.iter().any(|e| el_has_pixels(&e.content))))
        || el.memo_children().is_some_and(|m| m.has_pixels)
        || el.children.iter().any(el_has_pixels)
}

/// Whether `el` itself (excluding children) holds a `NativeSurface` / video stream handle.
fn own_has_surface(el: &El) -> bool {
    el.vis.cold.get().is_some_and(|v| v.surface.is_some())
}

/// Whether `el` or anything under it holds a `NativeSurface` / video stream handle.
fn el_has_surface(el: &El) -> bool {
    own_has_surface(el)
        || el.cold.get().is_some_and(|c| c.portal.as_deref().is_some_and(|p| p.portals.iter().any(|e| el_has_surface(&e.content))))
        || el.memo_children().is_some_and(|m| m.has_surface)
        || el.children.iter().any(el_has_surface)
}

/// Whether `el` itself (excluding children) mounts a [`RetainedRegion`](super::retained::RetainedRegion).
fn own_has_retained(el: &El) -> bool {
    el.cold.get().is_some_and(|c| c.retained.is_some())
}

/// Whether `el` or anything under it mounts a [`RetainedRegion`](super::retained::RetainedRegion).
fn el_has_retained(el: &El) -> bool {
    own_has_retained(el)
        || el.cold.get().is_some_and(|c| c.portal.as_deref().is_some_and(|p| p.portals.iter().any(|e| el_has_retained(&e.content))))
        || el.memo_children().is_some_and(|m| m.has_retained)
        || el.children.iter().any(el_has_retained)
}

/// Maximum disjoint contiguous sibling ranges tracked per memo around one retained child.
pub(crate) const MAX_RETAINED_SIBLING_RANGES: usize = 4;

/// A contiguous range `start..end` of eligible direct child indices inside a memo's `Shared::children`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SiblingRange {
    pub(crate) start: u32,
    pub(crate) end: u32,
}

/// Bounded per-memo plan for reusing eligible flattened sibling ranges around a single keyed,
/// fixed-footprint, non-input direct [`RetainedRegion`](super::retained::RetainedRegion) child.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RetainedSiblingPlan {
    pub(crate) retained_idx: u32,
    pub(crate) retained_id: u64,
    pub(crate) range_len: u8,
    pub(crate) ranges: [SiblingRange; MAX_RETAINED_SIBLING_RANGES],
}

impl RetainedSiblingPlan {
    #[inline]
    pub(crate) fn ranges(&self) -> &[SiblingRange] {
        &self.ranges[..usize::from(self.range_len)]
    }
}

fn is_fixed_dimension(d: taffy::Dimension) -> bool {
    let raw = d.into_raw();
    matches!(
        raw.tag(),
        taffy::style::CompactLength::LENGTH_TAG | taffy::style::CompactLength::PERCENT_TAG
    ) && raw.value().is_finite()
}

fn has_fixed_footprint(style: &rune_taffy::CompactStyle) -> bool {
    let sz = style.size();
    is_fixed_dimension(sz.width) && is_fixed_dimension(sz.height)
}

fn has_input_or_ime(e: &El) -> bool {
    e.flags.has(ElFlags::IME_CURSOR)
        || e.cold.get().is_some_and(|c| {
            c.input.is_some()
                || c.portal
                    .as_deref()
                    .is_some_and(|p| p.portals.iter().any(|entry| has_input_or_ime(&entry.content)))
        })
        || e.memo_children()
            .is_some_and(|m| m.focused_input || m.children.iter().any(has_input_or_ime))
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
        || e.memo.is_some()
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
                && t.cold.line_widgets.is_empty()
        })
}

fn build_retained_sibling_plan(root: &El, shared: &Shared) -> Option<Box<RetainedSiblingPlan>> {
    if !shared.has_retained || !root_allows_retained_sibling_reuse(root, shared) {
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

/// Estimated heap allocation per boxed/`Rc` UI closure (`RcBox` header + typical captures).
pub(super) const CLOSURE_BOX_BYTES: usize = 64;

#[inline]
fn vec_cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(std::mem::size_of::<T>())
}

#[inline]
fn opt_box_bytes<T>(opt: &Option<Box<T>>) -> usize {
    if opt.is_some() { std::mem::size_of::<T>() } else { 0 }
}

fn text_rare_heap_bytes(tr: &crate::el::TextRare) -> usize {
    let mut bytes = std::mem::size_of_val(tr)
        .saturating_add(vec_cap_bytes(&tr.links))
        .saturating_add(vec_cap_bytes(&tr.helps))
        .saturating_add(vec_cap_bytes(&tr.uncopied))
        .saturating_add(vec_cap_bytes(&tr.rings))
        .saturating_add(vec_cap_bytes(&tr.line_layouts))
        .saturating_add(vec_cap_bytes(&tr.strikes))
        .saturating_add(vec_cap_bytes(&tr.double_strikes))
        .saturating_add(vec_cap_bytes(&tr.double_underlines))
        .saturating_add(vec_cap_bytes(&tr.overlines))
        .saturating_add(vec_cap_bytes(&tr.text_decorations))
        .saturating_add(vec_cap_bytes(&tr.span_boxes))
        .saturating_add(vec_cap_bytes(&tr.no_wrap_ranges))
        .saturating_add(vec_cap_bytes(&tr.case_ranges))
        .saturating_add(vec_cap_bytes(&tr.concealed))
        .saturating_add(vec_cap_bytes(&tr.replacements))
        .saturating_add(vec_cap_bytes(&tr.source_uncopied))
        .saturating_add(vec_cap_bytes(&tr.a11y_replacements))
        .saturating_add(vec_cap_bytes(&tr.source_a11y_replacements))
        .saturating_add(vec_cap_bytes(&tr.span_styles))
        .saturating_add(vec_cap_bytes(&tr.font_features))
        .saturating_add(vec_cap_bytes(&tr.inline_boxes))
        .saturating_add(vec_cap_bytes(&tr.inline_anchors))
        .saturating_add(vec_cap_bytes(&tr.line_widgets))
        .saturating_add(vec_cap_bytes(&tr.highlights))
        .saturating_add(vec_cap_bytes(&tr.line_fills))
        .saturating_add(vec_cap_bytes(&tr.blocks))
        .saturating_add(vec_cap_bytes(&tr.soft_breaks))
        .saturating_add(vec_cap_bytes(&tr.pills))
        .saturating_add(vec_cap_bytes(&tr.isolates))
        .saturating_add(vec_cap_bytes(&tr.text_shadows))
        .saturating_add(opt_box_bytes(&tr.text_gradient));
    let link_closures = usize::from(tr.on_link.is_some())
        + usize::from(tr.on_link_secondary.is_some())
        + usize::from(tr.on_link_hover.is_some());
    bytes = bytes.saturating_add(link_closures.saturating_mul(CLOSURE_BOX_BYTES));
    if let Some(src) = &tr.source {
        bytes = bytes
            .saturating_add(std::mem::size_of_val(src.as_ref()))
            .saturating_add(src.text.capacity());
    }
    for h in &tr.helps {
        bytes = bytes.saturating_add(h.text.capacity());
    }
    for l in &tr.links {
        bytes = bytes
            .saturating_add(l.id.capacity())
            .saturating_add(l.href.as_ref().map_or(0, String::capacity))
            .saturating_add(l.label.as_ref().map_or(0, String::capacity))
            .saturating_add(l.help.as_ref().map_or(0, String::capacity));
    }
    for (_, _, s) in tr.replacements.iter().chain(&tr.a11y_replacements).chain(&tr.source_a11y_replacements) {
        bytes = bytes.saturating_add(s.capacity());
    }
    for p in &tr.pills {
        bytes = bytes.saturating_add(opt_box_bytes(&p.bare));
    }
    bytes
}

fn handlers_heap_bytes(h: &crate::el::Handlers) -> usize {
    let mut bytes = std::mem::size_of_val(h)
        .saturating_add(opt_box_bytes(&h.keymap))
        .saturating_add(opt_box_bytes(&h.drop))
        .saturating_add(opt_box_bytes(&h.app_drag))
        .saturating_add(opt_box_bytes(&h.app_drop));
    let mut closures = usize::from(h.on_a11y_action.is_some())
        + usize::from(h.on_paste.is_some())
        + usize::from(h.on_window_focus.is_some())
        + usize::from(h.on_spellcheck.is_some())
        + usize::from(h.on_spellcheck_languages.is_some())
        + usize::from(h.on_escape.is_some())
        + usize::from(h.key_layer.is_some())
        + usize::from(h.key_layer_up.is_some())
        + usize::from(h.menu_bar_key.is_some())
        + usize::from(h.on_press.is_some())
        + usize::from(h.on_double_press.is_some())
        + usize::from(h.on_secondary_press.is_some())
        + usize::from(h.on_middle_press.is_some())
        + usize::from(h.on_any_press.is_some())
        + usize::from(h.on_hover.is_some())
        + usize::from(h.on_hover_change.is_some())
        + usize::from(h.on_focus_change.is_some())
        + usize::from(h.on_focus_within_change.is_some())
        + usize::from(h.on_pointer_move.is_some())
        + usize::from(h.pointer_lock.is_some())
        + usize::from(h.on_drag.is_some())
        + usize::from(h.drag_out.is_some())
        + usize::from(h.on_drag_start.is_some())
        + usize::from(h.on_drag_end.is_some())
        + usize::from(h.on_at_bottom.is_some())
        + usize::from(h.on_scroll_snap.is_some())
        + usize::from(h.on_growth_settled.is_some())
        + usize::from(h.on_anim_complete.is_some())
        + usize::from(h.on_far_from_bottom.is_some())
        + usize::from(h.on_visible_rows.is_some())
        + usize::from(h.on_layout.is_some())
        + usize::from(h.on_screen_layout.is_some())
        + usize::from(h.on_drawn_layout.is_some())
        + usize::from(h.on_visible.is_some())
        + usize::from(h.on_mount.is_some())
        + usize::from(h.on_scroll_offset.is_some())
        + usize::from(h.selection_copy.is_some())
        + usize::from(h.selection_copy_html.is_some())
        + usize::from(h.virtual_document_copy.is_some())
        + usize::from(h.on_selection_change.is_some());
    if let Some(m) = &h.modal {
        closures += usize::from(m.dismiss.is_some());
        if let Some(scope) = &m.scope {
            bytes = bytes.saturating_add(scope.capacity());
        }
    }
    if let Some(acts) = h.custom_a11y_actions.as_deref() {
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
    if let Some(g) = h.gestures.as_deref() {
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
    if let Some(ed) = h.edge_drags.as_deref() {
        bytes = bytes.saturating_add(std::mem::size_of_val(ed));
        closures += ed.0.iter().filter(|e| e.is_some()).count();
    }
    if let Some(lp) = h.long_press.as_deref() {
        bytes = bytes.saturating_add(std::mem::size_of_val(lp));
        closures += usize::from(lp.on_press.is_some()) + usize::from(lp.on_drag.is_some());
    }
    if let Some(io) = h.on_intersection.as_deref() {
        bytes = bytes.saturating_add(std::mem::size_of_val(io));
        closures += 1;
    }
    bytes.saturating_add(closures.saturating_mul(CLOSURE_BOX_BYTES))
}

/// Returns `(own_heap_bytes, max_nested_subtree_bytes)` for `el` and its non-memoized descendants.
/// Excludes `size_of::<El>()` for `el` itself (already counted by the enclosing `Vec<El>` or
/// `Built`) and skips root allocations shared by pointer identity with an inner memo placeholder
/// (`shared_root` or `el.memo`) so totals across `MemoCache::entries` never double-count; nested
/// `Built::max_subtree_bytes` propagates upward so enclosing cold parents of an oversized memo
/// drop alongside it.
fn own_el_heap_and_max_subtree(el: &El, shared_root: Option<&El>) -> (usize, usize) {
    let mut bytes = vec_cap_bytes(&el.children);
    let mut max_sub = el.memo.as_ref().map_or(0, |b| b.max_subtree_bytes);
    let shared = shared_root.or_else(|| el.memo.as_deref().map(|b| &b.root));
    if let Some(k) = el.key.as_deref() {
        bytes = bytes.saturating_add(k.len());
    }
    let text_shared = shared.is_some_and(|r| {
        matches!((&el.text, &r.text), (Some(a), Some(b)) if crate::cold::SharedBox::ptr_eq(a, b))
    });
    if !text_shared && let Some(t) = el.text.as_deref() {
        bytes = bytes
            .saturating_add(std::mem::size_of::<crate::el::TextSpec>())
            .saturating_add(t.content.capacity())
            .saturating_add(vec_cap_bytes(&t.spans));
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
    if !shared.is_some_and(|r| crate::cold::Cold::ptr_eq(&el.vis.box_paint, &r.vis.box_paint))
        && let Some(vb) = el.vis.box_paint.get()
    {
        bytes = bytes.saturating_add(std::mem::size_of_val(vb));
    }
    if !shared.is_some_and(|r| crate::cold::Cold::ptr_eq(&el.vis.cold, &r.vis.cold))
        && let Some(vc) = el.vis.cold.get()
    {
        bytes = bytes.saturating_add(std::mem::size_of_val(vc));
    }
    if !shared.is_some_and(|r| crate::cold::Cold::ptr_eq(&el.handlers, &r.handlers))
        && let Some(h) = el.handlers.get()
    {
        bytes = bytes.saturating_add(handlers_heap_bytes(h));
    }
    if !shared.is_some_and(|r| crate::cold::Cold::ptr_eq(&el.cold, &r.cold))
        && let Some(c) = el.cold.get()
    {
        bytes = bytes
            .saturating_add(std::mem::size_of_val(c))
            .saturating_add(vec_cap_bytes(&c.live))
            .saturating_add(vec_cap_bytes(&c.help_icons))
            .saturating_add(vec_cap_bytes(&c.data))
            .saturating_add(opt_box_bytes(&c.looping))
            .saturating_add(opt_box_bytes(&c.frame_motion))
            .saturating_add(opt_box_bytes(&c.opacity_motion))
            .saturating_add(opt_box_bytes(&c.transition))
            .saturating_add(opt_box_bytes(&c.transition_motion))
            .saturating_add(opt_box_bytes(&c.transition_opacity_motion))
            .saturating_add(opt_box_bytes(&c.matched_motion))
            .saturating_add(opt_box_bytes(&c.scroll_snap))
            .saturating_add(opt_box_bytes(&c.sticky))
            .saturating_add(opt_box_bytes(&c.growth))
            .saturating_add(opt_box_bytes(&c.retained_layer));
        if let Some(f) = c.focus.get() {
            bytes = bytes.saturating_add(std::mem::size_of_val(f));
        }
        if let Some(lbl) = &c.label {
            bytes = bytes.saturating_add(lbl.len());
        }
        if let Some(boundary) = &c.above_boundary {
            bytes = bytes.saturating_add(boundary.capacity());
        }
        if let Some(ws) = c.wheel_scrolls.as_deref() {
            bytes = bytes.saturating_add(ws.len());
        }
        if let Some(rs) = c.virtual_rows.as_deref() {
            // `RowSource` owns two boxed closures (`key` + `build`).
            bytes = bytes
                .saturating_add(std::mem::size_of_val(rs))
                .saturating_add(2 * CLOSURE_BOX_BYTES);
        }
        let cold_closures = usize::from(c.on_path.is_some())
            + usize::from(c.virtual_row_heights.is_some())
            + usize::from(c.virtual_row_estimates.is_some())
            + usize::from(c.virtual_row_set_pos.is_some())
            + usize::from(c.virtual_items.is_some());
        bytes = bytes.saturating_add(cold_closures.saturating_mul(CLOSURE_BOX_BYTES));
        if let Some(sh) = c.virtual_sticky_headers.as_deref() {
            bytes = bytes.saturating_add(sh.len().saturating_mul(std::mem::size_of::<usize>()));
        }
        if let Some(help) = &c.help {
            bytes = bytes.saturating_add(help.capacity());
        }
        if let Some(target) = &c.help_cut_target {
            bytes = bytes.saturating_add(target.capacity());
        }
        if let Some(anchor) = &c.help_anchor {
            bytes = bytes.saturating_add(anchor.capacity());
        }
        if let Some(inp) = c.input.as_deref() {
            bytes = bytes
                .saturating_add(std::mem::size_of_val(inp))
                .saturating_add(inp.edit.text.capacity())
                .saturating_add(inp.placeholder.capacity());
        }
        if let Some(p) = c.portal.as_deref() {
            bytes = bytes
                .saturating_add(std::mem::size_of_val(p))
                .saturating_add(vec_cap_bytes(&p.portals));
            for entry in &p.portals {
                let (pb, pm) = own_el_heap_and_max_subtree(&entry.content, None);
                bytes = bytes.saturating_add(pb);
                max_sub = max_sub.max(pm);
            }
        }
    }
    for child in &el.children {
        let (cb, cm) = own_el_heap_and_max_subtree(child, None);
        bytes = bytes.saturating_add(cb);
        max_sub = max_sub.max(cm);
    }
    (bytes, max_sub)
}

/// Whether `el` or anything under it is a focused field.
pub(crate) fn has_focused_input(el: &El) -> bool {
    el.cold.input.as_ref().is_some_and(|i| i.edit.focused)
        || el.cold.get().is_some_and(|c| c.portal.as_deref().is_some_and(|p| p.portals.iter().any(|e| has_focused_input(&e.content))))
        || el.memo_children().is_some_and(|m| m.focused_input)
        || el.children.iter().any(has_focused_input)
}

/// A built subtree: its root without children (or key, supplied per placeholder), and the
/// children placeholders share.
pub(crate) struct Built {
    pub(crate) id: u64,
    /// Full nested memo path and env-mixed version hash for `memo` / `region` (`None` for internal `cached`).
    pub(crate) identity: Option<(Rc<str>, u64)>,
    pub(crate) reusable: bool,
    /// Whether the root or any descendant carries `El::bind_path`.
    pub(crate) has_path_bind: bool,
    /// Whether the root or any descendant holds a `Pixels` / `Image` handle.
    pub(crate) has_pixels: bool,
    /// Whether the root or any descendant holds a `NativeSurface` / video stream handle.
    pub(crate) has_surface: bool,
    /// Whether the root or any descendant carries an inline [`El::portal`] attachment.
    pub(crate) has_portal: bool,
    /// Whether the root or any descendant declares a non-empty [`El::overlay_target`] host.
    pub(crate) has_overlay_target: bool,
    /// Whether the root or any descendant mounts a [`RetainedRegion`](super::retained::RetainedRegion).
    pub(crate) has_retained: bool,
    /// Bounded plan for reusing eligible flattened sibling ranges around one fixed retained child.
    pub(crate) retained_siblings: Option<Box<RetainedSiblingPlan>>,
    /// Built by a [`region`](super::region): what it shows is what it read, so its virtual lists'
    /// rows can be kept with it while their reads hold.
    pub(crate) region: bool,
    /// Approximate heap bytes owned directly by this `Built` (excluding nested memo entries so
    /// summing across `MemoCache::entries` does not double-count shared subtrees).
    pub(crate) own_bytes: usize,
    /// Largest single `own_bytes` across this `Built` and every nested or directly wrapped `Built`
    /// it holds an `Rc` to, so enclosing cold parents of an oversized memo evict with it instead
    /// of pinning its allocation at zero counted bytes.
    pub(crate) max_subtree_bytes: usize,
    pub(crate) root: El,
    pub(crate) children: Rc<Shared>,
}

static NEXT_BUILT_ID: AtomicU64 = AtomicU64::new(1);

impl Built {
    pub(super) fn new(mut el: El, scale: f32, region: bool, identity: Option<(Rc<str>, u64)>) -> (Rc<Built>, Option<String>) {
        let key = el.key.take_string();
        el.flags.set(ElFlags::MEMO_EXTENDED, false);
        let (shared, shared_bytes, child_max_sub, wrapped_built) = if el.children.is_empty() && let Some(built) = el.memo.take() {
            prekey_text_shapes(&mut el, scale);
            // Shares an inner memo's `Rc<Shared>` (and any unmodified root allocations); keep
            // `shared_bytes = 0` to avoid double-counting while propagating `max_subtree_bytes`
            // so the wrapper drops if the inner memo is oversized.
            let max_sub = built.max_subtree_bytes;
            let kids = built.children.clone();
            (kids, 0, max_sub, Some(built))
        } else {
            el.expand_memo();
            prekey_text_shapes(&mut el, scale);
            let children = std::mem::take(&mut el.children);
            let focused_input = children.iter().any(has_focused_input);
            let duplicate_keys = crate::input::key_diagnostics::memo_children_have_duplicates(&el, &children);
            let has_virtual = children.iter().any(|c| c.flags.has(ElFlags::HAS_VIRTUAL));
            let (has_portal, has_overlay_target) = children_portal_flags(&children);
            let reusable = !duplicate_keys && children.iter().all(el_flatten_reusable);
            let has_path_bind = children.iter().any(has_path_bind);
            let has_pixels = children.iter().any(el_has_pixels);
            let has_surface = children.iter().any(el_has_surface);
            let has_retained = children.iter().any(el_has_retained);
            let (kids_bytes, kids_max_sub) = children.iter().fold((0usize, 0usize), |(sum, mx), c| {
                let (cb, cm) = own_el_heap_and_max_subtree(c, None);
                (sum.saturating_add(cb), mx.max(cm))
            });
            let own_bytes = std::mem::size_of::<Shared>()
                .saturating_add(children.capacity().saturating_mul(std::mem::size_of::<El>()))
                .saturating_add(kids_bytes);
            (
                Rc::new(Shared {
                    children, focused_input, duplicate_keys, has_virtual, has_portal, has_overlay_target, reusable,
                    has_path_bind, has_pixels, has_surface, has_retained,
                }),
                own_bytes,
                kids_max_sub,
                None,
            )
        };
        el.flags.set(ElFlags::HAS_VIRTUAL, el.cold.virtual_estimate.is_some() || el.cold.virtual_items.is_some());
        let reusable = shared.reusable && !shared.duplicate_keys && el_flatten_reusable(&el);
        let has_path_bind = shared.has_path_bind || el.cold.get().is_some_and(|c| {
            c.on_path.is_some() || c.portal.as_deref().is_some_and(|p| p.portals.iter().any(|e| has_path_bind(&e.content)))
        });
        let has_pixels = shared.has_pixels || own_has_pixels(&el)
            || el.cold.get().is_some_and(|c| c.portal.as_deref().is_some_and(|p| p.portals.iter().any(|e| el_has_pixels(&e.content))));
        let has_surface = shared.has_surface || own_has_surface(&el)
            || el.cold.get().is_some_and(|c| c.portal.as_deref().is_some_and(|p| p.portals.iter().any(|e| el_has_surface(&e.content))));
        let has_retained = shared.has_retained || own_has_retained(&el)
            || el.cold.get().is_some_and(|c| c.portal.as_deref().is_some_and(|p| p.portals.iter().any(|e| el_has_retained(&e.content))));
        let retained_siblings = build_retained_sibling_plan(&el, &shared);
        let (root_bytes, root_max_sub) = own_el_heap_and_max_subtree(&el, wrapped_built.as_deref().map(|b| &b.root));
        let own_bytes = std::mem::size_of::<Built>()
            .saturating_add(root_bytes)
            .saturating_add(shared_bytes)
            .saturating_add(opt_box_bytes(&retained_siblings));
        let max_subtree_bytes = own_bytes.max(root_max_sub).max(child_max_sub);
        let (root_has_portal, root_has_target) = el
            .cold
            .get()
            .and_then(|c| c.portal.as_deref())
            .map_or((false, false), |p| (!p.portals.is_empty(), p.overlay_target.is_some()));
        let has_portal = shared.has_portal || root_has_portal;
        let has_overlay_target = shared.has_overlay_target || root_has_target;
        let id = NEXT_BUILT_ID.fetch_add(1, Ordering::Relaxed);
        (
            Rc::new(Built {
                id, identity, reusable, has_path_bind, has_pixels, has_surface, has_portal,
                has_overlay_target, has_retained, retained_siblings, region, own_bytes, max_subtree_bytes, root: el, children: shared,
            }),
            key,
        )
    }

    /// The root, with its children shared rather than copied.
    // Called on every memo hit from `memo.rs`; `#[inline]` keeps it visible across codegen
    // units so callers avoid copying the `key` argument into a temporary before the call.
    #[inline]
    pub(super) fn placeholder(self: &Rc<Self>, key: Option<String>) -> El {
        if self.has_portal {
            crate::el::portal::note_portal_seen();
        }
        if self.has_overlay_target {
            crate::el::portal::note_overlay_target_seen();
        }
        let mut el = self.root.clone();
        el.key.replace_text(key);
        if self.children.has_virtual {
            el.flags.set(ElFlags::HAS_VIRTUAL, true);
        }
        el.memo = Some(self.clone());
        el
    }
}
