//! Non-generic view assembly for [`Drawer`], outlined so callers do not monomorphize element
//! building per application state type `S`.

use std::rc::Rc;

use rune::{Anim, El, ScrollSpec, StateAccess, SwipeEdge, Transition, Tx, TxHandler, col, el, row, text};

use super::{
    Drawer, DrawerEffect, DrawerPhase, PointerEdgePanRecognizer, drawer_edge_strip_key, drawer_key, drawer_layer_key,
    edge_zone_bounds, in_edge_zone, live_slot,
};
use crate::{ControlSize, IconButton, IconButtonVariant, Kit};

impl Drawer {
    #[inline(never)]
    pub(super) fn attach_edge_swipe_inner(
        &self,
        mut root: El,
        window_size: (f32, f32),
        safe: [f32; 4],
        cx_reduced: bool,
    ) -> El {
        let cfg = self.effective_config();
        let (vw, _) = window_size;
        let mut arena_handler = None;
        if !self.state.is_open() {
            let panel_w = cfg.panel_width(vw);
            let reduced = self.reduced_motion || self.state.reduced_motion() || cx_reduced;
            let slot = live_slot(&self.key);
            if let Some(handler) = self.make_drag_handler(true, cfg, panel_w, reduced, &slot) {
                let edge = cfg.effective_edge();
                let edge_w = cfg.sanitized_edge_width();
                root = root.on_edge_drag_handler(edge, edge_w, handler);
                if self.pointer_edge_drag {
                    arena_handler = self.make_pointer_edge_handler(cfg, panel_w, reduced, &slot);
                }
            }
        }
        if self.pointer_edge_drag {
            let mut wrap = el().key(drawer_edge_strip_key(&self.key)).w_full().h_full();
            if let Some(handler) = arena_handler {
                let edge = cfg.effective_edge();
                let edge_w = cfg.sanitized_edge_width();
                let open_sign = cfg.open_sign();
                let (min_x, max_x) = edge_zone_bounds(edge, edge_w, vw, safe);
                wrap = wrap.on_gesture_arena_handler_when(
                    move |pos, touch| !touch && in_edge_zone(pos, min_x, max_x),
                    move |arena| {
                        arena.add(PointerEdgePanRecognizer::new(min_x, max_x, open_sign));
                    },
                    handler,
                );
            }
            root = wrap.child(root);
        }
        root
    }

    #[inline(never)]
    pub(super) fn build_inner(
        self,
        k: &Kit,
        window_size: (f32, f32),
        safe: [f32; 4],
        cx_reduced: bool,
        layer: &mut Vec<El>,
    ) {
        let cfg = self.effective_config();
        let edge = cfg.effective_edge();
        let (vw, _) = window_size;
        let panel_w = cfg.panel_width(vw);
        let reduced = self.reduced_motion || self.state.reduced_motion() || cx_reduced;
        let slot = live_slot(&self.key);
        let closed_x = -cfg.open_sign() * panel_w;

        if !self.state.is_visible() {
            slot.opened_interactively.set(false);
            if slot.drag_active.replace(false)
                || reduced
                || slot.offset.get() != [closed_x, 0.0]
                || slot.scrim_opacity.get() != 0.0
            {
                slot.snap(closed_x, 0.0);
            }
            return;
        }

        if !self.state.is_dragging()
            && (slot.drag_active.replace(false)
                || reduced
                || slot.offset.get() != [0.0, 0.0]
                || slot.scrim_opacity.get() != 1.0)
        {
            slot.set_with_velocity(reduced, 0.0, 1.0, 0.0);
        }

        let anim: Anim = if reduced { Anim::INSTANT } else { self.motion.unwrap_or(k.motion.disclosure).into() };
        let dismiss_handler = if cfg.dismissible && self.state.is_open() {
            self.make_drag_handler(false, cfg, panel_w, reduced, &slot)
        } else {
            None
        };
        let close_handler = if cfg.dismissible && self.state.is_open() {
            let (lens, on_close, slot_c) = (self.lens.clone(), self.on_close.clone(), Rc::clone(&slot));
            (lens.is_some() || on_close.is_some()).then(|| {
                TxHandler::from_erased(move |mut state: StateAccess<'_>, tx: &mut Tx| {
                    let mut notify = true;
                    if let Some(l) = &lens
                        && let Some(d) = l(state.reborrow())
                    {
                        notify = d.close().into_iter().any(|e| matches!(e, DrawerEffect::Dismissed));
                    }
                    slot_c.drag_active.set(false);
                    slot_c.opened_interactively.set(false);
                    slot_c.set_with_velocity(reduced, closed_x, 0.0, 0.0);
                    if notify && let Some(cb) = &on_close {
                        cb.call(state, tx);
                    }
                })
            })
        } else {
            None
        };

        let is_right = matches!(edge, SwipeEdge::Right);
        let pad_left = self.padding + if is_right { 0.0 } else { safe[3].max(0.0) };
        let pad_right = self.padding + if is_right { safe[1].max(0.0) } else { 0.0 };
        let pad_top = self.padding + safe[0].max(0.0);
        let pad_bottom = self.padding + safe[2].max(0.0);
        let border =
            if is_right { [0.0, 0.0, 0.0, k.divider_thickness()] } else { [0.0, k.divider_thickness(), 0.0, 0.0] };

        let mut panel = col()
            .w(panel_w)
            .h_full()
            .min_w(0.0)
            .fill(k.c.layer_01)
            .border_sides(border, k.c.border_base)
            .child(crate::headless::dialog_focus_shield());

        if self.title.is_some() || (self.close_button && close_handler.is_some()) {
            let mut header =
                row().key("header").w_full().pl(pad_left).pr(pad_right).pt(pad_top).pb(8.0).gap(8.0).items_center();
            if let Some(t) = &self.title {
                header = header.child(
                    text(t.clone()).font(k.ty.ui_medium.lh(k.text_size(20.0))).color(k.c.text_base).grow(1.0).shrink(),
                );
            }
            if self.close_button
                && let Some(close) = close_handler.clone()
            {
                let lbl = self.close_label.clone().unwrap_or_else(|| rune::labels::label(rune::Label::Close));
                header = header.child(
                    IconButton::new(k.glyph.close)
                        .variant(IconButtonVariant::Ghost)
                        .control_size(ControlSize::Regular)
                        .label(lbl)
                        .build(k)
                        .key("close")
                        .on_press(close),
                );
            }
            panel = panel.child(header);
        }

        let body_pt =
            if self.title.is_some() || (self.close_button && close_handler.is_some()) { 4.0 } else { pad_top };
        panel = panel.child(
            col()
                .key("body")
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .pl(pad_left)
                .pr(pad_right)
                .pt(body_pt)
                .pb(if self.footer.is_some() { self.padding } else { pad_bottom })
                .children(self.body),
        );
        if let Some(footer) = self.footer {
            panel = panel.child(
                row()
                    .key("footer")
                    .w_full()
                    .pl(pad_left)
                    .pr(pad_right)
                    .pt(12.0)
                    .pb(pad_bottom)
                    .border_sides([k.divider_thickness(), 0.0, 0.0, 0.0], k.c.border_base)
                    .child(footer),
            );
        }

        let mut drawer_el = k
            .elevate(panel, &k.elevation.overlay)
            .key(drawer_key(&self.key))
            .role("dialog")
            .unmirrored()
            .live_offset(slot.offset.smooth_with(anim));
        drawer_el = if is_right {
            drawer_el.pin(None, Some(0.0), Some(0.0), Some(0.0))
        } else {
            drawer_el.pin(Some(0.0), Some(0.0), None, Some(0.0))
        };
        if let Some(name) = self.title.or(self.label) {
            drawer_el = drawer_el.label(name);
        }
        if let Some(ret) = self.focus_return {
            drawer_el = drawer_el.focus_return(ret);
        }
        if let Some(drag) = dismiss_handler {
            drawer_el = drawer_el.touch_drag_axis(true).claims_drag_axis(true).on_drag_handler(drag);
        }
        // Suppress the full-width entrance offset when opening interactively so `live_offset`
        // and presence transition are not summed together by the scene frame builder.
        let interactive_open =
            matches!(self.state.phase(), DrawerPhase::DraggingOpen { .. }) || slot.opened_interactively.get();
        drawer_el = if reduced {
            drawer_el.transition(Transition::none()).instant_changes()
        } else if interactive_open {
            drawer_el
                .transition(Transition::asymmetric(Transition::identity(), Transition::offset(closed_x, 0.0)))
                .transition_motion(Anim::INSTANT, anim)
        } else {
            drawer_el.transition(Transition::offset(closed_x, 0.0)).transition_motion(anim, anim)
        };
        if self.state.is_open() {
            drawer_el = match (close_handler, cfg.dismissible) {
                (Some(close), true) => drawer_el.modal_handler(self.outside_dismiss, close),
                _ => drawer_el.modal_trap(),
            };
        }

        let mut backdrop = el()
            .key(rune_headless::scrim_key(&self.key))
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(k.c.scrim)
            .live_opacity(slot.scrim_opacity.smooth_with(anim))
            .a11y_hidden();
        backdrop = if reduced {
            backdrop.transition(Transition::none())
        } else if interactive_open {
            backdrop
                .transition(Transition::asymmetric(Transition::identity(), Transition::opacity()))
                .transition_motion(Anim::INSTANT, anim)
        } else {
            backdrop.transition(Transition::opacity()).transition_motion(anim, anim)
        };
        layer.push(backdrop);
        let container = el().key(drawer_layer_key(&self.key)).absolute(0.0, 0.0).w_full().h_full().clip_soft(0.0);
        let container = if reduced {
            container.transition(Transition::none())
        } else {
            container.transition(Transition::identity()).transition_motion(Anim::INSTANT, anim)
        };
        layer.push(container.child(drawer_el));
    }
}
