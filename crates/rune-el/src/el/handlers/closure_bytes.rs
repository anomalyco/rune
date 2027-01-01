//! Canonical heap-byte and `Rc<dyn Fn...>` closure accounting across all three handler tiers
//! ([`Handlers`], [`HandlersMid`], [`HandlersRare`]).
//!
//! Used by `memo::built::seal`, `memo::cold_age`, `TreeState::retained_bytes`, and
//! `ParkedSubtrees` so every handler slot is enumerated in exactly one place.

use std::rc::Rc;

use crate::el::{Handlers, HandlersMid, HandlersRare};
use rune_core::HashSet;

/// Matches `memo::built::seal::CLOSURE_BOX_BYTES` (whose re-export in `built.rs` is `#[cfg(test)]`).
const SEALED_CLOSURE_BOX_BYTES: usize = 64;

#[inline]
fn opt_box_bytes<T>(opt: &Option<Box<T>>) -> usize {
    if opt.is_some() { std::mem::size_of::<T>() } else { 0 }
}

#[inline]
fn vec_cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(std::mem::size_of::<T>())
}

#[inline]
fn rc_closure_bytes_dedup<T: ?Sized>(rc: &Rc<T>, seen: &mut HashSet<usize>) -> usize {
    let addr = Rc::as_ptr(rc).cast::<()>().addr();
    if seen.insert(addr) {
        (2 * std::mem::size_of::<usize>()).saturating_add(std::mem::size_of_val(&**rc))
    } else {
        0
    }
}

#[inline]
fn count_opt_rc<T: ?Sized>(
    opt: &Option<Rc<T>>,
    seen: &mut HashSet<usize>,
    bytes: &mut usize,
    count: &mut usize,
) {
    if let Some(rc) = opt {
        *count += 1;
        *bytes = bytes.saturating_add(rc_closure_bytes_dedup(rc, seen));
    }
}

#[inline]
fn count_rc<T: ?Sized>(
    rc: &Rc<T>,
    seen: &mut HashSet<usize>,
    bytes: &mut usize,
    count: &mut usize,
) {
    *count += 1;
    *bytes = bytes.saturating_add(rc_closure_bytes_dedup(rc, seen));
}

#[inline]
fn add_opt_rc<T: ?Sized>(opt: &Option<Rc<T>>, seen: &mut HashSet<usize>, bytes: &mut usize) {
    if let Some(rc) = opt {
        *bytes = bytes.saturating_add(rc_closure_bytes_dedup(rc, seen));
    }
}

impl Handlers {
    /// Dynamic heap bytes and slot count of inline hot `Rc<dyn Fn...>` closures directly on
    /// [`Handlers`] (excluding [`Handlers::mid`]).
    fn inline_closures_dedup(&self, seen: &mut HashSet<usize>) -> (usize, usize) {
        let (mut bytes, mut count) = (0usize, 0usize);
        count_opt_rc(&self.on_press, seen, &mut bytes, &mut count);
        count_opt_rc(&self.on_secondary_press, seen, &mut bytes, &mut count);
        count_opt_rc(&self.on_hover, seen, &mut bytes, &mut count);
        count_opt_rc(&self.on_hover_change, seen, &mut bytes, &mut count);
        (bytes, count)
    }

    /// Dynamic heap bytes of inline hot `Rc<dyn Fn...>` closures directly on [`Handlers`]
    /// (excluding [`Handlers::mid`]), deduplicating cloned `Rc` data pointers through `seen`.
    #[doc(hidden)] pub fn inline_closure_heap_bytes_dedup(&self, seen: &mut HashSet<usize>) -> usize {
        self.inline_closures_dedup(seen).0
    }

    /// Dynamic heap bytes of all `Rc<dyn Fn...>` closures held by [`Handlers`] (including
    /// [`Handlers::mid`] and [`HandlersMid::rare`] when present), deduplicating cloned `Rc`
    /// data pointers within `self`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn closure_heap_bytes(&self) -> usize {
        let mut seen = HashSet::default();
        let mut total = self.inline_closure_heap_bytes_dedup(&mut seen);
        if let Some(m) = self.mid.get() {
            total = total.saturating_add(m.own_closure_heap_bytes_dedup(&mut seen));
            if let Some(r) = m.rare.get() {
                total = total.saturating_add(r.closure_heap_bytes_dedup(&mut seen));
            }
        }
        total
    }

    /// Seeds `seen` with the `Rc` addresses of `self`, any allocated [`HandlersMid`] /
    /// [`HandlersRare`], and all captured closure `Rc`s inside them.
    #[doc(hidden)] pub fn seed_rc_addrs(&self, seen: &mut HashSet<usize>) {
        if !seen.insert(std::ptr::from_ref(self).addr()) {
            return;
        }
        let _ = self.inline_closures_dedup(seen);
        if let Some(m) = self.mid.get()
            && seen.insert(std::ptr::from_ref(m).addr())
        {
            let _ = m.own_closures_dedup(seen);
            if let Some(r) = m.rare.get()
                && seen.insert(std::ptr::from_ref(r).addr())
            {
                let _ = r.split_closure_heap_bytes_dedup(seen);
            }
        }
    }

    /// Unified memo-sealing walk returning `(own_bytes, closure_extra_bytes)` in one pass:
    /// - `own_bytes`: struct sizes, owned `Box`/`Vec`/`String` tails, and `SEALED_CLOSURE_BOX_BYTES`
    ///   (`64 B`) per sealed closure slot across non-shared tiers.
    /// - `closure_extra_bytes`: actual deduplicated closure bytes exceeding `64 B` per sealed slot
    ///   plus full deduplicated bytes of unsealed callback families (`keymap`, `drop`, `app_drag`,
    ///   `app_drop`).
    #[doc(hidden)] pub fn seal_heap_bytes(
        &self,
        shared_mid: bool,
        shared_rare: bool,
        seen: &mut HashSet<usize>,
    ) -> (usize, usize) {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let mut bytes = std::mem::size_of_val(self);
        let (inline_actual, inline_count) = self.inline_closures_dedup(seen);
        bytes = bytes.saturating_add(inline_count.saturating_mul(SEALED_CLOSURE_BOX_BYTES));
        let mut extra =
            inline_actual.saturating_sub(inline_count.saturating_mul(SEALED_CLOSURE_BOX_BYTES));
        if !shared_mid
            && let Some(m) = self.mid.get()
        {
            let (mid_actual, mid_count) = m.own_closures_dedup(seen);
            bytes = bytes
                .saturating_add(rc_hdr)
                .saturating_add(std::mem::size_of_val(m))
                .saturating_add(mid_count.saturating_mul(SEALED_CLOSURE_BOX_BYTES));
            extra = extra.saturating_add(
                mid_actual.saturating_sub(mid_count.saturating_mul(SEALED_CLOSURE_BOX_BYTES)),
            );
            if !shared_rare
                && let Some(r) = m.rare.get()
            {
                let (rare_sealed_actual, rare_sealed_count, rare_unsealed_actual) =
                    r.split_closure_heap_bytes_dedup(seen);
                bytes = bytes
                    .saturating_add(rc_hdr)
                    .saturating_add(r.container_heap_bytes())
                    .saturating_add(rare_sealed_count.saturating_mul(SEALED_CLOSURE_BOX_BYTES));
                extra = extra
                    .saturating_add(rare_sealed_actual.saturating_sub(
                        rare_sealed_count.saturating_mul(SEALED_CLOSURE_BOX_BYTES),
                    ))
                    .saturating_add(rare_unsealed_actual);
            }
        }
        (bytes, extra)
    }

    /// Retained Rust-heap bytes for `TreeState::retained_bytes`, counting `Handlers`,
    /// `HandlersMid`, `HandlersRare`, container tails, and deduplicated `Rc` closures.
    #[doc(hidden)] pub fn retained_bytes_dedup(&self, seen: &mut HashSet<usize>, skip_shared: bool) -> usize {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let mut bytes = rc_hdr
            .saturating_add(std::mem::size_of_val(self))
            .saturating_add(self.inline_closure_heap_bytes_dedup(seen));
        if let Some(m) = self.mid.get()
            && (self.mid.strong_count() == 1
                || (!skip_shared && seen.insert(std::ptr::from_ref(m).addr())))
        {
            bytes = bytes
                .saturating_add(rc_hdr)
                .saturating_add(std::mem::size_of_val(m))
                .saturating_add(m.own_closure_heap_bytes_dedup(seen));
            if let Some(r) = m.rare.get()
                && (m.rare.strong_count() == 1
                    || (!skip_shared && seen.insert(std::ptr::from_ref(r).addr())))
            {
                bytes = bytes
                    .saturating_add(rc_hdr)
                    .saturating_add(r.container_heap_bytes())
                    .saturating_add(r.closure_heap_bytes_dedup(seen));
            }
        }
        bytes
    }
}

impl HandlersMid {
    fn own_closures_dedup(&self, seen: &mut HashSet<usize>) -> (usize, usize) {
        let (mut bytes, mut count) = (0usize, 0usize);
        count_opt_rc(&self.on_double_press, seen, &mut bytes, &mut count);
        count_opt_rc(&self.on_middle_press, seen, &mut bytes, &mut count);
        count_opt_rc(&self.on_focus_change, seen, &mut bytes, &mut count);
        count_opt_rc(&self.on_focus_within_change, seen, &mut bytes, &mut count);
        count_opt_rc(&self.on_pressing_change, seen, &mut bytes, &mut count);
        count_opt_rc(&self.on_pointer_move, seen, &mut bytes, &mut count);
        count_opt_rc(&self.on_escape, seen, &mut bytes, &mut count);
        count_opt_rc(&self.on_layout, seen, &mut bytes, &mut count);
        count_opt_rc(&self.on_visible, seen, &mut bytes, &mut count);
        (bytes, count)
    }

    /// Dynamic heap bytes of `Rc<dyn Fn...>` closures held directly in [`HandlersMid`]
    /// (excluding [`HandlersMid::rare`]), deduplicating cloned `Rc` data pointers through `seen`.
    #[doc(hidden)] pub fn own_closure_heap_bytes_dedup(&self, seen: &mut HashSet<usize>) -> usize {
        self.own_closures_dedup(seen).0
    }
}

impl HandlersRare {
    /// Struct size plus owned `Box` / `Vec` / `String` container tails held by [`HandlersRare`]
    /// (excluding `Rc` closures, which are accounted by [`Self::split_closure_heap_bytes_dedup`]).
    fn container_heap_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of_val(self)
            .saturating_add(opt_box_bytes(&self.keymap))
            .saturating_add(opt_box_bytes(&self.drop))
            .saturating_add(opt_box_bytes(&self.app_drag))
            .saturating_add(opt_box_bytes(&self.app_drop))
            .saturating_add(self.app_drop.as_deref().map_or(0, |d| d.extra_heap_bytes()))
            .saturating_add(opt_box_bytes(&self.edge_drags))
            .saturating_add(opt_box_bytes(&self.long_press))
            .saturating_add(opt_box_bytes(&self.system_context_menu))
            .saturating_add(opt_box_bytes(&self.selection_menu))
            .saturating_add(opt_box_bytes(&self.on_intersection));
        if let Some(m) = &self.modal
            && let Some(scope) = &m.scope
        {
            bytes = bytes.saturating_add(scope.capacity());
        }
        if let Some(acts) = self.custom_a11y_actions.as_deref() {
            bytes = bytes
                .saturating_add(std::mem::size_of_val(acts))
                .saturating_add(vec_cap_bytes(acts));
            for a in acts {
                bytes = bytes
                    .saturating_add(a.id.capacity())
                    .saturating_add(a.label.capacity());
            }
        }
        if let Some(mp) = self.modified_presses.as_deref() {
            bytes = bytes
                .saturating_add(std::mem::size_of_val(mp))
                .saturating_add(vec_cap_bytes(mp));
        }
        if let Some(g) = self.gestures.as_deref() {
            bytes = bytes
                .saturating_add(std::mem::size_of_val(g))
                .saturating_add(opt_box_bytes(&g.gesture_arena));
        }
        bytes
    }

    /// Dynamic heap bytes of all `Rc<dyn Fn...>` closures held inside [`HandlersRare`],
    /// deduplicating cloned `Rc` data pointers through `seen`.
    #[doc(hidden)] pub fn closure_heap_bytes_dedup(&self, seen: &mut HashSet<usize>) -> usize {
        let (sealed_bytes, _, unsealed_bytes) = self.split_closure_heap_bytes_dedup(seen);
        sealed_bytes.saturating_add(unsealed_bytes)
    }

    /// Single-pass walk over every closure slot in [`HandlersRare`], returning:
    /// 1. `(sealed_bytes, sealed_count)`: slots estimated at `64 B` in `Built::own_bytes`, and
    /// 2. `unsealed_bytes`: `keymap`, `drop`, `app_drag`, and `app_drop` callbacks counted in full
    ///    as `closure_extra_bytes`.
    fn split_closure_heap_bytes_dedup(&self, seen: &mut HashSet<usize>) -> (usize, usize, usize) {
        let (mut sealed_bytes, mut sealed_count) = (0usize, 0usize);
        count_opt_rc(&self.on_a11y_action, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_a11y_text_action, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_magic_tap, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_window_focus, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_spellcheck_languages, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_back_gesture, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.key_layer, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.key_layer_up, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.menu_bar_key, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.menu_shortcut, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.menu_shortcut_fallback, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_any_press, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_press_within, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_layout_bounds, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.pointer_lock, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_drag, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.drag_out, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_drag_start, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_drag_action, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_drag_end, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_at_bottom, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_scroll_snap, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_growth_settled, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_anim_complete, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_sequence_end, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_visible_rows, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_fully_visible_rows, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_visible_rows_detail, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_screen_layout, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_drawn_layout, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_mount, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_unmount, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_scroll_offset, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_scroll_offset_tx, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_scroll_end, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_scroll_end_tx, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.selection_copy, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.selection_copy_html, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.selection_drag_image, seen, &mut sealed_bytes, &mut sealed_count);
        count_opt_rc(&self.on_selection_change, seen, &mut sealed_bytes, &mut sealed_count);
        if let Some(p) = &self.on_paste {
            count_rc(&p.call, seen, &mut sealed_bytes, &mut sealed_count);
        }
        if let Some((_, f)) = &self.on_spellcheck {
            count_rc(f, seen, &mut sealed_bytes, &mut sealed_count);
        }
        if let Some((_, _, f)) = &self.on_far_from_bottom {
            count_rc(f, seen, &mut sealed_bytes, &mut sealed_count);
        }
        if let Some((_, f)) = &self.on_near_top {
            count_rc(f, seen, &mut sealed_bytes, &mut sealed_count);
        }
        if let Some(v) = &self.virtual_document_copy {
            count_rc(&v.call, seen, &mut sealed_bytes, &mut sealed_count);
        }
        if let Some(m) = &self.modal {
            count_opt_rc(&m.dismiss, seen, &mut sealed_bytes, &mut sealed_count);
        }
        if let Some(acts) = self.custom_a11y_actions.as_deref() {
            for a in acts {
                count_rc(&a.handler, seen, &mut sealed_bytes, &mut sealed_count);
            }
        }
        if let Some(mp) = self.modified_presses.as_deref() {
            for m in mp {
                count_rc(&m.handler, seen, &mut sealed_bytes, &mut sealed_count);
            }
        }
        if let Some(g) = self.gestures.as_deref() {
            count_opt_rc(&g.wheel, seen, &mut sealed_bytes, &mut sealed_count);
            count_opt_rc(&g.magnify, seen, &mut sealed_bytes, &mut sealed_count);
            count_opt_rc(&g.rotate, seen, &mut sealed_bytes, &mut sealed_count);
            count_opt_rc(&g.smart_magnify, seen, &mut sealed_bytes, &mut sealed_count);
            count_opt_rc(&g.button, seen, &mut sealed_bytes, &mut sealed_count);
            count_opt_rc(&g.touch, seen, &mut sealed_bytes, &mut sealed_count);
            if let Some(arena) = g.gesture_arena.as_deref() {
                count_rc(&arena.setup, seen, &mut sealed_bytes, &mut sealed_count);
                count_rc(&arena.handler, seen, &mut sealed_bytes, &mut sealed_count);
            }
        }
        if let Some(e) = self.edge_drags.as_deref() {
            for (_, f) in e.0.iter().flatten() {
                count_rc(f, seen, &mut sealed_bytes, &mut sealed_count);
            }
        }
        if let Some(lp) = self.long_press.as_deref() {
            count_opt_rc(&lp.on_press, seen, &mut sealed_bytes, &mut sealed_count);
            count_opt_rc(&lp.on_drag, seen, &mut sealed_bytes, &mut sealed_count);
        }
        if let Some(scm) = self.system_context_menu.as_deref() {
            count_rc(&scm.build, seen, &mut sealed_bytes, &mut sealed_count);
            count_rc(&scm.on_action, seen, &mut sealed_bytes, &mut sealed_count);
        }
        if let Some(sm) = self.selection_menu.as_deref() {
            count_rc(&sm.build, seen, &mut sealed_bytes, &mut sealed_count);
            count_rc(&sm.on_pick, seen, &mut sealed_bytes, &mut sealed_count);
        }
        if let Some(obs) = self.on_intersection.as_deref() {
            count_rc(&obs.handler, seen, &mut sealed_bytes, &mut sealed_count);
        }

        let mut unsealed_bytes = 0usize;
        if let Some(k) = self.keymap.as_deref() {
            for a in &k.actions {
                unsealed_bytes =
                    unsealed_bytes.saturating_add(rc_closure_bytes_dedup(&a.handler, seen));
            }
        }
        if let Some(d) = self.drop.as_deref() {
            add_opt_rc(&d.on_drop, seen, &mut unsealed_bytes);
            add_opt_rc(&d.on_drop_handles, seen, &mut unsealed_bytes);
            add_opt_rc(&d.on_drop_text, seen, &mut unsealed_bytes);
            add_opt_rc(&d.on_drop_offer, seen, &mut unsealed_bytes);
            add_opt_rc(&d.accepts, seen, &mut unsealed_bytes);
            add_opt_rc(&d.accepts_drag, seen, &mut unsealed_bytes);
            add_opt_rc(&d.feedback, seen, &mut unsealed_bytes);
            add_opt_rc(&d.on_hover, seen, &mut unsealed_bytes);
            add_opt_rc(&d.on_reject, seen, &mut unsealed_bytes);
            add_opt_rc(&d.on_reject_handles, seen, &mut unsealed_bytes);
            add_opt_rc(&d.on_reject_hover, seen, &mut unsealed_bytes);
            add_opt_rc(&d.on_move, seen, &mut unsealed_bytes);
            add_opt_rc(&d.on_hover_within, seen, &mut unsealed_bytes);
            add_opt_rc(&d.on_move_within, seen, &mut unsealed_bytes);
        }
        if let Some(ad) = self.app_drag.as_deref() {
            add_opt_rc(&ad.payload, seen, &mut unsealed_bytes);
            add_opt_rc(&ad.preview_el, seen, &mut unsealed_bytes);
            add_opt_rc(&ad.on_start, seen, &mut unsealed_bytes);
            add_opt_rc(&ad.on_end, seen, &mut unsealed_bytes);
        }
        if let Some(ad) = self.app_drop.as_deref() {
            add_opt_rc(&ad.accepts, seen, &mut unsealed_bytes);
            add_opt_rc(&ad.on_hover, seen, &mut unsealed_bytes);
            match &ad.drops {
                crate::app_drag::PayloadDropSlot::None => {}
                crate::app_drag::PayloadDropSlot::Untyped(f)
                | crate::app_drag::PayloadDropSlot::TypedOne(_, f) => {
                    unsealed_bytes = unsealed_bytes.saturating_add(rc_closure_bytes_dedup(f, seen));
                }
                crate::app_drag::PayloadDropSlot::TypedMany(list) => {
                    for (_, f) in list {
                        unsealed_bytes =
                            unsealed_bytes.saturating_add(rc_closure_bytes_dedup(f, seen));
                    }
                }
            }
        }
        (sealed_bytes, sealed_count, unsealed_bytes)
    }
}

#[cfg(test)]
#[path = "closure_bytes_tests.rs"]
mod tests;