//! Crate-internal scene-graph extensions for exact Lottie rendering (3D orthographic transforms,
//! skew-axis `sa`, auto-orient `ao`, time remapping `tm`, precomp bounds clipping, full mask
//! stacks, rendered-layer alpha track mattes, layer effects, embedded images, animated polystars,
//! gradient strokes, animated dashes, and fill/sequential trim paths).

#![cfg_attr(not(feature = "json"), allow(dead_code))]

use std::f32::consts::FRAC_PI_2;
use std::sync::Arc;

use rune_core::BlendMode;
use rune_core::color::Color;
use rune_shape::{FillRule, LineCap, LineJoin, Path, StrokeStyle};

use crate::item::clamp_alpha;
use crate::sink::{ResolvedPaint, VectorSink};
use crate::style::max_dur;
use crate::track::eval::SpatialTrack;
use crate::track::{Track, TrackActivity};
use crate::transform::Affine2;

use super::{ALPHA_EPS, MAX_GROUP_DEPTH, VectorGroup, VectorNode};

/// Column-major 4×4 matrix (top 3 rows + implicit `[0, 0, 0, 1]`) for orthographic 3D Lottie
/// transform chains (`ddd: 1`), matching lottie-web's `Matrix` (x right, y down, z toward viewer).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Mat4(pub(crate) [f64; 16]);

impl Mat4 {
    pub(crate) const IDENTITY: Self = Self([
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, 0.0, 1.0,
    ]);

    /// `self * rhs` (applies `rhs` first, then `self`).
    pub(crate) fn mul(self, rhs: Self) -> Self {
        let (a, b) = (&self.0, &rhs.0);
        let mut out = [0.0f64; 16];
        for col in 0..4 {
            for row in 0..4 {
                out[col * 4 + row] = a[row] * b[col * 4]
                    + a[4 + row] * b[col * 4 + 1]
                    + a[8 + row] * b[col * 4 + 2]
                    + a[12 + row] * b[col * 4 + 3];
            }
        }
        Self(out)
    }

    pub(crate) fn translate(tx: f64, ty: f64, tz: f64) -> Self {
        let mut m = Self::IDENTITY;
        m.0[12] = tx;
        m.0[13] = ty;
        m.0[14] = tz;
        m
    }

    pub(crate) fn scale(sx: f64, sy: f64, sz: f64) -> Self {
        let mut m = Self::IDENTITY;
        m.0[0] = sx;
        m.0[5] = sy;
        m.0[10] = sz;
        m
    }

    pub(crate) fn rotate_z(rad: f64) -> Self {
        let (s, c) = rad.sin_cos();
        let mut m = Self::IDENTITY;
        m.0[0] = c;
        m.0[1] = s;
        m.0[4] = -s;
        m.0[5] = c;
        m
    }

    pub(crate) fn rotate_x(rad: f64) -> Self {
        let (s, c) = rad.sin_cos();
        let mut m = Self::IDENTITY;
        m.0[5] = c;
        m.0[6] = s;
        m.0[9] = -s;
        m.0[10] = c;
        m
    }

    pub(crate) fn rotate_y(rad: f64) -> Self {
        let (s, c) = rad.sin_cos();
        let mut m = Self::IDENTITY;
        m.0[0] = c;
        m.0[2] = -s;
        m.0[8] = s;
        m.0[10] = c;
        m
    }

    pub(crate) fn from_affine2(a: Affine2) -> Self {
        let [m0, m1, m2, m3, tx, ty] = a.0.map(f64::from);
        let mut m = Self::IDENTITY;
        m.0[0] = m0;
        m.0[1] = m1;
        m.0[4] = m2;
        m.0[5] = m3;
        m.0[12] = tx;
        m.0[13] = ty;
        m
    }

    /// Orthographic projection dropping `z`, matching lottie-web's SVG `to2dCSS`.
    pub(crate) fn to_affine2(self) -> Affine2 {
        Affine2([
            self.0[0] as f32,
            self.0[1] as f32,
            self.0[4] as f32,
            self.0[5] as f32,
            self.0[12] as f32,
            self.0[13] as f32,
        ])
    }
}

/// Exact lottie-web `skewFromAxis(-skew, skew_axis)`: rotate CW by `sa`, skew X by `-sk`,
/// rotate CW by `-sa`.
#[inline]
pub(crate) fn skew_from_axis(skew_rad: f32, axis_rad: f32) -> Affine2 {
    if !skew_rad.is_finite() || skew_rad.abs() <= 1e-6 {
        return Affine2::IDENTITY;
    }
    if !axis_rad.is_finite() || axis_rad.abs() <= 1e-6 {
        return Affine2::skew(-skew_rad, 0.0);
    }
    Affine2::rotate(-axis_rad)
        .concat(Affine2::skew(-skew_rad, 0.0))
        .concat(Affine2::rotate(axis_rad))
}

/// Exact per-channel Lottie 2D/3D transform evaluated at sample time `t`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LottieTransform {
    pub(crate) anchor: Track<[f32; 2]>,
    pub(crate) anchor_z: Track<f32>,
    pub(crate) position: Track<[f32; 2]>,
    pub(crate) position_z: Track<f32>,
    pub(crate) position_spatial: Option<Arc<SpatialTrack>>,
    pub(crate) scale: Track<[f32; 2]>,
    pub(crate) scale_z: Track<f32>,
    pub(crate) rx: Track<f32>,
    pub(crate) ry: Track<f32>,
    pub(crate) rz: Track<f32>,
    pub(crate) or_x: Track<f32>,
    pub(crate) or_y: Track<f32>,
    pub(crate) or_z: Track<f32>,
    pub(crate) skew: Track<f32>,
    pub(crate) skew_axis: Track<f32>,
    pub(crate) is_3d: bool,
    pub(crate) auto_orient: bool,
}

impl LottieTransform {
    pub(crate) fn auto_orient_angle(&self, t: f64) -> f32 {
        if !self.auto_orient {
            return 0.0;
        }
        if let Some(sp) = &self.position_spatial {
            return sp.tangent_angle(t);
        }
        if self.position.is_constant() {
            return 0.0;
        }
        let dur = self.position.duration() as f64;
        if dur <= 1e-9 {
            return 0.0;
        }
        let dt = (dur * 1e-4).clamp(1e-5, 1e-3);
        let tc = t.clamp(0.0, dur);
        let (t0, t1) = if tc + dt <= dur { (tc, tc + dt) } else { ((dur - dt).max(0.0), dur) };
        let p0 = self.position.sample(t0);
        let p1 = self.position.sample(t1);
        let (dx, dy) = (p1[0] - p0[0], p1[1] - p0[1]);
        if dx.hypot(dy) > 1e-6 { dy.atan2(dx) } else { 0.0 }
    }

    pub(crate) fn sample_mat4(&self, t: f64) -> Mat4 {
        let a = self.anchor.sample(t);
        let az = self.anchor_z.sample(t);
        let (px, py, pz) = if let Some(sp) = &self.position_spatial {
            let p = sp.sample_3d(t);
            (p[0], p[1], p[2])
        } else {
            let p = self.position.sample(t);
            (p[0], p[1], self.position_z.sample(t))
        };
        let s = self.scale.sample(t);
        let sz = self.scale_z.sample(t);
        let sk = self.skew.sample(t);
        let sa = self.skew_axis.sample(t);
        let ao = self.auto_orient_angle(t);

        let mut m = Mat4::translate(-a[0] as f64, -a[1] as f64, az as f64);
        m = Mat4::scale(s[0] as f64, s[1] as f64, sz as f64).mul(m);
        if sk.abs() > 1e-6 {
            m = Mat4::from_affine2(skew_from_axis(sk, sa)).mul(m);
        }
        let rz = self.rz.sample(t) + ao;
        if self.is_3d {
            let ry = self.ry.sample(t);
            let rx = self.rx.sample(t);
            let ox = self.or_x.sample(t);
            let oy = self.or_y.sample(t);
            let oz = self.or_z.sample(t);
            m = Mat4::rotate_z(rz as f64).mul(m);
            m = Mat4::rotate_y(ry as f64).mul(m);
            m = Mat4::rotate_x(rx as f64).mul(m);
            m = Mat4::rotate_z(oz as f64).mul(m);
            m = Mat4::rotate_y(oy as f64).mul(m);
            m = Mat4::rotate_x(ox as f64).mul(m);
        } else if rz != 0.0 {
            m = Mat4::rotate_z(rz as f64).mul(m);
        }
        Mat4::translate(px as f64, py as f64, -pz as f64).mul(m)
    }

    pub(crate) fn sample_affine(&self, t: f64) -> Affine2 {
        if self.is_3d {
            return self.sample_mat4(t).to_affine2();
        }
        let a = self.anchor.sample(t);
        let p = self.position.sample(t);
        let s = self.scale.sample(t);
        let sk = self.skew.sample(t);
        let sa = self.skew_axis.sample(t);
        let r = self.rz.sample(t) + self.auto_orient_angle(t);
        Affine2::translate(p[0], p[1])
            .concat(Affine2::rotate(r))
            .concat(skew_from_axis(sk, sa))
            .concat(Affine2::scale(s[0], s[1]))
            .concat(Affine2::translate(-a[0], -a[1]))
    }

    pub(crate) fn duration(&self) -> f32 {
        [
            self.anchor.duration(),
            self.anchor_z.duration(),
            self.position.duration(),
            self.position_z.duration(),
            self.scale.duration(),
            self.scale_z.duration(),
            self.rx.duration(),
            self.ry.duration(),
            self.rz.duration(),
            self.or_x.duration(),
            self.or_y.duration(),
            self.or_z.duration(),
            self.skew.duration(),
            self.skew_axis.duration(),
        ]
        .into_iter()
        .fold(0.0, max_dur)
    }

    pub(crate) fn is_constant(&self) -> bool {
        self.anchor.is_constant()
            && self.anchor_z.is_constant()
            && self.position.is_constant()
            && self.position_z.is_constant()
            && self.scale.is_constant()
            && self.scale_z.is_constant()
            && self.rx.is_constant()
            && self.ry.is_constant()
            && self.rz.is_constant()
            && self.or_x.is_constant()
            && self.or_y.is_constant()
            && self.or_z.is_constant()
            && self.skew.is_constant()
            && self.skew_axis.is_constant()
    }

    pub(crate) fn activity_at(&self, t: f64, forward: bool) -> TrackActivity {
        let mut act = self.anchor.activity_at(t, forward);
        for other in [
            self.anchor_z.activity_at(t, forward),
            self.position.activity_at(t, forward),
            self.position_z.activity_at(t, forward),
            self.scale.activity_at(t, forward),
            self.scale_z.activity_at(t, forward),
            self.rx.activity_at(t, forward),
            self.ry.activity_at(t, forward),
            self.rz.activity_at(t, forward),
            self.or_x.activity_at(t, forward),
            self.or_y.activity_at(t, forward),
            self.or_z.activity_at(t, forward),
            self.skew.activity_at(t, forward),
            self.skew_axis.activity_at(t, forward),
        ] {
            act = act.merge(other, forward);
            if act == TrackActivity::Changing {
                return act;
            }
        }
        act
    }
}

/// Ordered chain of local -> parent -> ... -> root [`LottieTransform`]s composed in 3D before
/// dropping `z` when any link is 3D.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TransformChain(pub(crate) Vec<Arc<LottieTransform>>);

impl TransformChain {
    pub(crate) fn sample_affine(&self, t: f64) -> Affine2 {
        if self.0.len() == 1 {
            return self.0[0].sample_affine(t);
        }
        if self.0.iter().any(|x| x.is_3d) {
            let mut m = Mat4::IDENTITY;
            for link in &self.0 {
                m = link.sample_mat4(t).mul(m);
            }
            m.to_affine2()
        } else {
            let mut m = Affine2::IDENTITY;
            for link in &self.0 {
                m = link.sample_affine(t).concat(m);
            }
            m
        }
    }

    pub(crate) fn duration(&self) -> f32 {
        self.0.iter().map(|x| x.duration()).fold(0.0, max_dur)
    }

    pub(crate) fn is_constant(&self) -> bool {
        self.0.iter().all(|x| x.is_constant())
    }

    pub(crate) fn activity_at(&self, t: f64, forward: bool) -> TrackActivity {
        let mut act = TrackActivity::Static;
        for x in &self.0 {
            act = act.merge(x.activity_at(t, forward), forward);
            if act == TrackActivity::Changing {
                return act;
            }
        }
        act
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MaskMode {
    Add,
    Subtract,
    Intersect,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MaskItem {
    pub(crate) mode: MaskMode,
    pub(crate) inverted: bool,
    pub(crate) path: Track<Path>,
    pub(crate) opacity: Track<f32>,
    pub(crate) expansion: Track<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LayerEffect {
    Fill {
        color: Track<Color>,
        opacity: Track<f32>,
    },
    Blur {
        sigma: Track<f32>,
    },
    DropShadow {
        color: Track<Color>,
        opacity: Track<f32>,
        direction: Track<f32>,
        distance: Track<f32>,
        softness: Track<f32>,
        shadow_only: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LayerMatte {
    pub(crate) inverted: bool,
    /// `None` represents an empty/missing matte source (hides content when `!inverted`).
    pub(crate) layer: Option<Arc<VectorGroup>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct GroupExt {
    pub(crate) xform: Option<TransformChain>,
    pub(crate) time_remap: Option<Track<f32>>,
    pub(crate) clip_rect: Option<[f32; 4]>,
    pub(crate) masks: Vec<MaskItem>,
    pub(crate) effects: Vec<LayerEffect>,
    pub(crate) mattes: Vec<LayerMatte>,
}

impl GroupExt {
    pub(crate) fn summary(&self, depth: usize, mut d: f32, mut constant: bool) -> (f32, bool) {
        if let Some(x) = &self.xform {
            d = max_dur(d, x.duration());
            constant = constant && x.is_constant();
        }
        if let Some(tm) = &self.time_remap {
            d = max_dur(d, tm.duration());
            constant = constant && tm.is_constant();
        }
        for m in &self.masks {
            d = max_dur(d, max_dur(m.path.duration(), max_dur(m.opacity.duration(), m.expansion.duration())));
            constant = constant && m.path.is_constant() && m.opacity.is_constant() && m.expansion.is_constant();
        }
        for ef in &self.effects {
            match ef {
                LayerEffect::Fill { color, opacity } => {
                    d = max_dur(d, max_dur(color.duration(), opacity.duration()));
                    constant = constant && color.is_constant() && opacity.is_constant();
                }
                LayerEffect::Blur { sigma } => {
                    d = max_dur(d, sigma.duration());
                    constant = constant && sigma.is_constant();
                }
                LayerEffect::DropShadow { color, opacity, direction, distance, softness, .. } => {
                    d = [d, color.duration(), opacity.duration(), direction.duration(), distance.duration(), softness.duration()]
                        .into_iter()
                        .fold(0.0, max_dur);
                    constant = constant
                        && color.is_constant()
                        && opacity.is_constant()
                        && direction.is_constant()
                        && distance.is_constant()
                        && softness.is_constant();
                }
            }
        }
        for mt in &self.mattes {
            if let Some(layer) = &mt.layer {
                let (md, mc) = layer.summary(depth + 1, constant);
                d = max_dur(d, md);
                constant = mc;
            }
        }
        (d, constant)
    }

    pub(crate) fn activity_at(&self, t: f64, forward: bool, depth: usize, mut act: TrackActivity) -> TrackActivity {
        if let Some(x) = &self.xform {
            act = act.merge(x.activity_at(t, forward), forward);
        }
        if let Some(tm) = &self.time_remap {
            act = act.merge(tm.activity_at(t, forward), forward);
        }
        for m in &self.masks {
            act = act
                .merge(m.path.activity_at(t, forward), forward)
                .merge(m.opacity.activity_at(t, forward), forward)
                .merge(m.expansion.activity_at(t, forward), forward);
            if act == TrackActivity::Changing {
                return act;
            }
        }
        for ef in &self.effects {
            match ef {
                LayerEffect::Fill { color, opacity } => {
                    act = act.merge(color.activity_at(t, forward), forward).merge(opacity.activity_at(t, forward), forward);
                }
                LayerEffect::Blur { sigma } => {
                    act = act.merge(sigma.activity_at(t, forward), forward);
                }
                LayerEffect::DropShadow { color, opacity, direction, distance, softness, .. } => {
                    act = act
                        .merge(color.activity_at(t, forward), forward)
                        .merge(opacity.activity_at(t, forward), forward)
                        .merge(direction.activity_at(t, forward), forward)
                        .merge(distance.activity_at(t, forward), forward)
                        .merge(softness.activity_at(t, forward), forward);
                }
            }
            if act == TrackActivity::Changing {
                return act;
            }
        }
        for mt in &self.mattes {
            if let Some(layer) = &mt.layer {
                act = act.merge(layer.activity_at(t, forward, depth + 1), forward);
                if act == TrackActivity::Changing {
                    return act;
                }
            }
        }
        act
    }
}

fn emit_single_mask_shape(
    path: &Path,
    expansion: f32,
    inverted: bool,
    opacity: f32,
    world: Affine2,
    sink: &mut impl VectorSink,
) {
    let has_exp = expansion.is_finite() && expansion.abs() > 1e-3;
    let needs_sub = inverted || (has_exp && (expansion < 0.0 || opacity < 1.0 - ALPHA_EPS));
    if needs_sub {
        sink.begin_layer(opacity, BlendMode::Normal, 0.0, true);
        if inverted {
            sink.fill_layer(Color::WHITE, BlendMode::Normal);
            sink.begin_layer(1.0, BlendMode::DstOut, 0.0, true);
            emit_expanded_mask_fill(path, expansion, 1.0, world, sink);
            sink.end_layer();
        } else {
            emit_expanded_mask_fill(path, expansion, 1.0, world, sink);
        }
        sink.end_layer();
    } else {
        emit_expanded_mask_fill(path, expansion, opacity, world, sink);
    }
}

fn emit_expanded_mask_fill(
    path: &Path,
    expansion: f32,
    opacity: f32,
    world: Affine2,
    sink: &mut impl VectorSink,
) {
    sink.fill_path(path, FillRule::NonZero, true, ResolvedPaint::Solid(Color::WHITE), world, opacity);
    if expansion.is_finite() && expansion > 1e-3 {
        let style = StrokeStyle::new().with_cap(LineCap::Round).with_join(LineJoin::Round);
        sink.stroke_path_styled(path, expansion * 2.0, &style, Color::WHITE, true, world, opacity);
    } else if expansion.is_finite() && expansion < -1e-3 {
        let style = StrokeStyle::new().with_cap(LineCap::Round).with_join(LineJoin::Round);
        sink.begin_layer(1.0, BlendMode::DstOut, 0.0, false);
        sink.stroke_path_styled(path, (-expansion) * 2.0, &style, Color::WHITE, true, world, 1.0);
        sink.end_layer();
    }
}

fn emit_mask_stack(masks: &[MaskItem], t: f64, world: Affine2, sink: &mut impl VectorSink) {
    if masks.is_empty() {
        return;
    }
    sink.begin_layer(1.0, BlendMode::DstIn, 0.0, true);
    for (idx, m) in masks.iter().enumerate() {
        let op = clamp_alpha(m.opacity.sample(t));
        let exp = m.expansion.sample(t);
        let path = m.path.sample(t);
        match m.mode {
            MaskMode::Add => {
                if op > ALPHA_EPS {
                    emit_single_mask_shape(&path, exp, m.inverted, op, world, sink);
                }
            }
            MaskMode::Subtract => {
                if idx == 0 {
                    sink.fill_layer(Color::WHITE, BlendMode::Normal);
                }
                if op > ALPHA_EPS {
                    sink.begin_layer(1.0, BlendMode::DstOut, 0.0, m.inverted || exp < -1e-3);
                    emit_single_mask_shape(&path, exp, m.inverted, op, world, sink);
                    sink.end_layer();
                }
            }
            MaskMode::Intersect => {
                if idx == 0 {
                    if op > ALPHA_EPS {
                        emit_single_mask_shape(&path, exp, m.inverted, op, world, sink);
                    }
                } else {
                    sink.begin_layer(1.0, BlendMode::DstIn, 0.0, m.inverted || exp < -1e-3);
                    if op > ALPHA_EPS {
                        emit_single_mask_shape(&path, exp, m.inverted, op, world, sink);
                    }
                    sink.end_layer();
                }
            }
        }
    }
    sink.end_layer();
}

fn eval_children(
    children: &[VectorNode],
    t: f64,
    hold_end: bool,
    world: Affine2,
    opacity: f32,
    depth: usize,
    sink: &mut impl VectorSink,
) {
    for child in children {
        child.evaluate(t, hold_end, world, opacity, depth + 1, sink);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn evaluate_group_with_ext<S: VectorSink>(
    group: &VectorGroup,
    ext: &GroupExt,
    t: f64,
    hold_end: bool,
    parent_xform: Affine2,
    world: Affine2,
    opacity: f32,
    depth: usize,
    sink: &mut S,
) {
    // Fast-reject if any non-inverted matte is statically empty.
    if ext.mattes.iter().any(|m| !m.inverted && m.layer.is_none()) {
        return;
    }
    let (child_t, child_hold) = match &ext.time_remap {
        Some(tm) => {
            let v = tm.sample(t);
            (if v.is_finite() && v > 0.0 { v as f64 } else { 0.0 }, false)
        }
        None => (t, hold_end),
    };

    let mut blur_sigma = 0.0f32;
    let mut has_fill_ef = false;
    let mut has_shadow_ef = false;
    let mut shadow_only = false;
    for ef in &ext.effects {
        match ef {
            LayerEffect::Blur { sigma } => {
                let s = sigma.sample(t);
                if s.is_finite() && s > 0.0 {
                    blur_sigma = blur_sigma.max(s * world.stroke_scale());
                }
            }
            LayerEffect::Fill { .. } => has_fill_ef = true,
            LayerEffect::DropShadow { shadow_only: so, .. } => {
                has_shadow_ef = true;
                shadow_only |= *so;
            }
        }
    }

    let (aa_clip_edges, layer_clip_rect) = match ext.clip_rect {
        Some([rx, ry, rw, rh]) => {
            let [a, b, c, d, _, _] = world.0;
            let is_aa = (b.abs() <= 1e-5 && c.abs() <= 1e-5) || (a.abs() <= 1e-5 && d.abs() <= 1e-5);
            if is_aa {
                let p0 = world.transform_point([rx, ry]);
                let p1 = world.transform_point([rx + rw, ry + rh]);
                (Some([p0[0].min(p1[0]), p0[1].min(p1[1]), p0[0].max(p1[0]), p0[1].max(p1[1])]), None)
            } else {
                (None, Some([rx, ry, rw, rh]))
            }
        }
        None => (None, None),
    };
    let has_masks = !ext.masks.is_empty();
    let has_mattes = !ext.mattes.is_empty();
    let needs_outer = layer_clip_rect.is_some() || has_masks || has_mattes || has_fill_ef || blur_sigma > 0.0;

    let emit_body = |sink: &mut S, xform: Affine2| {
        if let Some(clip) = &group.clip {
            let path = clip.path.sample(t);
            sink.push_clip(&path, clip.rule, xform);
        }
        if let Some(matte) = &group.matte {
            let path = matte.path.sample(t);
            sink.push_matte(matte.mode, &path, matte.rule, xform);
        }
        eval_children(&group.children, child_t, child_hold, xform, opacity, depth, sink);
        if group.matte.is_some() {
            sink.pop_matte();
        }
        if group.clip.is_some() {
            sink.pop_clip();
        }
    };

    if has_shadow_ef {
        for ef in &ext.effects {
            if let LayerEffect::DropShadow { color, opacity: sop, direction, distance, softness, .. } = ef {
                let a = clamp_alpha(sop.sample(t));
                if a <= ALPHA_EPS {
                    continue;
                }
                let dist = distance.sample(t);
                let dir = direction.sample(t) - FRAC_PI_2;
                let (dx, dy) = (dir.cos() * dist, dir.sin() * dist);
                let shifted = world.concat(Affine2::translate(dx, dy));
                let sig = (softness.sample(t).max(0.0) * 0.25 * world.stroke_scale()).max(0.0);
                let mut c = color.sample(t);
                c.a = clamp_alpha(c.a) * a;
                sink.begin_layer(1.0, BlendMode::Normal, sig, true);
                emit_body(sink, shifted);
                sink.fill_layer(c, BlendMode::SrcIn);
                sink.end_layer();
            }
        }
        if shadow_only {
            return;
        }
    }

    if needs_outer {
        sink.begin_layer(1.0, BlendMode::Normal, blur_sigma, true);
    }
    if let Some(edges) = aa_clip_edges {
        sink.push_clip_rect(edges);
    }
    emit_body(sink, world);
    if aa_clip_edges.is_some() {
        sink.pop_clip_rect();
    }

    if let Some(rect) = layer_clip_rect {
        sink.begin_layer(1.0, BlendMode::DstIn, 0.0, false);
        sink.fill_rect(rect, [0.0; 4], true, ResolvedPaint::Solid(Color::WHITE), world, 1.0);
        sink.end_layer();
    }
    if has_fill_ef {
        for ef in &ext.effects {
            if let LayerEffect::Fill { color, opacity: fop } = ef {
                let mut c = color.sample(t);
                c.a = clamp_alpha(c.a) * clamp_alpha(fop.sample(t));
                sink.fill_layer(c, BlendMode::SrcIn);
            }
        }
    }
    if has_masks {
        emit_mask_stack(&ext.masks, t, world, sink);
    }
    if has_mattes && depth + 1 < MAX_GROUP_DEPTH {
        for mt in &ext.mattes {
            let blend = if mt.inverted { BlendMode::DstOut } else { BlendMode::DstIn };
            let Some(layer) = &mt.layer else {
                continue;
            };
            sink.begin_layer(1.0, blend, 0.0, true);
            layer.evaluate(t, hold_end, parent_xform, 1.0, depth + 1, sink);
            sink.end_layer();
        }
    }
    if needs_outer {
        sink.end_layer();
    }
}

#[cfg(feature = "json")]
pub(crate) use super::geom::{
    AnchorTangent, CornerTangentKey, CornerTangents, ImageLeaf, PolyStarSpec, TrimTracks,
    build_polystar_path, round_bezier_corners,
};
pub(crate) use super::geom::{
    ShapeExt, ellipse_path_scaled, needs_exact_miter, orient_lottie_rect_points,
    rounded_rect_points_scaled,
};
