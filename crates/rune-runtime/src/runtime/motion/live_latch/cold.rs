//! Outlined cold branches for [`timer_wake::FrameState::latch_live`].
//!
//! Keeps retired-exiting node text updates, placeholder capture, reflow fallback checks,
//! accessibility range-value updates, and non-quiet/animated property startup out of line
//! so the hot per-live-node loop stays compact on 120 Hz frames.

use super::*;

pub(super) struct RetiredTextEnv<'a> {
    pub(super) tables: &'a types::NodeTables, pub(super) geom: types::NodeGeom<'a>,
    pub(super) frozen: &'a crate::runtime::selectable::freeze::FrozenMap,
    pub(super) scene: &'a Scene, pub(super) scale: f32,
}

#[derive(Clone, Copy)]
pub(super) struct PlainReflowArgs {
    pub(super) old_metrics: Option<(u32, u32, Option<u32>)>,
    pub(super) scale: f32, pub(super) instant: bool, pub(super) attached: bool,
}

pub(super) struct BoundTarget<'a> {
    pub(super) id: NodeId, pub(super) vis: &'a mut Visual, pub(super) text: &'a mut Option<types::NodeText>,
    pub(super) a11y: &'a mut crate::el::A11y, pub(super) size: (f32, f32),
    pub(super) text_changed: &'a mut bool, pub(super) a11y_active: bool,
}

#[derive(Clone, Copy)]
pub(super) struct BoundAnim {
    pub(super) enter: Option<rune_motion::Anim>,
    pub(super) leave: Option<rune_motion::Anim>,
    pub(super) delay_lead: f64,
}

enum DecodedOp<T> { Snap(T), Set(T), Moving { to: T, velocity: u128 }, Pulse { active: T, rest: T, hold: f64 } }

#[inline] fn f32_unit(b: u128) -> f32 { f32::decode(b).clamp(0.0, 1.0) }
#[inline] fn f32_nonneg(b: u128) -> f32 { f32::decode(b).max(0.0) }
#[inline] fn f32_finite(b: u128) -> f32 { let v = f32::decode(b); if v.is_finite() { v } else { 0.0 } }
#[inline] fn vec2_decode(b: u128) -> rune_motion::Vec2 { let [x, y] = <[f32; 2]>::decode(b); rune_motion::Vec2::new(x, y) }
#[inline] fn corners_decode(b: u128) -> rune_motion::Corners { rune_motion::Corners(<[f32; 4]>::decode(b)) }
#[inline] fn cutout_decode(b: u128) -> rune_motion::Corners { rune_motion::Corners(crate::runtime::motion::props::sanitize_cutout(<[f32; 4]>::decode(b))) }
#[inline] fn f32_lower(cur: Option<f32>, to: f32) -> bool { cur.is_some_and(|c| to < c) }
#[inline] fn no_leave<T>(_: Option<T>, _: T) -> bool { false }

#[inline]
pub(super) fn op_rest_bits(op: LatchOp) -> u128 {
    match op { LatchOp::Snap(b) | LatchOp::Set(b) | LatchOp::Moving { to: b, .. } | LatchOp::Pulse { rest: b, .. } => b }
}

#[inline]
fn anchor_delay(a: rune_motion::Anim, lead: f64) -> rune_motion::Anim {
    if a.delay > 0.0 && lead > 0.0 { rune_motion::Anim { delay: a.delay + lead as f32, ..a } } else { a }
}

#[inline]
fn decode_op<T>(op: LatchOp, decode: impl Fn(u128) -> T) -> DecodedOp<T> {
    match op {
        LatchOp::Snap(b) => DecodedOp::Snap(decode(b)),
        LatchOp::Set(b) => DecodedOp::Set(decode(b)),
        LatchOp::Moving { to, velocity } => DecodedOp::Moving { to: decode(to), velocity },
        LatchOp::Pulse { active, rest, hold } => DecodedOp::Pulse { active: decode(active), rest: decode(rest), hold },
    }
}

#[cold] #[inline(never)]
fn apply_op<T: rune_motion::Animatable + Copy>(
    scene: &mut Scene, id: NodeId, p: Prop<T>, anim: BoundAnim, op: DecodedOp<T>, choose_leave: fn(Option<T>, T) -> bool,
) {
    let lead = anim.delay_lead * f64::from(scene.store().node_time_scale(id));
    match op {
        DecodedOp::Snap(v) => scene_access::snap_mounted(scene, id, p, v),
        DecodedOp::Set(v) => {
            let chosen = if choose_leave(scene.get(id, p), v) { anim.leave.or(anim.enter) } else { anim.enter };
            match chosen { Some(a) => scene_access::animate_mounted(scene, id, p, v, anchor_delay(a, lead)), None => scene_access::set_mounted(scene, id, p, v) }
        }
        DecodedOp::Moving { to, velocity } => {
            // The velocity's lanes as published, unclamped.
            let vel = T::read_lanes(&[0, 1, 2, 3].map(|l| f32::decode(velocity >> (32 * l))));
            let chosen = if choose_leave(scene.get(id, p), to) { anim.leave.or(anim.enter) } else { anim.enter };
            match chosen { Some(a) => scene.animate_with_velocity(id, p, to, vel, anchor_delay(a, lead)), None => scene_access::set_mounted(scene, id, p, to) }
        }
        DecodedOp::Pulse { active, rest, hold } => {
            let Some(enter_s) = anim.enter else { scene_access::set_mounted(scene, id, p, rest); return; };
            let tail = rune_motion::Anim { delay: (hold as f32).max(1e-4), ..anim.leave.unwrap_or(enter_s) };
            scene.pulse(id, p, active, anchor_delay(enter_s, lead), rest, anchor_delay(tail, lead));
        }
    }
}

#[inline]
pub(super) fn apply_color_op(scene: &mut Scene, id: NodeId, p: Prop<Color>, anim: BoundAnim, op: LatchOp) {
    apply_op(scene, id, p, anim, decode_op(op, Color::decode), no_leave);
}

#[inline]
pub(super) fn apply_size_op(scene: &mut Scene, id: NodeId, p: Prop<f32>, anim: BoundAnim, op: LatchOp, fallback: f32) {
    apply_op(scene, id, p, anim, decode_op(op, |b| sanitize_live_size(f32::decode(b)).unwrap_or(fallback)), f32_lower);
}

/// Returns `(can_reflow, is_fixed_box)` for `nodes[i]` on a dirty `live_reflow` text node.
#[cold] #[inline(never)]
pub(super) fn check_live_reflow(
    taffy: &LayoutEngine, nodes: &[Node], alive: &[u64], i: usize, scene: &Scene, exiting_any: bool,
) -> (bool, bool) {
    let id = nodes[i].id;
    let can = (nodes[i].is_implicit_static() || scene.contains(id))
        && !(exiting_any && scene_access::is_exiting_phase_at(scene, i, id))
        && taffy.mounted_node_index(id.0) == Some(i);
    if !can { return (false, false); }
    let fixed = taffy.mounted_style(id.0, nodes[i].taffy).is_some_and(|st| {
        let sz = st.size();
        crate::runtime::commit::live_size::is_fixed_length(sz.width)
            && crate::runtime::commit::live_size::is_fixed_length(sz.height)
            && st.aspect_ratio().is_none()
            && crate::runtime::commit::live_size::outside_baseline_alignment(taffy, nodes, alive, i, st, false)
    });
    (true, fixed)
}

#[cold] #[inline(never)]
pub(super) fn save_live_placeholder(tn: &types::NodeText, elided_none: bool, scale: f32, rare: &mut types::NodeRare) {
    let spec: &TextSpec = &tn.spec;
    let (single_line_size, single_line_baseline) = (!spec.wrap && elided_none)
        .then(|| {
            let TextLayout::Single(l) = tn.layout.as_ref()? else { return None };
            let sz = (scale.to_bits(), tn.epoch, crate::runtime::commit::text_layout::text_width(l.full_width()) / scale, crate::runtime::commit::text_layout::clamped_height(l, spec, scale) / scale);
            Some((Some(sz), l.get(0).map(|line| line.metrics().baseline / scale).filter(|b| b.is_finite())))
        })
        .flatten()
        .unwrap_or((None, None));
    rare.live_placeholder = Some(Box::new(crate::runtime::types::LivePlaceholder {
        content: spec.content.as_str().to_owned(), shape: spec.shape(),
        inline_boxes: spec.cold.inline_boxes.clone(), single_line_size, single_line_baseline,
    }));
}

#[cold] #[inline(never)]
pub(super) fn finish_plain_reflow(
    reflows: &mut Vec<LiveTextReflow>, id: NodeId, tn: &types::NodeText, scene: &Scene, args: PlainReflowArgs,
) {
    let new_metrics = single_line_metrics(tn.layout.as_ref(), &tn.spec, args.scale);
    if args.old_metrics.is_none() || args.old_metrics != new_metrics {
        push_live_reflow(reflows, id, args.instant, false);
    } else if args.instant && args.attached && scene.store().running() {
        push_live_reflow(reflows, id, true, true);
    }
}

/// Updates live text on a retired exiting node (`!is_present`) without touching `taffy`.
#[cold] #[inline(never)]
pub(super) fn latch_retired_text(node: &mut Node, env: RetiredTextEnv<'_>, text: &mut TextSystem) -> (bool, bool) {
    if crate::runtime::selectable::freeze::suppress_frozen_live_node(env.frozen, node) { return (false, false); }
    let Some(ex) = node.cold.extra_mut() else { return (false, false) };
    let Some(tn) = ex.text.as_mut() else { return (false, false) };
    let Some(live) = tn.spec.cold.live.clone() else { return (false, false) };
    let nc = &mut *ex.cold;
    let rare = &mut *nc.rare;
    let Some((live_text, _)) = live.read_mode(&mut rare.live_text_seen) else { return (false, false) };
    if tn.spec.source_text() == &*live_text { return (false, false); }
    if !tn.spec.cold.live_reflow && rare.live_placeholder.is_none() {
        save_live_placeholder(tn, nc.elided.is_none(), env.scale, rare);
    }
    let spec = &mut tn.spec;
    spec.replace_content(crate::el::TextStr::from(&*live_text));
    spec.remap_inline_boxes_for_live();
    spec.apply_case();
    let in_place = if is_plain_single(spec) { layout_plain_single(tn, rare, text, env.scale); false } else { rare.tabular_layout = None; true };
    node.epoch = crate::runtime::paint::state::next_epoch();
    let a11y_changed = !node.is_secure() && (node.is_implicit_static() || env.scene.contains(node.id));
    if in_place { lay_out_text_in_place(text, node, env.tables, env.geom, env.scale); }
    (true, a11y_changed)
}

impl timer_wake::FrameState {
    #[cold] #[inline(never)]
    pub(super) fn apply_bound_cold(
        &mut self, bound: &Bound, op: LatchOp, target: BoundTarget<'_>, scene: &mut Scene, delay_lead: f64,
    ) -> Option<bool> {
        let anim = BoundAnim { enter: bound.enter, leave: bound.leave, delay_lead };
        match bound.property {
            Property::Opacity | Property::Blur | Property::Scale | Property::WidthFrac | Property::HeightFrac
            | Property::Rotation | Property::RotateY | Property::RotateX | Property::IconProgress
            | Property::ConicAngle | Property::DashPhase => {
                let (p, dec, leave): (Prop<f32>, fn(u128) -> f32, fn(Option<f32>, f32) -> bool) = match bound.property {
                    Property::Opacity => (prop::OPACITY, f32_unit, f32_lower),
                    Property::Blur => (prop::BLUR, f32_nonneg, f32_lower),
                    Property::Scale => (prop::SCALE, f32_nonneg, f32_lower),
                    Property::WidthFrac => (P_W_FRAC, f32_nonneg, f32_lower),
                    Property::HeightFrac => (P_H_FRAC, f32_nonneg, f32_lower),
                    Property::Rotation => (prop::ROTATION, f32::decode, no_leave),
                    Property::RotateY => (P_ROTATE_Y, f32_finite, no_leave),
                    Property::RotateX => (P_ROTATE_X, f32_finite, no_leave),
                    Property::IconProgress => (P_ICON_PROGRESS, f32_unit, f32_lower),
                    Property::ConicAngle => (P_CONIC_ANGLE, f32_finite, no_leave),
                    _ => (P_DASH_PHASE, f32_finite, no_leave),
                };
                apply_op(scene, target.id, p, anim, decode_op(op, dec), leave);
            }
            Property::MotionBlur | Property::Offset | Property::Trim => {
                let p = match bound.property { Property::MotionBlur => P_MOTION_BLUR, Property::Offset => prop::OFFSET, _ => P_TRIM };
                apply_op(scene, target.id, p, anim, decode_op(op, vec2_decode), no_leave);
            }
            Property::MotionBlurAffine => apply_op(scene, target.id, P_MOTION_BLUR_AFFINE, anim, decode_op(op, corners_decode), no_leave),
            Property::EffectData(lane) => apply_op(scene, target.id, P_EFFECT_DATA[usize::from(lane & 3)], anim, decode_op(op, f32_finite), f32_lower),
            Property::CutoutCircle(slot) => apply_op(scene, target.id, crate::runtime::motion::props::p_cutout_circle(slot), anim, decode_op(op, cutout_decode), no_leave),
            Property::ShaderF32(off) => apply_op(scene, target.id, crate::runtime::motion::props::p_shader_f32(off), anim, decode_op(op, f32_finite), f32_lower),
            Property::ShaderVec2(off) => apply_op(scene, target.id, crate::runtime::motion::props::p_shader_vec2(off), anim, decode_op(op, vec2_decode), no_leave),
            Property::ShaderVec4(off) => apply_op(scene, target.id, crate::runtime::motion::props::p_shader_vec4(off), anim, decode_op(op, corners_decode), no_leave),
            Property::ShaderColor(off) => apply_color_op(scene, target.id, crate::runtime::motion::props::p_shader_color(off), anim, op),
            Property::Fill | Property::TextColor | Property::Border | Property::Shadow | Property::GradientTop | Property::GradientBottom => {
                apply_color_bound(bound.property, target, scene, anim, op);
            }
            Property::RangeValue => {
                // Assistive technology hears where a smoothed value lands, not each spring step.
                let v = f64::from(f32::decode(op_rest_bits(op)));
                if target.a11y.more.as_ref().is_some_and(|m| m.range.is_some_and(|r| r.value != v))
                    && let Some(r) = target.a11y.more.as_deref_mut().and_then(|m| m.range.as_mut())
                {
                    let old_v = r.value;
                    r.value = v;
                    let in_scene = scene.contains(target.id);
                    *target.text_changed |= in_scene;
                    self.live.record_range_change(target.id, old_v, v, in_scene, target.a11y_active);
                }
            }
            Property::Width | Property::Height => {
                return apply_size_bound(&mut self.live_size_patches, &mut self.live_size_springs, bound, target.id, target.size, scene, (anim, op));
            }
            Property::Rect => {
                let frame_of = |b| { let [x, y, w, h] = <[f32; 4]>::decode(b); MRect::new(x, y, w.max(0.0), h.max(0.0)) };
                match (op, anim.enter) {
                    (LatchOp::Snap(b) | LatchOp::Pulse { rest: b, .. }, _) | (LatchOp::Set(b) | LatchOp::Moving { to: b, .. }, None) => {
                        scene.land_frame(target.id, frame_of(b));
                    }
                    (LatchOp::Set(b) | LatchOp::Moving { to: b, .. }, Some(spring)) => {
                        let lead = delay_lead * f64::from(scene.store().node_time_scale(target.id));
                        scene.set_frame(target.id, frame_of(b), LayoutAnim::new(anchor_delay(spring, lead)));
                    }
                }
            }
        }
        None
    }
}
