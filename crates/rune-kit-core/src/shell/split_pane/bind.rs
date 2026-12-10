//! Drag, step, and keyboard bindings for a [`SplitPane`](super::SplitPane) divider handle.

use std::cell::{Cell, OnceCell};
use std::rc::Rc;

use rune::{Direction, Drag, El, KeyEvent, Phase, Tx};
use rune_headless::split_drag::{
    DragDirection, SplitDragEffect, SplitKeyConfig, SplitKeyOutcome, clamp_ratio, ratio_bounds, step_key,
};

use super::drag::SplitDrag;
use super::{ChangeBind, HandleCfg, SplitAxis, drawn_ratio};

pub(super) fn change_bind<S: 'static>(f: impl Fn(&mut S, f32, &mut Tx) + 'static) -> ChangeBind {
    let f = Rc::new(f);
    Box::new(move |handle: El, cfg: HandleCfg, drag_cell: Rc<OnceCell<Rc<SplitDrag>>>, measured: Option<f32>| {
        let live = Rc::new(Cell::new(cfg.ratio));
        let (f_drag, live_drag, cell_drag) = (Rc::clone(&f), Rc::clone(&live), Rc::clone(&drag_cell));
        let mut handle = handle.on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            let Some(drag) = cell_drag.get() else { tx.live_only(); return; };
            match d.phase {
                Phase::Down => {
                    let (avail, min_f) = cfg.clamp_inputs(Some(drag), measured);
                    let start_ratio = drawn_ratio(live_drag.get(), avail, min_f, cfg.min_second, cfg.min_applies);
                    live_drag.set(start_ratio);
                    drag.press(start_ratio, avail, min_f, cfg.min_second, d.window_point());
                }
                Phase::Move => {
                    let (pos, dir) = cfg.axis.drag_input(d);
                    let Some(effects) = drag.moved(d.window_point(), pos, dir) else { tx.live_only(); return; };
                    if let Some(SplitDragEffect::UpdateLive(next)) = effects.effect {
                        live_drag.set(next);
                        tx.instant();
                        f_drag(s, next, tx);
                    } else {
                        tx.live_only();
                    }
                }
                Phase::Up => {
                    let Some(effects) = drag.release(d.cancelled()) else { tx.live_only(); return; };
                    if let Some(SplitDragEffect::Cancel { restore, changed: true }) = effects.effect {
                        live_drag.set(restore);
                        f_drag(s, restore, tx);
                    }
                }
            }
        });
        let (f_step, live_step, cell_step) = (Rc::clone(&f), Rc::clone(&live), Rc::clone(&drag_cell));
        handle = handle.on_step(move |s: &mut S, steps: i32, tx: &mut Tx| {
            let (avail, min_f) = cfg.clamp_inputs(cell_step.get(), measured);
            let before = live_step.get();
            let next = clamp_ratio(before + steps as f32 * cfg.fine, avail, min_f, cfg.min_second);
            if (next - before).abs() > f32::EPSILON { live_step.set(next); f_step(s, next, tx); } else { tx.live_only(); }
        });
        let (f_limit, live_limit, cell_limit) = (Rc::clone(&f), Rc::clone(&live), Rc::clone(&drag_cell));
        handle = handle.on_step_limit(move |s: &mut S, to_max: bool, tx: &mut Tx| {
            let (avail, min_f) = cfg.clamp_inputs(cell_limit.get(), measured);
            let before = live_limit.get();
            let next = clamp_ratio(if to_max { 1.0 } else { 0.0 }, avail, min_f, cfg.min_second);
            if (next - before).abs() > f32::EPSILON { live_limit.set(next); f_limit(s, next, tx); } else { tx.live_only(); }
        });
        let (f_set, live_set, cell_set) = (Rc::clone(&f), Rc::clone(&live), Rc::clone(&drag_cell));
        handle = handle.on_set_value(move |s: &mut S, value: f64, tx: &mut Tx| {
            if !value.is_finite() { tx.live_only(); return; }
            let (avail, min_f) = cfg.clamp_inputs(cell_set.get(), measured);
            let before = live_set.get();
            let next = clamp_ratio(value as f32, avail, min_f, cfg.min_second);
            if (next - before).abs() > f32::EPSILON { live_set.set(next); f_set(s, next, tx); } else { tx.live_only(); }
        });
        if cfg.tab_stop {
            let (f_key, live_key, cell_key) = (f, live, drag_cell);
            handle = handle.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
                let (avail, min_f) = cfg.clamp_inputs(cell_key.get(), measured);
                let (lo, hi) = ratio_bounds(avail, min_f, cfg.min_second);
                let dir = match cfg.axis {
                    SplitAxis::Horizontal => DragDirection::from_reversed(tx.key_direction() == Direction::Rtl),
                    SplitAxis::Vertical => DragDirection::Forward,
                };
                let key_cfg = SplitKeyConfig::new(cfg.axis.key_axis(), dir, cfg.fine, cfg.coarse, lo, hi).home(lo).end(hi);
                match step_key(live_key.get(), ev, &key_cfg) {
                    SplitKeyOutcome::Unhandled => false,
                    SplitKeyOutcome::Set { value, changed } => {
                        if changed { live_key.set(value); f_key(s, value, tx); } else { tx.live_only(); }
                        true
                    }
                }
            });
        }
        handle
    })
}
