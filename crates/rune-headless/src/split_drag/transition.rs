use super::{
    DragAnchor, SplitDragConfig, SplitDragEffect, SplitDragEffects, SplitDragEvent, SplitDragState, hit_bound,
    is_primary_click, nonneg, normalize_bounds, pos, snap_value, value_changed,
};

/// Pure transition function advancing `state` for `event` under `config`.
pub fn step(
    state: &mut SplitDragState,
    event: SplitDragEvent,
    config: &SplitDragConfig,
) -> SplitDragEffects {
    use SplitDragEvent as Ev;
    use SplitDragState as St;
    match event {
        Ev::Press {
            origin: o,
            value: v,
            min,
            max,
            clicks,
        } => {
            let ok = !(config.ignore_multi_click && !is_primary_click(clicks))
                && o.is_finite()
                && v.is_finite();
            let Some((min, max)) = ok.then(|| normalize_bounds(min, max)).flatten() else {
                return SplitDragEffects::EMPTY;
            };
            *state = St::Pressed {
                origin: o,
                base_value: v,
                initial_value: v,
                min,
                max,
                reanchored: false,
            };
            SplitDragEffects::EMPTY
        }
        Ev::Reanchor {
            origin,
            base_value,
            min,
            max,
        } => {
            let ok = origin.is_finite() && base_value.is_finite();
            let Some((min, max)) = ok.then(|| normalize_bounds(min, max)).flatten() else {
                return SplitDragEffects::EMPTY;
            };
            match state {
                St::Idle => {}
                St::Pressed {
                    origin: o,
                    base_value: b,
                    min: l,
                    max: h,
                    reanchored: r,
                    ..
                } => {
                    (*o, *b, *l, *h, *r) = (origin, base_value, min, max, true);
                }
                St::Dragging {
                    origin: o,
                    base_value: b,
                    min: l,
                    max: h,
                    anchor: a,
                    ..
                } => {
                    (*o, *b, *l, *h, *a) =
                        (origin, base_value, min, max, DragAnchor::ReanchoredPending);
                }
            }
            SplitDragEffects::EMPTY
        }
        Ev::Moved { position } => apply_move(state, position, config),
        Ev::Release => finish_drag(state, false, config.epsilon),
        Ev::Cancel => finish_drag(state, true, config.epsilon),
        Ev::Reset { value } if value.is_finite() => {
            *state = St::Idle;
            SplitDragEffects::only(SplitDragEffect::Reset { value })
        }
        Ev::Reset { .. } => SplitDragEffects::EMPTY,
    }
}

fn finish_drag(st: &mut SplitDragState, cancel: bool, eps: f32) -> SplitDragEffects {
    let (Some(i), Some(c), Some((lo, hi))) = (st.initial_value(), st.current_value(), st.bounds())
    else {
        return SplitDragEffects::EMPTY;
    };
    let changed = match *st {
        SplitDragState::Idle => false,
        SplitDragState::Pressed { reanchored, .. } => reanchored,
        SplitDragState::Dragging {
            bucket_baseline: k,
            anchor,
            ..
        } => {
            anchor != DragAnchor::Initial
                || k != i
                || value_changed(c, i, eps)
                || (c != i && (c == lo || c == hi || i <= lo || i >= hi))
        }
    };
    *st = SplitDragState::Idle;
    SplitDragEffects::only(if cancel {
        SplitDragEffect::Cancel {
            restore: i,
            changed,
        }
    } else {
        SplitDragEffect::Commit { value: c, changed }
    })
}

fn apply_move(st: &mut SplitDragState, p: f32, cfg: &SplitDragConfig) -> SplitDragEffects {
    if !p.is_finite() || !cfg.scale.is_finite() || cfg.scale <= 0.0 {
        return SplitDragEffects::EMPTY;
    }
    let (o, b, init, pc, pk, min, max, from_pressed, was_re) = match *st {
        SplitDragState::Idle => return SplitDragEffects::EMPTY,
        SplitDragState::Pressed {
            origin: o,
            base_value: b,
            initial_value: i,
            min,
            max,
            reanchored,
        } => (o, b, i, i, i, min, max, true, reanchored),
        SplitDragState::Dragging {
            origin: o,
            base_value: b,
            initial_value: i,
            current: c,
            bucket_baseline: k,
            min,
            max,
            anchor,
        } => (
            o,
            b,
            i,
            c,
            k,
            min,
            max,
            false,
            anchor != DragAnchor::Initial,
        ),
    };
    let travel = p - o;
    let thresh = nonneg(cfg.threshold);
    let over = if thresh == 0.0 {
        travel.abs() > 0.0
    } else {
        travel.abs() >= thresh
    };
    if !travel.is_finite() || (from_pressed && !over) {
        return SplitDragEffects::EMPTY;
    }
    let raw = b + cfg.direction.apply(travel) / cfg.scale;
    if !raw.is_finite() {
        return SplitDragEffects::EMPTY;
    }
    let detents = cfg.snap_detents();
    let snap = nonneg(cfg.snap_threshold);
    let next = snap_value(raw, detents, snap, min, max).clamp(min, max);
    let hit_detent = snap > 0.0 && next != pc && detents.contains(&next);
    let crossed = crossed_bucket(next, pk, min, max, cfg.bucket_step, cfg.epsilon);
    let emit = value_changed(next, pc, cfg.epsilon)
        || hit_bound(next, pc, min, max)
        || hit_detent
        || pc < min
        || pc > max
        || (crossed && next != pc);
    let anchor = if was_re {
        DragAnchor::Reanchored
    } else {
        DragAnchor::Initial
    };
    *st = SplitDragState::Dragging {
        origin: o,
        base_value: b,
        initial_value: init,
        current: if emit { next } else { pc },
        bucket_baseline: if crossed { next } else { pk },
        min,
        max,
        anchor,
    };
    SplitDragEffects {
        effect: emit.then_some(SplitDragEffect::UpdateLive(next)),
        became_dragging: from_pressed,
        bucket_or_bound_crossed: crossed,
    }
}

fn crossed_bucket(next: f32, base: f32, min: f32, max: f32, step: Option<f32>, eps: f32) -> bool {
    let Some(s) = pos(step) else { return false };
    if hit_bound(next, base, min, max) {
        return true;
    }
    if !value_changed(next, base, eps) {
        return false;
    }
    let (a, b) = (next / s, base / s);
    a.is_finite() && b.is_finite() && a.floor() != b.floor()
}
