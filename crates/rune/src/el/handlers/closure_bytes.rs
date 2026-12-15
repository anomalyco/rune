//! Dynamic heap-byte accounting for `Rc<dyn Fn...>` closures held by [`Handlers`] and
//! [`HandlersRare`], using `std::mem::size_of_val(&**rc)` with pointer-identity deduplication.

use std::rc::Rc;

use crate::el::{Handlers, HandlersRare};
use crate::runtime::HashSet;

/// Matches `memo::built::seal::CLOSURE_BOX_BYTES` (whose re-export in `built.rs` is `#[cfg(test)]`).
const SEALED_CLOSURE_BOX_BYTES: usize = 64;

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
fn opt_rc_closure_bytes_dedup<T: ?Sized>(opt: &Option<Rc<T>>, seen: &mut HashSet<usize>) -> usize {
    opt.as_ref()
        .map_or(0, |rc| rc_closure_bytes_dedup(rc, seen))
}

impl Handlers {
    /// Dynamic heap bytes of inline hot `Rc<dyn Fn...>` closures directly on [`Handlers`]
    /// (excluding [`Handlers::rare`]), deduplicating cloned `Rc` data pointers through `seen`.
    /// Call only when `procwatch::gauges_enabled()` is true.
    pub(crate) fn inline_closure_heap_bytes_dedup(&self, seen: &mut HashSet<usize>) -> usize {
        opt_rc_closure_bytes_dedup(&self.on_press, seen)
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_secondary_press, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_hover, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_hover_change, seen))
    }

    /// Dynamic heap bytes of all `Rc<dyn Fn...>` closures held by [`Handlers`] (including
    /// [`Handlers::rare`] when present), deduplicating cloned `Rc` data pointers within `self`.
    /// Call only when `procwatch::gauges_enabled()` is true.
    #[cfg(test)]
    pub(crate) fn closure_heap_bytes(&self) -> usize {
        let mut seen = HashSet::default();
        self.inline_closure_heap_bytes_dedup(&mut seen)
            .saturating_add(
                self.rare
                    .get()
                    .map_or(0, |r| r.closure_heap_bytes_dedup(&mut seen)),
            )
    }

    /// Additional diagnostic heap bytes for closures held by [`Handlers`] beyond the flat
    /// `64 B`-per-slot estimate already baked into `Built::own_bytes` by `seal_memo_el`:
    /// - For slots `seal_memo_el` estimated at `64 B` each, adds only the excess above `64 B`.
    /// - For `keymap`, `drop`, `app_drag`, and `app_drop` callbacks (which `seal_memo_el` never
    ///   estimated with `CLOSURE_BOX_BYTES`), adds their full deduplicated `Rc` closure bytes.
    pub(crate) fn memo_closure_extra_bytes(
        &self,
        shared_rare: bool,
        seen: &mut HashSet<usize>,
    ) -> usize {
        let inline_actual = self.inline_closure_heap_bytes_dedup(seen);
        let inline_sealed = usize::from(self.on_press.is_some())
            + usize::from(self.on_secondary_press.is_some())
            + usize::from(self.on_hover.is_some())
            + usize::from(self.on_hover_change.is_some());
        let mut extra =
            inline_actual.saturating_sub(inline_sealed.saturating_mul(SEALED_CLOSURE_BOX_BYTES));
        if !shared_rare && let Some(r) = self.rare.get() {
            let (rare_sealed_actual, rare_sealed_count, rare_unsealed_actual) =
                r.split_closure_heap_bytes_dedup(seen);
            extra = extra
                .saturating_add(
                    rare_sealed_actual
                        .saturating_sub(rare_sealed_count.saturating_mul(SEALED_CLOSURE_BOX_BYTES)),
                )
                .saturating_add(rare_unsealed_actual);
        }
        extra
    }
}

impl HandlersRare {
    /// Dynamic heap bytes of all `Rc<dyn Fn...>` closures held inside [`HandlersRare`],
    /// deduplicating cloned `Rc` data pointers through `seen`.
    pub(crate) fn closure_heap_bytes_dedup(&self, seen: &mut HashSet<usize>) -> usize {
        let (sealed_bytes, _, unsealed_bytes) = self.split_closure_heap_bytes_dedup(seen);
        sealed_bytes.saturating_add(unsealed_bytes)
    }

    /// Splits deduplicated closure heap bytes into:
    /// 1. `(sealed_bytes, sealed_count)`: slots estimated at `64 B` by `seal_memo_el`
    ///    (`memo/built/seal.rs:92-204`), and
    /// 2. `unsealed_bytes`: `keymap`, `drop`, `app_drag`, and `app_drop` callbacks which
    ///    `seal_memo_el` does not add to `closures * CLOSURE_BOX_BYTES`.
    fn split_closure_heap_bytes_dedup(&self, seen: &mut HashSet<usize>) -> (usize, usize, usize) {
        let mut sealed_bytes = opt_rc_closure_bytes_dedup(&self.on_a11y_action, seen)
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_magic_tap, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_window_focus, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(
                &self.on_spellcheck_languages,
                seen,
            ))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_escape, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_back_gesture, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.key_layer, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.key_layer_up, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.menu_bar_key, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.menu_shortcut, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(
                &self.menu_shortcut_fallback,
                seen,
            ))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_double_press, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_middle_press, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_any_press, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_pressing_change, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_focus_change, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(
                &self.on_focus_within_change,
                seen,
            ))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_pointer_move, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.pointer_lock, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_drag, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.drag_out, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_drag_start, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_drag_end, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_at_bottom, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_scroll_snap, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_growth_settled, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_anim_complete, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_visible_rows, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(
                &self.on_fully_visible_rows,
                seen,
            ))
            .saturating_add(opt_rc_closure_bytes_dedup(
                &self.on_visible_rows_detail,
                seen,
            ))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_layout, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_screen_layout, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_drawn_layout, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_visible, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_mount, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_unmount, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_scroll_offset, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.selection_copy, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.selection_copy_html, seen))
            .saturating_add(opt_rc_closure_bytes_dedup(&self.on_selection_change, seen));
        if let Some(p) = &self.on_paste {
            sealed_bytes = sealed_bytes.saturating_add(rc_closure_bytes_dedup(&p.call, seen));
        }
        if let Some((_, f)) = &self.on_spellcheck {
            sealed_bytes = sealed_bytes.saturating_add(rc_closure_bytes_dedup(f, seen));
        }
        if let Some((_, _, f)) = &self.on_far_from_bottom {
            sealed_bytes = sealed_bytes.saturating_add(rc_closure_bytes_dedup(f, seen));
        }
        if let Some((_, f)) = &self.on_near_top {
            sealed_bytes = sealed_bytes.saturating_add(rc_closure_bytes_dedup(f, seen));
        }
        if let Some(v) = &self.virtual_document_copy {
            sealed_bytes = sealed_bytes.saturating_add(rc_closure_bytes_dedup(&v.call, seen));
        }
        let mut sealed_count = usize::from(self.on_a11y_action.is_some())
            + usize::from(self.on_magic_tap.is_some())
            + usize::from(self.on_paste.is_some())
            + usize::from(self.on_window_focus.is_some())
            + usize::from(self.on_spellcheck.is_some())
            + usize::from(self.on_spellcheck_languages.is_some())
            + usize::from(self.on_escape.is_some())
            + usize::from(self.on_back_gesture.is_some())
            + usize::from(self.key_layer.is_some())
            + usize::from(self.key_layer_up.is_some())
            + usize::from(self.menu_bar_key.is_some())
            + usize::from(self.menu_shortcut.is_some())
            + usize::from(self.menu_shortcut_fallback.is_some())
            + usize::from(self.on_double_press.is_some())
            + usize::from(self.on_middle_press.is_some())
            + usize::from(self.on_any_press.is_some())
            + usize::from(self.on_pressing_change.is_some())
            + usize::from(self.on_focus_change.is_some())
            + usize::from(self.on_focus_within_change.is_some())
            + usize::from(self.on_pointer_move.is_some())
            + usize::from(self.pointer_lock.is_some())
            + usize::from(self.on_drag.is_some())
            + usize::from(self.drag_out.is_some())
            + usize::from(self.on_drag_start.is_some())
            + usize::from(self.on_drag_end.is_some())
            + usize::from(self.on_at_bottom.is_some())
            + usize::from(self.on_scroll_snap.is_some())
            + usize::from(self.on_growth_settled.is_some())
            + usize::from(self.on_anim_complete.is_some())
            + usize::from(self.on_far_from_bottom.is_some())
            + usize::from(self.on_near_top.is_some())
            + usize::from(self.on_visible_rows.is_some())
            + usize::from(self.on_fully_visible_rows.is_some())
            + usize::from(self.on_visible_rows_detail.is_some())
            + usize::from(self.on_layout.is_some())
            + usize::from(self.on_screen_layout.is_some())
            + usize::from(self.on_drawn_layout.is_some())
            + usize::from(self.on_visible.is_some())
            + usize::from(self.on_mount.is_some())
            + usize::from(self.on_unmount.is_some())
            + usize::from(self.on_scroll_offset.is_some())
            + usize::from(self.selection_copy.is_some())
            + usize::from(self.selection_copy_html.is_some())
            + usize::from(self.virtual_document_copy.is_some())
            + usize::from(self.on_selection_change.is_some());
        if let Some(m) = &self.modal {
            sealed_bytes =
                sealed_bytes.saturating_add(opt_rc_closure_bytes_dedup(&m.dismiss, seen));
            sealed_count += usize::from(m.dismiss.is_some());
        }
        if let Some(acts) = self.custom_a11y_actions.as_deref() {
            sealed_count += acts.len();
            for a in acts {
                sealed_bytes =
                    sealed_bytes.saturating_add(rc_closure_bytes_dedup(&a.handler, seen));
            }
        }
        if let Some(mp) = self.modified_presses.as_deref() {
            sealed_count += mp.len();
            for m in mp {
                sealed_bytes =
                    sealed_bytes.saturating_add(rc_closure_bytes_dedup(&m.handler, seen));
            }
        }
        if let Some(g) = self.gestures.as_deref() {
            sealed_bytes = sealed_bytes
                .saturating_add(opt_rc_closure_bytes_dedup(&g.wheel, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&g.magnify, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&g.rotate, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&g.smart_magnify, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&g.button, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&g.touch, seen));
            sealed_count += usize::from(g.wheel.is_some())
                + usize::from(g.magnify.is_some())
                + usize::from(g.rotate.is_some())
                + usize::from(g.smart_magnify.is_some())
                + usize::from(g.button.is_some())
                + usize::from(g.touch.is_some());
            if let Some(arena) = g.gesture_arena.as_deref() {
                sealed_bytes = sealed_bytes
                    .saturating_add(rc_closure_bytes_dedup(&arena.setup, seen))
                    .saturating_add(rc_closure_bytes_dedup(&arena.handler, seen));
                sealed_count += 2;
            }
        }
        if let Some(e) = self.edge_drags.as_deref() {
            for (_, f) in e.0.iter().flatten() {
                sealed_bytes = sealed_bytes.saturating_add(rc_closure_bytes_dedup(f, seen));
                sealed_count += 1;
            }
        }
        if let Some(lp) = self.long_press.as_deref() {
            sealed_bytes = sealed_bytes
                .saturating_add(opt_rc_closure_bytes_dedup(&lp.on_press, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&lp.on_drag, seen));
            sealed_count += usize::from(lp.on_press.is_some()) + usize::from(lp.on_drag.is_some());
        }
        if let Some(scm) = self.system_context_menu.as_deref() {
            sealed_bytes = sealed_bytes
                .saturating_add(rc_closure_bytes_dedup(&scm.build, seen))
                .saturating_add(rc_closure_bytes_dedup(&scm.on_action, seen));
            sealed_count += 2;
        }
        if let Some(sm) = self.selection_menu.as_deref() {
            sealed_bytes = sealed_bytes
                .saturating_add(rc_closure_bytes_dedup(&sm.build, seen))
                .saturating_add(rc_closure_bytes_dedup(&sm.on_pick, seen));
            sealed_count += 2;
        }
        if let Some(obs) = self.on_intersection.as_deref() {
            sealed_bytes = sealed_bytes.saturating_add(rc_closure_bytes_dedup(&obs.handler, seen));
            sealed_count += 1;
        }

        // Unsealed callback families (`seal_memo_el` counts their outer Boxes but zero closure slots).
        let mut unsealed_bytes = 0usize;
        if let Some(k) = self.keymap.as_deref() {
            for a in &k.actions {
                unsealed_bytes =
                    unsealed_bytes.saturating_add(rc_closure_bytes_dedup(&a.handler, seen));
            }
        }
        if let Some(d) = self.drop.as_deref() {
            unsealed_bytes = unsealed_bytes
                .saturating_add(opt_rc_closure_bytes_dedup(&d.on_drop, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&d.on_drop_handles, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&d.on_drop_text, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&d.accepts, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&d.accepts_drag, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&d.feedback, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&d.on_hover, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&d.on_reject, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&d.on_reject_handles, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&d.on_reject_hover, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&d.on_move, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&d.on_hover_within, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&d.on_move_within, seen));
        }
        if let Some(ad) = self.app_drag.as_deref() {
            unsealed_bytes = unsealed_bytes
                .saturating_add(opt_rc_closure_bytes_dedup(&ad.payload, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&ad.preview_el, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&ad.on_start, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&ad.on_end, seen));
        }
        if let Some(ad) = self.app_drop.as_deref() {
            unsealed_bytes = unsealed_bytes
                .saturating_add(opt_rc_closure_bytes_dedup(&ad.accepts, seen))
                .saturating_add(opt_rc_closure_bytes_dedup(&ad.on_hover, seen));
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
mod tests {
    use super::*;
    use crate::{Tx, TxHandler};

    #[test]
    fn handlers_closure_heap_bytes_reflects_capture_size_and_deduplicates_shared_rc() {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let small_el = crate::el().on_press(|_: &mut ()| {});
        let small = small_el.handlers.get().unwrap();
        assert_eq!(small.closure_heap_bytes(), rc_hdr);

        let payload = [42u8; 256];
        let shared = TxHandler::new(move |_: &mut (), _: &mut Tx| {
            std::hint::black_box(payload);
        });
        // Cloned TxHandler across two slots deduplicates its inner Rc data pointer.
        let dedup_el = crate::el().on_press(shared.clone()).on_double_press(shared);
        let dedup = dedup_el.handlers.get().unwrap();
        let expected_one = rc_hdr + 256;
        assert!(
            dedup.closure_heap_bytes() >= expected_one
                && dedup.closure_heap_bytes() < 2 * expected_one,
            "shared TxHandler must count once, got {}",
            dedup.closure_heap_bytes(),
        );

        // Distinct captures across inline + rare + unsealed keymap action all count without discounting keymap.
        let distinct_el = crate::el()
            .on_press(move |_: &mut ()| {
                std::hint::black_box(payload);
            })
            .on_paste(move |_: &mut (), _: &str, _: &mut Tx| {
                std::hint::black_box(payload);
            })
            .on_action_id("test.act", move |_: &mut (), _: &mut Tx| {
                std::hint::black_box(payload);
                true
            });
        let distinct = distinct_el.handlers.get().unwrap();
        assert!(distinct.closure_heap_bytes() >= 3 * expected_one);
        let mut seen = HashSet::default();
        let extra = distinct.memo_closure_extra_bytes(false, &mut seen);
        assert!(
            extra >= 2 * (expected_one - SEALED_CLOSURE_BOX_BYTES) + expected_one,
            "unsealed keymap callback must not be discounted by 64 B (got {extra})",
        );
    }
}
