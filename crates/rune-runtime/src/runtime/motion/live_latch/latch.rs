//! Latching what live sources published into the scene each frame: live text, laid out in
//! place or reflowed once layout assigns its box, and bound values, snapped, animated or
//! patched into the next layout.
use super::*;

#[inline]
fn is_quiet_live_track_bound(
    bound: &crate::live::Bound,
    is_present: bool,
    exiting_any: bool,
    scene: &Scene,
    node_id: NodeId,
) -> bool {
    let is_off = match bound.property {
        crate::live::Property::Opacity => false,
        crate::live::Property::Offset => true,
        _ => return false,
    };
    let not_anim = if is_off {
        !scene.store().is_animating(node_id, prop::OFFSET)
    } else {
        !scene.store().is_animating(node_id, prop::OPACITY)
    };
    is_present
        && not_anim
        && bound.is_tween()
        && bound.enter.is_none()
        && bound.leave.is_none()
        && scene.contains(node_id)
        && !(exiting_any && matches!(scene.phase(node_id), Some(PresencePhase::Exiting { .. })))
}

impl timer_wake::FrameState {
    /// Latches live text and bindings on nodes `live` (`NodeLists::live`) of `nodes`.
    /// Only `nodes[..present_len]` are mounted in `taffy`; retired exiting nodes at
    /// `i >= present_len` keep updating their text in place without touching `taffy`.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn latch_live(
        &mut self,
        nodes: &mut [Node],
        tables: &mut types::NodeTables,
        local_overrides: &mut HashMap<NodeId, MRect>,
        root_origins: &mut [[f32; 2]],
        exiting_boxes: &HashMap<NodeId, rune_layout::BoxLayout>,
        hidden_boxes: &[(NodeId, rune_layout::BoxLayout)],
        present_len: usize,
        live: &[usize],
        frozen_texts: &crate::runtime::selectable::freeze::FrozenMap,
        scene: &mut Scene,
        text: &mut TextSystem,
        taffy: &mut LayoutEngine,
        scale: f32,
        clock: f64,
        pending: bool,
        delay_lead: f64,
        a11y_active: bool,
    ) -> bool {
        self.last_latch_mutated = false;
        self.last_latch_only_direct_fills = false;
        self.last_latch_direct_fills.clear();
        self.last_latch_only_quiet_tracks = false;
        self.last_latch_quiet_tracks.clear();
        if !self.live.latch_begin(pending, !self.live_subscriptions.is_empty()) { return false; }
        let mut active = false;
        let mut mutated = false;
        let mut only_direct_fills = true;
        let mut only_quiet_tracks = true;
        let mut text_changed = false;
        let mut paint_text_changed = false;
        let mut inline_placed = false;
        let present_len = present_len.min(nodes.len());
        let exiting_any = !scene.exiting().is_empty();
        for &i in live {
            if i >= nodes.len() {
                continue;
            }
            let is_present = i < present_len;
            let mut layout_text_in_place = false;
            let mut deferred_reflow = false;
            let mut node_text_changed = false;
            let mut has_inline_boxes = false;
            let (can_reflow, is_fixed_box) = {
                let node = &nodes[i];
                let dirty_reflow = is_present
                    && node.cold.text_ref().is_some_and(|tn| {
                        tn.spec.cold.live_reflow
                            && tn.spec.cold.live.as_ref().is_some_and(|live| {
                                live.is_dirty(node.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.live_text_seen))
                            })
                    })
                    && scene.contains(node.id)
                    && !(exiting_any && matches!(scene.phase(node.id), Some(PresencePhase::Exiting { .. })))
                    && taffy.mounted_node_index(node.id.0) == Some(i);
                (dirty_reflow, dirty_reflow && fixed_taffy_box(taffy, &nodes[..present_len], i))
            };
            {
                let node = &mut nodes[i];
                let live_dirty = node.cold.text_ref().is_some_and(|tn| {
                    tn.spec.cold.live.as_ref().is_some_and(|live| {
                        live.is_dirty(node.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.live_text_seen))
                    })
                });
                if live_dirty
                    && !crate::runtime::selectable::freeze::suppress_frozen_live_node(frozen_texts, node)
                    && let Some(ex) = node.cold.extra_mut()
                    && let Some(tn) = ex.text.as_mut()
                    && let Some(live) = tn.spec.cold.live.clone()
                {
                    let spec = &mut tn.spec;
                    let cold = &mut *ex.cold;
                    let rare = &mut *cold.rare;
                    let seen = &mut rare.live_text_seen;
                    // Commit builds nodes unread and flatten seeds reflowing text; the first read
                    // after a build only attaches the node and must not snap the commit's springs.
                    let attached = seen.is_some();
                    if let Some((live_text, instant)) = live.read_mode(seen) {
                        if spec.source_text() != &*live_text {
                            if !spec.cold.live_reflow && rare.live_placeholder.is_none() {
                                let (single_line_size, single_line_baseline) = (!spec.wrap && cold.elided.is_none())
                                    .then(|| {
                                        let TextLayout::Single(l) = tn.layout.as_ref()? else { return None };
                                        Some((
                                            Some((
                                                scale.to_bits(),
                                                tn.epoch,
                                                crate::runtime::commit::text_layout::text_width(l.full_width()) / scale,
                                                crate::runtime::commit::text_layout::clamped_height(l, spec, scale) / scale,
                                            )),
                                            l.get(0).map(|line| line.metrics().baseline / scale).filter(|b| b.is_finite()),
                                        ))
                                    })
                                    .flatten()
                                    .unwrap_or((None, None));
                                rare.live_placeholder = Some(Box::new(crate::runtime::types::LivePlaceholder {
                                    content: spec.content.as_str().to_owned(),
                                    shape: spec.shape(),
                                    inline_boxes: spec.cold.inline_boxes.clone(),
                                    single_line_size,
                                    single_line_baseline,
                                }));
                            }
                            let cur_epoch = text.text_epoch();
                            let old_metrics = (can_reflow && !is_fixed_box && tn.epoch == cur_epoch && cold.elided.is_none())
                                .then(|| single_line_metrics(tn.layout.as_ref(), spec, scale))
                                .flatten();
                            spec.replace_content(crate::el::TextStr::from(&*live_text));
                            spec.remap_inline_boxes_for_live();
                            spec.apply_case();
                            node_text_changed = true;
                            has_inline_boxes = !spec.cold.inline_boxes.is_empty();
                            let plain_single = !spec.wrap && !spec.truncate && spec.max_lines == 0 && !has_inline_boxes && spec.cold.font_features.is_empty() && spec.cold.mono_tab_columns == crate::text::DEFAULT_MONO_TAB_COLUMNS && spec.cold.line_height_mode == crate::text::LineHeightMode::Relative;
                            if plain_single {
                                let tabular_ok = spec.cold.text_indent == 0.0 && spec.cold.hanging_indent.is_none() && spec.cold.line_layouts.is_empty()
                                    && spec.dir() != crate::text::TextDir::Fixed(crate::el::Flow::Rtl);
                                if tabular_ok {
                                    let layout = text.layout_live_tabular_into(&spec.content, spec.style, scale, &mut rare.tabular_layout);
                                    tn.layout = Some(TextLayout::Single(layout));
                                } else {
                                    rare.tabular_layout = None;
                                    tn.layout = Some(TextLayout::Single(text.layout_live(&spec.content, spec.style, scale)));
                                }
                                tn.epoch = text.text_epoch();
                                if can_reflow && !is_fixed_box {
                                    let new_metrics = single_line_metrics(tn.layout.as_ref(), spec, scale);
                                    if old_metrics.is_none() || old_metrics != new_metrics {
                                        self.live_text_reflows.push(crate::runtime::commit::live_size::LiveTextReflow {
                                            id: node.id,
                                            instant,
                                            snap_only: false,
                                        });
                                    } else if instant && attached && scene.store().running() {
                                        self.live_text_reflows.push(crate::runtime::commit::live_size::LiveTextReflow {
                                            id: node.id,
                                            instant: true,
                                            snap_only: true,
                                        });
                                    }
                                }
                            } else if can_reflow && !is_fixed_box {
                                // Defer re-wrapping/elision until after Taffy assigns the new box width.
                                rare.tabular_layout = None;
                                cold.elided = None;
                                tn.layout = None;
                                deferred_reflow = true;
                                self.live_text_reflows.push(crate::runtime::commit::live_size::LiveTextReflow {
                                    id: node.id,
                                    instant,
                                    snap_only: false,
                                });
                            } else {
                                rare.tabular_layout = None;
                                layout_text_in_place = true;
                            }
                        } else if can_reflow && instant && attached && scene.store().running() {
                            self.live_text_reflows.push(crate::runtime::commit::live_size::LiveTextReflow {
                                id: node.id,
                                instant: true,
                                snap_only: true,
                            });
                        }
                    }
                }
                if node_text_changed {
                    mutated = true;
                    only_direct_fills = false;
                    only_quiet_tracks = false;
                    paint_text_changed = true;
                    node.epoch = crate::runtime::paint::state::next_epoch();
                    if !node.is_secure() && scene.contains(node.id) {
                        text_changed = true;
                    }
                }
                if layout_text_in_place {
                    crate::runtime::commit::relayout::lay_out_live_text_in_place(text, node, tables, types::NodeGeom::curr(taffy, local_overrides, exiting_boxes, hidden_boxes, root_origins), scale);
                }
            }
            if node_text_changed
                && has_inline_boxes
                && !deferred_reflow
                && is_present
                && taffy.mounted_node_index(nodes[i].id.0) == Some(i)
            {
                crate::runtime::commit::inline::place_inline_children_live(
                    taffy,
                    text,
                    &mut nodes[..present_len],
                    tables,
                    local_overrides,
                    &mut root_origins[..present_len],
                    scene,
                    i,
                    scale,
                );
                taffy.clear_box_written();
                inline_placed = true;
            }
            let node = &mut nodes[i];
            let needs_mut = match node.cold.get().and_then(|c| c.rare.get()) {
                Some(rare) if !rare.live.is_empty() => {
                    let mut any_dirty = false;
                    for bound in &rare.live {
                        let (op, active_now) = bound.peek_read(&self.live_clock, clock);
                        if op.is_some() {
                            any_dirty = true;
                            break;
                        }
                        if active_now {
                            active = true;
                            mutated = true;
                            only_direct_fills = false;
                            if only_quiet_tracks
                                && !is_quiet_live_track_bound(bound, is_present, exiting_any, scene, node.id)
                            {
                                only_quiet_tracks = false;
                            }
                            bound.attach(&self.live_clock, clock);
                        }
                    }
                    any_dirty
                }
                _ => false,
            };
            if !needs_mut {
                continue;
            }
            let node_size = types::NodeGeom::curr(taffy, local_overrides, exiting_boxes, hidden_boxes, root_origins).size(node);
            let Some(ex) = node.cold.extra_mut() else { continue };
            let Some(cold) = ex.cold.get_mut_if_some() else { continue };
            let Some(rare) = cold.rare.get_mut_if_some() else { continue };
            let mut want_collapse: Option<bool> = None;
            for bound in &mut rare.live {
                let (op, active_now) = bound.read(&self.live_clock, clock);
                let is_range = bound.property == crate::live::Property::RangeValue;
                let visual_op = op.is_some() && !is_range;
                active |= active_now;
                mutated |= active_now || visual_op;
                if active_now {
                    only_direct_fills = false;
                }
                if (active_now || visual_op) && only_quiet_tracks {
                    if active_now
                        && is_quiet_live_track_bound(bound, is_present, exiting_any, scene, node.id)
                    {
                        if op.is_some() {
                            let entry = (i, node.id, bound.property == crate::live::Property::Offset);
                            if !self.last_latch_quiet_tracks.contains(&entry) {
                                if self.last_latch_quiet_tracks.len() < timer_wake::MAX_DIRECT_FILL_PATCHES {
                                    self.last_latch_quiet_tracks.push(entry);
                                } else {
                                    only_quiet_tracks = false;
                                }
                            }
                        }
                    } else {
                        only_quiet_tracks = false;
                    }
                }
                let Some(op) = op else { continue };
                let (enter, leave) = (bound.enter, bound.leave);
                use crate::live::{LatchOp, LiveValue, Property};
                fn anchor_delay(a: rune_motion::Anim, lead: f64) -> rune_motion::Anim {
                    if a.delay > 0.0 && lead > 0.0 {
                        rune_motion::Anim { delay: a.delay + lead as f32, ..a }
                    } else {
                        a
                    }
                }
                fn apply<T: rune_motion::Animatable + Copy>(
                    scene: &mut Scene,
                    id: NodeId,
                    prop: Prop<T>,
                    enter: Option<rune_motion::Anim>,
                    leave: Option<rune_motion::Anim>,
                    delay_lead: f64,
                    decode: impl Fn(u128) -> T,
                    op: LatchOp,
                    choose_leave: impl Fn(Option<T>, T) -> bool,
                ) {
                    let lead = delay_lead * f64::from(scene.store().node_time_scale(id));
                    match op {
                        LatchOp::Snap(bits) => scene.snap(id, prop, decode(bits)),
                        LatchOp::Set(bits) => {
                            let v = decode(bits);
                            let anim = if choose_leave(scene.get(id, prop), v) { leave.or(enter) } else { enter };
                            match anim {
                                Some(a) => scene.animate(id, prop, v, anchor_delay(a, lead)),
                                None => scene.set(id, prop, v),
                            }
                        }
                        LatchOp::Moving { to, velocity } => {
                            let v = decode(to);
                            // The velocity's lanes as published, unclamped.
                            let vel = T::read_lanes(&[0, 1, 2, 3].map(|l| f32::decode(velocity >> (32 * l))));
                            let anim = if choose_leave(scene.get(id, prop), v) { leave.or(enter) } else { enter };
                            match anim {
                                Some(a) => scene.animate_with_velocity(id, prop, v, vel, anchor_delay(a, lead)),
                                None => scene.set(id, prop, v),
                            }
                        }
                        LatchOp::Pulse { active, rest, hold } => {
                            let rest_v = decode(rest);
                            let Some(enter_s) = enter else {
                                scene.set(id, prop, rest_v);
                                return;
                            };
                            let active_v = decode(active);
                            let leave_s = leave.unwrap_or(enter_s);
                            scene.pulse(
                                id,
                                prop,
                                active_v,
                                anchor_delay(enter_s, lead),
                                rest_v,
                                anchor_delay(
                                    rune_motion::Anim { delay: (hold as f32).max(1e-4), ..leave_s },
                                    lead,
                                ),
                            );
                        }
                    }
                }
                if bound.property == Property::Fill {
                    let is_direct = only_direct_fills
                        && is_present
                        && enter.is_none()
                        && leave.is_none()
                        && !active_now
                        && matches!(op, LatchOp::Set(_) | LatchOp::Snap(_))
                        && scene.contains(node.id)
                        && !(exiting_any
                            && matches!(scene.phase(node.id), Some(PresencePhase::Exiting { .. })))
                        && !scene.store().is_animating(node.id, P_FILL);
                    if is_direct {
                        if !self
                            .last_latch_direct_fills
                            .iter()
                            .any(|&(_, id)| id == node.id)
                        {
                            if self.last_latch_direct_fills.len()
                                < timer_wake::MAX_DIRECT_FILL_PATCHES
                            {
                                self.last_latch_direct_fills.push((i, node.id));
                            } else {
                                only_direct_fills = false;
                            }
                        }
                    } else {
                        only_direct_fills = false;
                    }
                } else if !is_range {
                    only_direct_fills = false;
                }
                match bound.property {
                    Property::Opacity => apply(
                        scene, node.id, prop::OPACITY, enter, leave, delay_lead,
                        |b| f32::decode(b).clamp(0.0, 1.0), op,
                        |cur, to| cur.is_some_and(|c| to < c),
                    ),
                    Property::Blur => apply(
                        scene, node.id, prop::BLUR, enter, leave, delay_lead,
                        |b| f32::decode(b).max(0.0), op,
                        |cur, to| cur.is_some_and(|c| to < c),
                    ),
                    Property::MotionBlur => apply(
                        scene, node.id, P_MOTION_BLUR, enter, leave, delay_lead,
                        |b| { let [x, y] = <[f32; 2]>::decode(b); rune_motion::Vec2::new(x, y) }, op,
                        |_, _| false,
                    ),
                    Property::MotionBlurAffine => apply(
                        scene, node.id, P_MOTION_BLUR_AFFINE, enter, leave, delay_lead,
                        |b| rune_motion::Corners(<[f32; 4]>::decode(b)), op,
                        |_, _| false,
                    ),
                    Property::Scale => apply(
                        scene, node.id, prop::SCALE, enter, leave, delay_lead,
                        |b| f32::decode(b).max(0.0), op,
                        |cur, to| cur.is_some_and(|c| to < c),
                    ),
                    Property::WidthFrac => apply(
                        scene, node.id, P_W_FRAC, enter, leave, delay_lead,
                        |b| f32::decode(b).max(0.0), op,
                        |cur, to| cur.is_some_and(|c| to < c),
                    ),
                    Property::HeightFrac => apply(
                        scene, node.id, P_H_FRAC, enter, leave, delay_lead,
                        |b| f32::decode(b).max(0.0), op,
                        |cur, to| cur.is_some_and(|c| to < c),
                    ),
                    Property::Rotation => apply(
                        scene, node.id, prop::ROTATION, enter, leave, delay_lead,
                        f32::decode, op,
                        |_, _| false,
                    ),
                    Property::RotateY => apply(
                        scene, node.id, P_ROTATE_Y, enter, leave, delay_lead,
                        |b| { let v = f32::decode(b); if v.is_finite() { v } else { 0.0 } }, op,
                        |_, _| false,
                    ),
                    Property::RotateX => apply(
                        scene, node.id, P_ROTATE_X, enter, leave, delay_lead,
                        |b| { let v = f32::decode(b); if v.is_finite() { v } else { 0.0 } }, op,
                        |_, _| false,
                    ),
                    Property::Offset => apply(
                        scene, node.id, prop::OFFSET, enter, leave, delay_lead,
                        |b| { let [x, y] = <[f32; 2]>::decode(b); rune_motion::Vec2::new(x, y) }, op,
                        |_, _| false,
                    ),
                    Property::Trim => apply(
                        scene, node.id, P_TRIM, enter, leave, delay_lead,
                        |b| { let [s, e] = <[f32; 2]>::decode(b); rune_motion::Vec2::new(s, e) }, op,
                        |_, _| false,
                    ),
                    Property::IconProgress => apply(
                        scene, node.id, P_ICON_PROGRESS, enter, leave, delay_lead,
                        |b| f32::decode(b).clamp(0.0, 1.0), op,
                        |cur, to| cur.is_some_and(|c| to < c),
                    ),
                    Property::ConicAngle => apply(
                        scene, node.id, P_CONIC_ANGLE, enter, leave, delay_lead,
                        |b| { let v = f32::decode(b); if v.is_finite() { v } else { 0.0 } }, op,
                        |_, _| false,
                    ),
                    Property::DashPhase => apply(
                        scene, node.id, P_DASH_PHASE, enter, leave, delay_lead,
                        |b| { let v = f32::decode(b); if v.is_finite() { v } else { 0.0 } }, op,
                        |_, _| false,
                    ),
                    Property::Fill | Property::TextColor | Property::Border | Property::Shadow | Property::GradientTop | Property::GradientBottom => {
                        let bits = match op {
                            LatchOp::Snap(b) | LatchOp::Set(b) | LatchOp::Moving { to: b, .. } | LatchOp::Pulse { rest: b, .. } => b,
                        };
                        // The renderer uses the exact authored colour after its track settles.
                        let c = Color::decode(bits);
                        let p = match bound.property {
                            Property::Fill => { node.vis.fill = c; P_FILL }
                            Property::TextColor => {
                                if let Some(tn) = ex.text.as_mut() { if tn.spec.color != c { tn.spec.color = c; } }
                                else if node.vis.icon.as_ref().is_some_and(|(_, ic)| *ic != c) && let Some((_, ic)) = &mut node.vis.cold_mut().icon { *ic = c; }
                                P_TEXT
                            }
                            Property::Border => { node.vis.set_border_color(c); P_BORDER }
                            Property::Shadow => {
                                if node.vis.shadows.first().is_some_and(|s| s.color != c) { node.vis.cold_mut().shadows[0].color = c; }
                                P_SHADOWS[0]
                            }
                            _ => {
                                let k = usize::from(bound.property == Property::GradientBottom);
                                if node.vis.gradient.as_deref().is_some_and(|g| g[k] != c)
                                    && let Some(g) = node.vis.cold_mut().gradient.as_deref_mut() { g[k] = c; }
                                P_GRADIENT[k]
                            }
                        };
                        apply(scene, node.id, p, enter, leave, delay_lead, Color::decode, op, |_, _| false);
                    }
                    Property::RangeValue => {
                        // Assistive technology hears where a smoothed value lands, not each spring step.
                        let bits = match op {
                            LatchOp::Snap(b) | LatchOp::Set(b) | LatchOp::Moving { to: b, .. } | LatchOp::Pulse { rest: b, .. } => b,
                        };
                        let v = f64::from(f32::decode(bits));
                        if cold
                            .a11y
                            .more
                            .as_ref()
                            .is_some_and(|m| m.range.is_some_and(|r| r.value != v))
                            && let Some(r) = cold.a11y.more.as_deref_mut().and_then(|m| m.range.as_mut())
                        {
                            let old_v = r.value;
                            r.value = v;
                            let in_scene = scene.contains(node.id);
                            text_changed |= in_scene;
                            self.live.record_range_change(node.id, old_v, v, in_scene, a11y_active);
                        }
                    }
                    Property::Width | Property::Height => {
                        let is_height = bound.property == Property::Height;
                        let sanitize = crate::runtime::commit::live_size::sanitize_live_size;
                        if enter.is_none() {
                            let bits = match op {
                                LatchOp::Snap(b) | LatchOp::Set(b) | LatchOp::Moving { to: b, .. } | LatchOp::Pulse { rest: b, .. } => b,
                            };
                            if let Some(v) = sanitize(f32::decode(bits)) {
                                self.live_size_patches.push(crate::runtime::commit::live_size::LiveSizePatch { id: node.id, is_height, value: v });
                            }
                        } else {
                            let prop = if is_height { P_LIVE_H } else { P_LIVE_W };
                            if bound.is_auto_open()
                                && matches!(op, LatchOp::Snap(b) if sanitize(f32::decode(b)).is_none())
                            {
                                if let Some(h) = sanitize(node_size.1) {
                                    scene.snap(node.id, prop, h);
                                }
                                want_collapse = Some(false);
                                continue;
                            }
                            let (nw, nh) = node_size; let fallback = scene.get(node.id, prop).unwrap_or(if is_height { nh } else { nw });
                            let valid = match op {
                                LatchOp::Snap(b) | LatchOp::Set(b) | LatchOp::Moving { to: b, .. } => sanitize(f32::decode(b)).is_some(),
                                LatchOp::Pulse { active: a, rest: r, .. } => sanitize(f32::decode(a)).is_some() && sanitize(f32::decode(r)).is_some(),
                            };
                            if valid {
                                apply(
                                    scene, node.id, prop, enter, leave, delay_lead,
                                    |b| sanitize(f32::decode(b)).unwrap_or(fallback), op,
                                    |cur, to| cur.is_some_and(|c| to < c),
                                );
                                let running = scene.store().is_animating(node.id, prop);
                                if bound.is_auto_open() && !running {
                                    self.live_size_patches.push(
                                        crate::runtime::commit::live_size::LiveSizePatch::auto(
                                            node.id, is_height,
                                        ),
                                    );
                                    want_collapse = Some(false);
                                } else {
                                    if running {
                                        self.live_size_springs = true;
                                    }
                                    if let Some(v) = scene.get(node.id, prop).and_then(sanitize) {
                                        self.live_size_patches.push(
                                            crate::runtime::commit::live_size::LiveSizePatch {
                                                id: node.id,
                                                is_height,
                                                value: v,
                                            },
                                        );
                                    }
                                    if bound.is_auto_size() {
                                        want_collapse = Some(true);
                                    }
                                }
                            }
                        }
                    }
                    Property::Rect => {
                        let frame_of = |b| {
                            let [x, y, w, h] = <[f32; 4]>::decode(b);
                            MRect::new(x, y, w.max(0.0), h.max(0.0))
                        };
                        match (op, enter) {
                            (LatchOp::Snap(b) | LatchOp::Pulse { rest: b, .. }, _) | (LatchOp::Set(b) | LatchOp::Moving { to: b, .. }, None) => {
                                scene.land_frame(node.id, frame_of(b));
                            }
                            (LatchOp::Set(b) | LatchOp::Moving { to: b, .. }, Some(spring)) => {
                                let lead = delay_lead * f64::from(scene.store().node_time_scale(node.id));
                                scene.set_frame(node.id, frame_of(b), LayoutAnim::new(anchor_delay(spring, lead)));
                            }
                        }
                    }
                }
            }
            if let Some(c) = want_collapse {
                node.set_collapsing(c);
            }
        }
        if text_changed {
            self.live_text_gen = self.live_text_gen.wrapping_add(1);
        }
        if paint_text_changed {
            self.live_paint_text_gen = self.live_paint_text_gen.wrapping_add(1);
        }
        if inline_placed {
            self.live_layout_gen = self.live_layout_gen.wrapping_add(1);
        }
        let no_reflow_or_size =
            self.live_text_reflows.is_empty() && self.live_size_patches.is_empty();
        self.last_latch_mutated = mutated || !self.live_text_reflows.is_empty();
        self.last_latch_only_direct_fills = only_direct_fills
            && !active
            && !paint_text_changed
            && !inline_placed
            && no_reflow_or_size
            && !self.last_latch_direct_fills.is_empty();
        if !self.last_latch_only_direct_fills {
            self.last_latch_direct_fills.clear();
        }
        self.last_latch_only_quiet_tracks = only_quiet_tracks
            && (active || mutated)
            && !paint_text_changed
            && !inline_placed
            && no_reflow_or_size;
        if !self.last_latch_only_quiet_tracks {
            self.last_latch_quiet_tracks.clear();
        }
        self.live.latch_end(active)
    }
}

/// Unwrapped `(width_bits, height_bits, baseline_bits)` for comparing single-line `live_text_reflow`
/// updates so same-box ticks stay on the zero-layout fast path.
#[inline]
fn single_line_metrics(
    layout: Option<&TextLayout>,
    spec: &TextSpec,
    scale: f32,
) -> Option<(u32, u32, Option<u32>)> {
    let TextLayout::Single(l) = layout? else { return None };
    let w = crate::runtime::commit::text_layout::text_width(l.full_width()) / scale;
    let h = crate::runtime::commit::text_layout::clamped_height(l, spec, scale) / scale;
    let b = l.get(0).map(|line| line.metrics().baseline / scale).filter(|b| b.is_finite());
    Some((w.to_bits(), h.to_bits(), b.map(f32::to_bits)))
}

/// True when `nodes[i]` has definite pixel width and height and sits outside baseline alignment,
/// so changing its text cannot alter Taffy geometry or sibling positions.
#[inline]
fn fixed_taffy_box(taffy: &LayoutEngine, nodes: &[Node], i: usize) -> bool {
    let Some(node) = nodes.get(i) else { return false };
    let Some(st) = taffy.mounted_style(node.id.0, node.taffy) else { return false };
    let sz = st.size();
    crate::runtime::commit::live_size::is_fixed_length(sz.width)
        && crate::runtime::commit::live_size::is_fixed_length(sz.height)
        && st.aspect_ratio().is_none()
        && crate::runtime::commit::live_size::outside_baseline_alignment(taffy, nodes, i, st, false)
}
