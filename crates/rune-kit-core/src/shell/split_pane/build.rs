use std::cell::OnceCell;
use std::rc::Rc;

use rune::{Color, El, Transition, TxHandler, col, el, memo, row};
use rune_headless::split_drag::{clamp_ratio, ratio_bounds};

use super::drag::{
    SplitDrag, active_drag, cached_span, cancel_unique_drag, has_active_drag, kept, path_contains, pointer_all,
    rect_height, rect_width, split_map,
};
use super::{DEFAULT_LABEL, HandleCfg, HandleOverlay, MinApplies, SplitAxis, SplitPane, drawn_ratio, is_overlay_span};
use crate::{FocusRingMetrics, Kit};

impl SplitPane {
    /// Builds the split layout element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let axis = self.axis;
        let has_explicit_key = self.key.is_some();
        let track_layout = self.overlay_below.is_some();
        let has_mins = self.min_first > 0.0 || self.min_second > 0.0;
        let container_key = self.key.unwrap_or_else(|| "split-pane".to_owned());
        let handle_key = self.handle_key.unwrap_or_else(|| {
            if has_explicit_key { [container_key.as_str(), "-handle"].concat() } else { "split-handle".to_owned() }
        });
        let scrim_key = if has_explicit_key { [container_key.as_str(), "-scrim"].concat() } else { "split-scrim".to_owned() };
        let read_span = |key: &str| match axis {
            SplitAxis::Horizontal => memo::layout_with(key, rect_width),
            SplitAxis::Vertical => memo::layout_with(key, rect_height),
        };
        let measured = if track_layout {
            read_span(&container_key)
        } else if has_explicit_key && has_mins {
            (rune::current_runtime_id() != 0)
                .then(|| cached_span(&split_map(), &container_key, axis))
                .flatten()
                .or_else(|| read_span(&container_key))
        } else {
            None
        };
        let min_applies = self.min_applies;
        let overlay = measured.is_some_and(|sp| is_overlay_span(sp, self.overlay_below));
        let available = measured.map(|sp| (sp - self.divider_width).max(0.0)).unwrap_or(0.0);
        let eff_min_first = if overlay { 0.0 } else { self.min_first };
        let (min_r, max_r) = ratio_bounds(available, eff_min_first, self.min_second);
        let drawn = drawn_ratio(self.ratio, available, eff_min_first, self.min_second, min_applies);
        let disabled = self.disabled;
        if disabled && rune::current_runtime_id() != 0 {
            // Cancel before flatten runs so earlier sibling panes in a nested split tree never
            // see a stale active drag and mount an orphaned `split-drag-shield`.
            cancel_unique_drag(&split_map(), has_explicit_key.then_some(container_key.as_str()), axis);
        }
        let divider_color = self.divider_color.unwrap_or(k.c.border_muted);
        let active_color = self.active_color.unwrap_or(k.c.border_focus);
        let hover_key: Option<Rc<str>> = (!disabled && self.hover_color.is_some())
            .then(|| format!("split-hover:{container_key}:{handle_key}").into());
        let label = self.label.unwrap_or_else(|| DEFAULT_LABEL.to_owned());
        let cfg = HandleCfg {
            axis, ratio: drawn, min_first: self.min_first, min_second: self.min_second, min_applies,
            overlay_below: self.overlay_below, divider_width: self.divider_width,
            fine: self.step[0], coarse: self.step[1], tab_stop: self.tab_stop,
        };
        let drag_cell: Rc<OnceCell<Rc<SplitDrag>>> = Rc::new(OnceCell::new());

        let with_shield = |e: El| -> El {
            e.bind_path(move |slot_path, patch| {
                if let Some((active_path, active_axis)) = active_drag(&split_map())
                    && !path_contains(slot_path, &active_path)
                {
                    patch.child(
                        el().key("split-drag-shield").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                            .hit().cursor(active_axis.cursor()).fill(Color::TRANSPARENT).a11y_hidden().transition(Transition::none()),
                    );
                }
            })
        };
        let slot = |key: &'static str, weight: f32, content: El| -> El {
            let s = el().key(key).grow(weight).min_w(0.0).min_h(0.0).child(content.w_full().h_full().min_w(0.0).min_h(0.0));
            let s = match axis { SplitAxis::Horizontal => s.h_full(), SplitAxis::Vertical => s.w_full() };
            with_shield(s)
        };
        let mut divider = el().key("split-divider").fill(divider_color).a11y_hidden().bind_path(move |div_path, patch| {
            if let Some((active_path, _)) = active_drag(&split_map())
                && div_path.strip_prefix(active_path.as_str()) == Some("/split-panes/split-divider")
            {
                patch.child(
                    el().key("split-divider-active").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .fill(active_color).a11y_hidden().transition(Transition::none()),
                );
            }
        });
        if !disabled && let (Some(hover_color), Some(hk)) = (self.hover_color, hover_key.as_ref()) {
            divider = k.apply_hover_motion(divider.hover_group_shared(Rc::clone(hk))).child(
                el().key("split-divider-hover")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .fill(Color::TRANSPARENT)
                    .group_fill(hover_color)
                    .a11y_hidden(),
            );
        }
        divider = match axis {
            SplitAxis::Horizontal => divider.w(self.divider_width).min_w(self.divider_width).h_full(),
            SplitAxis::Vertical => divider.w_full().h(self.divider_width).min_h(self.divider_width),
        };
        let spacer = |key: &'static str, weight: f32| -> El {
            let s = el().key(key).grow(weight).min_w(0.0).min_h(0.0).a11y_hidden();
            match axis { SplitAxis::Horizontal => s.h_full(), SplitAxis::Vertical => s.w_full() }
        };
        let panes_base = match axis { SplitAxis::Horizontal => row(), SplitAxis::Vertical => col() }
            .key("split-panes").w_full().h_full().min_w(0.0).min_h(0.0);
        let panes = if overlay {
            // Keep `split-first`, `split-divider`, and `split-second` at the same tree paths as
            // inline mode so focus, scroll state, and nested splits survive crossing the breakpoint.
            let first_slot = with_shield(
                el().key("split-first").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .min_w(0.0).min_h(0.0).child(self.first.w_full().h_full().min_w(0.0).min_h(0.0)),
            );
            // `.hit()` alone does not claim `primary_target`; absorb primary presses with a
            // non-focusable `role("none")` no-op handler so clicks never leak to `first` or the
            // dismiss scrim while children remain in the accessibility tree.
            let mut second_slot = k.elevate(
                slot("split-second", 1.0 - drawn, self.second)
                    .role("none")
                    .fill(k.c.bg_base)
                    .hit()
                    .on_press(TxHandler::any(|tx| tx.live_only()))
                    .focusable(false),
                &k.elevation.floating,
            );
            let scrim = if self.overlay_scrim.is_some() || self.bind_dismiss.is_some() {
                let color = self.overlay_scrim.unwrap_or(Color::TRANSPARENT);
                let mut backdrop = with_shield(
                    el().key(scrim_key).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .role("none").a11y_hidden().hit().fill(color).focusable(false),
                );
                if let Some(bind_dismiss) = self.bind_dismiss {
                    (backdrop, second_slot) = bind_dismiss(backdrop, second_slot);
                } else {
                    backdrop = backdrop.on_press(TxHandler::any(|tx| tx.live_only()));
                }
                Some(backdrop)
            } else {
                None
            };
            panes_base
                .child(first_slot)
                .children(scrim)
                .child(spacer("split-overlay-spacer", drawn))
                .child(divider)
                .child(second_slot)
        } else {
            panes_base
                .child(slot("split-first", drawn, self.first))
                .child(divider)
                .child(slot("split-second", 1.0 - drawn, self.second))
        };

        let pad = ((self.handle_size - self.divider_width) * 0.5).max(0.0);
        let mut handle = el()
            .key(handle_key)
            .role("separator")
            .orientation(axis.aria_orientation())
            .label(label)
            .range_value(f64::from(drawn), f64::from(min_r), f64::from(max_r))
            .range_step(f64::from(self.step[0]))
            .fill(Color::TRANSPARENT)
            .transition(Transition::none());
        if let Some(help) = self.help { handle = handle.help(help); }
        handle = match axis {
            SplitAxis::Horizontal => handle.pin(Some(-pad), Some(0.0), Some(-pad), Some(0.0)).hit_slop_xy(self.handle_hit_slop, 0.0),
            SplitAxis::Vertical => handle.pin(Some(0.0), Some(-pad), Some(0.0), Some(-pad)).hit_slop_xy(0.0, self.handle_hit_slop),
        };
        if disabled {
            handle = handle.disabled(true).focusable(false);
        } else {
            handle = handle.cursor(axis.cursor());
            if let Some(hk) = hover_key {
                handle = k.apply_hover_motion(handle.hover_group_shared(hk));
            } else if self.handle_overlay.is_some() {
                handle = k.apply_hover_motion(handle.hover_group());
            }
            if let Some(bind) = self.bind_change { handle = bind(handle, cfg, Rc::clone(&drag_cell), measured); }
            handle = if self.tab_stop {
                let fr = k.focus_ring_metrics_or(FocusRingMetrics::inset(2.0));
                handle.focusable(true).focus_ring(fr.width, fr.offset, k.c.border_focus)
            } else {
                handle.focusable(false)
            };
        }
        if let Some(overlay) = self.handle_overlay {
            let overlay_el = match overlay {
                HandleOverlay::El(e) => e,
                HandleOverlay::With(f) => f(axis, disabled),
            };
            handle = handle.center().child(overlay_el);
        }

        let mut handle_anchor = el().key("split-handle-anchor");
        handle_anchor = match axis {
            SplitAxis::Horizontal => handle_anchor.w(self.divider_width).min_w(self.divider_width).h_full(),
            SplitAxis::Vertical => handle_anchor.w_full().h(self.divider_width).min_h(self.divider_width),
        };
        if !disabled && let Some(bind_dbl) = self.bind_double {
            (handle, handle_anchor) = bind_dbl(handle, handle_anchor, self.tab_stop);
        }
        handle_anchor = handle_anchor.child(handle);

        let handle_track = match axis { SplitAxis::Horizontal => row(), SplitAxis::Vertical => col() }
            .key("split-handle-track").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .child(spacer("split-spacer-first", drawn))
            .child(handle_anchor)
            .child(spacer("split-spacer-second", 1.0 - drawn));

        let (cell_bind, cell_layout) = (Rc::clone(&drag_cell), drag_cell);
        let (raw_ratio, min_first, min_second, divider_width) =
            (self.ratio, self.min_first, self.min_second, self.divider_width);
        let key_for_bind = has_explicit_key.then(|| container_key.clone());
        el().key(container_key).w_full().h_full().min_w(0.0).min_h(0.0)
            .bind_path(move |path, patch| {
                let map = split_map();
                let drag = kept(&map, path, axis);
                if disabled {
                    drag.cancel_if_active();
                }
                if let Some(k) = &key_for_bind {
                    drag.key.get_or_init(|| k.clone());
                }
                if let Some(sp) = measured && (track_layout || drag.span.get() <= 0.0) {
                    drag.span.set(sp);
                }
                cell_bind.get_or_init(|| drag);
                if has_active_drag(&map) {
                    patch.on_pointer_move_any(move |p, tx| {
                        if !pointer_all(&map, [p.window_x, p.window_y]) { tx.live_only(); }
                    });
                }
            })
            .on_layout_any(move |rect, tx| {
                let Some(drag) = cell_layout.get() else { tx.live_only(); return; };
                let prev_span = drag.span.get();
                let new_span = axis.span([rect[2], rect[3]]);
                if (prev_span - new_span).abs() > f32::EPSILON {
                    drag.span.set(new_span);
                    if !track_layout && min_applies == MinApplies::LayoutAndChanges {
                        let next = clamp_ratio(raw_ratio, (new_span - divider_width).max(0.0), min_first, min_second);
                        if (next - drawn).abs() > 1e-4 { tx.instant(); return; }
                    }
                }
                tx.live_only();
            })
            .child(panes)
            .child(handle_track)
    }
}
