//! Opt-in declarative SVG animation engine (enabled by the `animated` Cargo feature).
//!
//! Supports deterministic, parse-once / sample-many evaluation of:
//! - **SMIL elements:** `<animate>`, `<animateTransform>`, `<animateMotion>` (including local
//!   `<mpath href="#id"/>`, `path`, `values`/`from`/`to`/`by`, `keyPoints`, and
//!   `rotate="auto|auto-reverse|<angle>"`), and `<set>`, with `begin` (clock offsets), `dur`,
//!   `end`, `repeatCount`, `repeatDur`, `fill="remove|freeze"`, `values`/`from`/`to`/`by`,
//!   `keyTimes`, `calcMode` (`discrete`, `linear`, `paced`, `spline`), `keySplines`, and
//!   `additive="replace|sum"`.
//! - **CSS animations:** `@keyframes` (and `@-webkit-keyframes`), `animation` shorthand and
//!   `animation-*` longhands (`name`, `duration`, `timing-function`, `delay`, `iteration-count`,
//!   `direction`, `fill-mode`, `play-state`), plus 2D CSS `transform`, `transform-origin`, and
//!   `transform-box` (`view-box`, `fill-box` on basic shapes and paths).
//! - **Animated properties & attributes:** `opacity`, `fill`, `fill-opacity`, `stroke`,
//!   `stroke-opacity`, `stroke-width`, `stroke-dashoffset`, `stroke-dasharray`,
//!   `stroke-miterlimit`, `color`, `visibility`, `display`, `font-size`, `letter-spacing`,
//!   `transform`, `x`, `y`, `width`, `height`, `rx`, `ry`, `cx`, `cy`, `r`, `x1`, `y1`, `x2`,
//!   `y2`, `d` (smooth when path verb sequences match, discrete otherwise), and `points`.
//!
//! # Security & bounds
//!
//! Strictly declarative: `<script>`, `on*` event attributes, external `href` targets, and
//! interactive/event `begin`/`end` triggers (such as `click`) are never executed. Iteration
//! counts are evaluated in O(1) without looping over `repeatCount`, and track, keyframe, begin
//! offset, and motion-path sample counts are strictly bounded. Static SVGs (no SMIL elements and
//! no `@keyframes` rules) retain zero animation state.
//!
//! # Unsupported features (intentionally out of scope)
//!
//! - `<script>`, DOM mutation, event/accessKey/wallclock/syncbase triggers (e.g. `begin="click"`,
//!   `begin="a.end+1s"`), `restart`, `min`/`max`, and `accumulate="sum"`.
//! - CSS `@property`, custom-property (`var()`) interpolation, `offset-path`, 3D transforms,
//!   CSS `transition*`, and `@media` queries (use [`SampleOptions::reduced_motion`] to render the
//!   static resting frame under reduced motion).
//! - Animating gradient `<stop>` / `<linearGradient>` / `<radialGradient>` attributes, `<filter>`
//!   primitive attributes, `<clipPath>` child geometry, `viewBox`, or animations inside embedded
//!   `data:image/svg+xml` sub-SVGs.
//! - `transform-box: fill-box` on container elements (`<g>`, `<svg>`) falls back to `view-box`.

pub(crate) mod apply;
pub(crate) mod css;
pub(crate) mod smil;
#[cfg(test)]
mod tests;
pub(crate) mod timing;
pub(crate) mod transform;
pub(crate) mod value;

use std::sync::Arc;
use std::time::Duration;

use rune_core::HashMap as FxHashMap;

use crate::blit::pixmap::Pixmap;
use crate::compile::defs::DefsTable;
use crate::compile::resources::OwnedDoc;
use crate::compile::scratch::SvgCompileScratchGuard;
use crate::compile::walk::compile_tree_with_anim;
use crate::compile::{CompiledSvg, RenderOptions};
use crate::css::Stylesheet;
use crate::geom::Transform;
use crate::limits::{CompileBudget, SvgError, SvgOptions};
use crate::xml::{NodeId, XmlDoc};

use timing::{CalcMode, Easing, TimingSpec, compute_timeline};
use value::{AnimTarget, AnimValue, MotionPath, MotionRotate, lerp, lerp_value, ops_to_transform};

/// Maximum declarative animation tracks (SMIL + expanded CSS property tracks) per SVG.
pub const MAX_ANIM_TRACKS: usize = 1_024;
/// Maximum keyframes/stops per single animation track or `@keyframes` rule.
pub const MAX_ANIM_KEYFRAMES: usize = 256;
/// Maximum cumulative keyframes across all tracks in one SVG.
pub const MAX_ANIM_TOTAL_KEYFRAMES: usize = 8_192;
/// Maximum distinct CSS `@keyframes` rules per SVG.
pub const MAX_CSS_KEYFRAMES_RULES: usize = 256;
/// Maximum flattened polyline samples stored for one `<animateMotion>` path.
pub const MAX_MOTION_SAMPLES: usize = 512;
/// Maximum clock-offset entries parsed from one SMIL `begin` attribute.
pub const MAX_ANIM_BEGINS: usize = 16;
/// Maximum comma-separated CSS animations parsed on one element.
pub const MAX_CSS_ANIMATIONS_PER_ELEM: usize = 16;
/// Upper clamp for finite `repeatCount` / `animation-iteration-count` (evaluated in O(1)).
pub const MAX_REPEAT_COUNT: f64 = 1_000_000.0;
/// Upper bound (10 minutes) on [`SvgTimeline::cycle_duration`] LCM computation in milliseconds.
pub const MAX_TIMELINE_CYCLE_MS: u64 = 600_000;

/// Summary of a compiled SVG's declarative animation timeline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SvgTimeline {
    /// Number of resolved declarative animation tracks (SMIL + CSS).
    pub track_count: usize,
    /// `true` when at least one running track repeats indefinitely.
    pub is_indefinite: bool,
    /// Latest end timestamp across all finite running tracks (`Duration::ZERO` if none).
    pub finite_duration: Duration,
    /// Repeating cycle duration across all indefinite running tracks (LCM of millisecond-rounded
    /// periods, with `alternate` / `alternate-reverse` doubling a track's period). `None` when no
    /// track is indefinite, when an indefinite track has no period (e.g. `<set>` without `dur`),
    /// or when the combined LCM exceeds [`MAX_TIMELINE_CYCLE_MS`].
    pub cycle_duration: Option<Duration>,
    /// Longest single-cycle period (doubled for `alternate` / `alternate-reverse`) across all
    /// running tracks.
    pub max_period: Duration,
}

impl SvgTimeline {
    /// Returns a practical single-pass duration for callers exporting or looping an animated SVG:
    /// `cycle_duration` when available for indefinite SVGs, else `max_period` (or
    /// `finite_duration` if larger/finite).
    #[inline]
    pub fn suggested_duration(&self) -> Duration {
        if self.is_indefinite {
            self.cycle_duration.unwrap_or_else(|| self.max_period.max(self.finite_duration))
        } else {
            self.finite_duration
        }
    }
}

/// Options controlling deterministic timestamp sampling of an animated [`CompiledSvg`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SampleOptions {
    /// When `true`, suppresses declarative animation playback and returns the static base SVG
    /// (matching `prefers-reduced-motion: reduce`).
    pub reduced_motion: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ValueTrack {
    pub(crate) target: AnimTarget,
    pub(crate) values: Box<[AnimValue]>,
    pub(crate) key_times: Box<[f32]>,
    pub(crate) easings: Box<[Easing]>,
    pub(crate) calc_mode: CalcMode,
    pub(crate) additive: bool,
    pub(crate) base_scalar: Option<f32>,
}

#[derive(Clone, Debug)]
pub(crate) struct MotionTrack {
    pub(crate) path: MotionPath,
    pub(crate) key_points: Box<[f32]>,
    pub(crate) key_times: Box<[f32]>,
    pub(crate) easings: Box<[Easing]>,
    pub(crate) calc_mode: CalcMode,
    pub(crate) rotate: MotionRotate,
}

#[derive(Clone, Debug)]
pub(crate) enum TrackKind {
    Value(ValueTrack),
    SmilTransform {
        values: Box<[AnimValue]>,
        key_times: Box<[f32]>,
        easings: Box<[Easing]>,
        calc_mode: CalcMode,
        additive: bool,
    },
    Motion(MotionTrack),
}

#[derive(Clone, Debug)]
pub(crate) struct AnimTrack {
    pub(crate) node: NodeId,
    pub(crate) timing: TimingSpec,
    pub(crate) kind: TrackKind,
}

#[derive(Clone, Debug)]
pub(crate) struct AnimPlan {
    tracks: Box<[AnimTrack]>,
    timeline: SvgTimeline,
}

impl AnimPlan {
    fn estimated_bytes(&self) -> usize {
        let mut total = self.tracks.len().saturating_mul(std::mem::size_of::<AnimTrack>());
        for tr in &self.tracks {
            total = total.saturating_add(tr.timing.begins.len().saturating_mul(8));
            match &tr.kind {
                TrackKind::Value(v) => {
                    total = total
                        .saturating_add(v.values.len().saturating_mul(std::mem::size_of::<AnimValue>()))
                        .saturating_add(v.key_times.len().saturating_mul(4))
                        .saturating_add(v.easings.len().saturating_mul(std::mem::size_of::<Easing>()));
                    for val in &v.values {
                        total = total.saturating_add(val.estimated_bytes());
                    }
                }
                TrackKind::SmilTransform { values, key_times, easings, .. } => {
                    total = total
                        .saturating_add(values.len().saturating_mul(std::mem::size_of::<AnimValue>()))
                        .saturating_add(key_times.len().saturating_mul(4))
                        .saturating_add(easings.len().saturating_mul(std::mem::size_of::<Easing>()));
                }
                TrackKind::Motion(m) => {
                    total = total
                        .saturating_add(m.path.estimated_bytes())
                        .saturating_add(m.key_points.len().saturating_mul(4))
                        .saturating_add(m.key_times.len().saturating_mul(4))
                        .saturating_add(m.easings.len().saturating_mul(std::mem::size_of::<Easing>()));
                }
            }
        }
        total
    }

    pub(crate) fn evaluate(&self, t_secs: f64) -> AnimSnapshot {
        let mut nodes: FxHashMap<NodeId, NodeOverride> = FxHashMap::default();
        for tr in &self.tracks {
            let Some(p) = tr.timing.sample(t_secs) else {
                continue;
            };
            match &tr.kind {
                TrackKind::Value(vt) => {
                    let is_dash = vt.target == AnimTarget::StrokeDasharray;
                    let is_vis = vt.target == AnimTarget::Visibility;
                    let Some(val) = sample_values(
                        &vt.values,
                        &vt.key_times,
                        &vt.easings,
                        vt.calc_mode,
                        p,
                        is_dash,
                        is_vis,
                    ) else {
                        continue;
                    };
                    let ov = nodes.entry(tr.node).or_default();
                    if vt.target == AnimTarget::CssTransform {
                        if let AnimValue::TransformOps(ref ops) = val {
                            ov.css_transform = Some(ops_to_transform(ops));
                        }
                    } else {
                        ov.set_value(vt.target, val, vt.additive, vt.base_scalar);
                    }
                }
                TrackKind::SmilTransform {
                    values,
                    key_times,
                    easings,
                    calc_mode,
                    additive,
                } => {
                    let Some(AnimValue::SmilTf(kind, args)) =
                        sample_values(values, key_times, easings, *calc_mode, p, false, false)
                    else {
                        continue;
                    };
                    let ov = nodes.entry(tr.node).or_default();
                    ov.smil_transforms.push((kind.to_transform(args), *additive));
                }
                TrackKind::Motion(mt) => {
                    let frac = sample_scalar_series(
                        &mt.key_points,
                        &mt.key_times,
                        &mt.easings,
                        mt.calc_mode,
                        p,
                    );
                    let ov = nodes.entry(tr.node).or_default();
                    ov.motion_transforms.push(mt.path.sample_transform(frac, mt.rotate));
                }
            }
        }
        AnimSnapshot { nodes }
    }
}

fn sample_values(
    values: &[AnimValue],
    key_times: &[f32],
    easings: &[Easing],
    calc_mode: CalcMode,
    p: f64,
    is_dash: bool,
    is_vis: bool,
) -> Option<AnimValue> {
    if values.is_empty() {
        return None;
    }
    if values.len() == 1 || p <= f64::from(key_times[0]) {
        return Some(values[0].clone());
    }
    let last = values.len() - 1;
    if p >= f64::from(key_times[last]) {
        return Some(values[last].clone());
    }
    let idx = key_times
        .partition_point(|&kt| f64::from(kt) <= p)
        .saturating_sub(1)
        .min(last - 1);
    if calc_mode == CalcMode::Discrete {
        return Some(values[idx].clone());
    }
    let t0 = f64::from(key_times[idx]);
    let t1 = f64::from(key_times[idx + 1]);
    let span = t1 - t0;
    let u = if span <= 1e-9 {
        1.0
    } else {
        ((p - t0) / span).clamp(0.0, 1.0)
    };
    let eased = easings.get(idx).copied().unwrap_or(Easing::Linear).eval(u);
    Some(lerp_value(&values[idx], &values[idx + 1], eased as f32, is_dash, is_vis))
}

fn sample_scalar_series(
    points: &[f32],
    key_times: &[f32],
    easings: &[Easing],
    calc_mode: CalcMode,
    p: f64,
) -> f32 {
    if points.is_empty() {
        return p as f32;
    }
    if points.len() == 1 || p <= f64::from(key_times[0]) {
        return points[0];
    }
    let last = points.len() - 1;
    if p >= f64::from(key_times[last]) {
        return points[last];
    }
    let idx = key_times
        .partition_point(|&kt| f64::from(kt) <= p)
        .saturating_sub(1)
        .min(last - 1);
    if calc_mode == CalcMode::Discrete {
        return points[idx];
    }
    let t0 = f64::from(key_times[idx]);
    let t1 = f64::from(key_times[idx + 1]);
    let span = t1 - t0;
    let u = if span <= 1e-9 {
        1.0
    } else {
        ((p - t0) / span).clamp(0.0, 1.0)
    };
    let eased = easings.get(idx).copied().unwrap_or(Easing::Linear).eval(u);
    lerp(points[idx], points[idx + 1], eased as f32)
}

/// Evaluated animation overrides for one element at a single timestamp.
#[derive(Clone, Debug, Default)]
pub(crate) struct NodeOverride {
    pub(crate) values: Vec<(AnimTarget, AnimValue)>,
    pub(crate) smil_transforms: Vec<(Transform, bool)>,
    pub(crate) css_transform: Option<Transform>,
    pub(crate) motion_transforms: Vec<Transform>,
    pub(crate) has_geom: bool,
}

impl NodeOverride {
    #[inline]
    pub(crate) fn has_transform(&self) -> bool {
        !self.smil_transforms.is_empty()
            || self.css_transform.is_some()
            || !self.motion_transforms.is_empty()
    }

    pub(crate) fn get(&self, target: AnimTarget) -> Option<&AnimValue> {
        self.values.iter().find(|(t, _)| *t == target).map(|(_, v)| v)
    }

    fn set_value(
        &mut self,
        target: AnimTarget,
        val: AnimValue,
        additive: bool,
        base_scalar: Option<f32>,
    ) {
        if matches!(
            target,
            AnimTarget::X
                | AnimTarget::Y
                | AnimTarget::Width
                | AnimTarget::Height
                | AnimTarget::Rx
                | AnimTarget::Ry
                | AnimTarget::Cx
                | AnimTarget::Cy
                | AnimTarget::R
                | AnimTarget::X1
                | AnimTarget::Y1
                | AnimTarget::X2
                | AnimTarget::Y2
                | AnimTarget::D
                | AnimTarget::Points
        ) {
            self.has_geom = true;
        }
        if let Some((_, slot)) = self.values.iter_mut().find(|(t, _)| *t == target) {
            if additive && let Some(sum) = slot.add(&val) {
                *slot = sum;
            } else {
                *slot = val;
            }
        } else if additive
            && let (Some(base), AnimValue::Scalar(delta)) = (base_scalar, &val)
            && (base + *delta).is_finite()
        {
            self.values.push((target, AnimValue::Scalar(base + *delta)));
        } else {
            self.values.push((target, val));
        }
    }
}

/// Evaluated per-node overrides for one sampled timestamp.
#[derive(Clone, Debug, Default)]
pub(crate) struct AnimSnapshot {
    nodes: FxHashMap<NodeId, NodeOverride>,
}

impl AnimSnapshot {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    #[inline]
    pub(crate) fn get(&self, node: NodeId) -> Option<&NodeOverride> {
        self.nodes.get(&node)
    }
}

/// Retained parsed SVG document and pre-parsed animation plan stored on [`CompiledSvg`] only when
/// at least one declarative animation track is present.
#[derive(Clone, Debug)]
pub(crate) struct AnimatedDoc {
    doc: Arc<XmlDoc>,
    sheet: Arc<Stylesheet>,
    defs: Arc<DefsTable>,
    plan: Arc<AnimPlan>,
    options: SvgOptions,
    base_budget: CompileBudget,
}

impl AnimatedDoc {
    pub(crate) fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.doc.estimated_bytes())
            .saturating_add(self.sheet.estimated_bytes())
            .saturating_add(self.defs.estimated_bytes())
            .saturating_add(self.plan.estimated_bytes())
    }
}

/// Extracts a retained [`AnimatedDoc`] if `owned` contains any active SMIL or CSS animation tracks.
/// Returns `Ok(None)` with zero heap allocations for static SVGs.
pub(crate) fn maybe_build_animated_doc(
    owned: &OwnedDoc,
    vp: [f32; 2],
    options: &SvgOptions,
    base_budget: &CompileBudget,
) -> Result<Option<Box<AnimatedDoc>>, SvgError> {
    if !owned.sheet.has_smil_elements && owned.sheet.keyframes.is_empty() {
        return Ok(None);
    }
    let mut tracks = Vec::new();
    let mut total_keyframes = 0usize;
    if owned.sheet.has_smil_elements {
        smil::collect_smil_tracks(
            &owned.doc,
            &owned.defs,
            vp,
            options.current_color,
            &mut tracks,
            &mut total_keyframes,
        )?;
    }
    if !owned.sheet.keyframes.is_empty() {
        css::collect_css_tracks(
            &owned.doc,
            &owned.sheet,
            vp,
            options.current_color,
            base_budget,
            &mut tracks,
            &mut total_keyframes,
        )?;
    }
    if tracks.is_empty() {
        return Ok(None);
    }
    let timeline = compute_timeline(tracks.iter().map(|t| &t.timing));
    let plan = AnimPlan {
        tracks: tracks.into_boxed_slice(),
        timeline,
    };
    Ok(Some(Box::new(AnimatedDoc {
        doc: Arc::new(owned.doc.clone()),
        sheet: Arc::new(owned.sheet.clone()),
        defs: Arc::new(owned.defs.clone()),
        plan: Arc::new(plan),
        options: options.clone(),
        base_budget: base_budget.clone(),
    })))
}

impl CompiledSvg {
    /// Returns `true` if this document contains at least one active declarative SMIL or CSS
    /// animation track.
    #[inline]
    pub fn is_animated(&self) -> bool {
        self.anim.is_some()
    }

    /// Returns structured timing metadata for this document's declarative animations.
    /// Static SVGs return [`SvgTimeline::default`].
    #[inline]
    pub fn timeline(&self) -> SvgTimeline {
        self.anim.as_deref().map_or_else(SvgTimeline::default, |a| a.plan.timeline)
    }

    /// Deterministically evaluates this SVG at timestamp `t` without re-parsing XML or CSS,
    /// returning a static [`CompiledSvg`] snapshot (`is_animated() == false`).
    pub fn sample_at(&self, t: Duration) -> Result<CompiledSvg, SvgError> {
        self.sample_at_with(t, SampleOptions::default())
    }

    /// Deterministically evaluates this SVG at timestamp `t` with [`SampleOptions`].
    pub fn sample_at_with(&self, t: Duration, sample: SampleOptions) -> Result<CompiledSvg, SvgError> {
        let Some(anim) = self.anim.as_deref() else {
            return Ok(self.static_clone());
        };
        if sample.reduced_motion {
            return Ok(self.static_clone());
        }
        let snap = anim.plan.evaluate(t.as_secs_f64());
        if snap.is_empty() {
            return Ok(self.static_clone());
        }
        self.compile_snapshot(anim, snap)
    }

    /// Rasterizes this SVG sampled deterministically at timestamp `t` into a premultiplied
    /// [`Pixmap`]. Static SVGs and timestamps with no active overrides reuse the base command list.
    pub fn render_at(&self, t: Duration, render_opts: &RenderOptions) -> Result<Pixmap, SvgError> {
        self.render_at_with(t, render_opts, SampleOptions::default())
    }

    /// Rasterizes this SVG sampled deterministically at timestamp `t` with [`SampleOptions`].
    pub fn render_at_with(
        &self,
        t: Duration,
        render_opts: &RenderOptions,
        sample: SampleOptions,
    ) -> Result<Pixmap, SvgError> {
        let Some(anim) = self.anim.as_deref() else {
            return self.render(render_opts);
        };
        if sample.reduced_motion {
            return self.render(render_opts);
        }
        let snap = anim.plan.evaluate(t.as_secs_f64());
        if snap.is_empty() {
            return self.render(render_opts);
        }
        let frame = self.compile_snapshot(anim, snap)?;
        frame.render(render_opts)
    }

    /// Rasterizes this SVG sampled deterministically at timestamp `t` into straight-alpha sRGB
    /// RGBA8 bytes `(width, height, rgba)`.
    pub fn render_rgba_at(
        &self,
        t: Duration,
        render_opts: &RenderOptions,
    ) -> Result<(u32, u32, Vec<u8>), SvgError> {
        let pm = self.render_at(t, render_opts)?;
        Ok((pm.width(), pm.height(), pm.into_straight_rgba()))
    }

    /// Rasterizes this SVG sampled deterministically at timestamp `t` with [`SampleOptions`] into
    /// straight-alpha sRGB RGBA8 bytes `(width, height, rgba)`.
    pub fn render_rgba_at_with(
        &self,
        t: Duration,
        render_opts: &RenderOptions,
        sample: SampleOptions,
    ) -> Result<(u32, u32, Vec<u8>), SvgError> {
        let pm = self.render_at_with(t, render_opts, sample)?;
        Ok((pm.width(), pm.height(), pm.into_straight_rgba()))
    }

    fn static_clone(&self) -> CompiledSvg {
        CompiledSvg {
            intrinsic: self.intrinsic,
            viewport_size: self.viewport_size,
            root_vb_tf: self.root_vb_tf,
            root_view_box: self.root_view_box,
            root_par: self.root_par,
            default_current_color: self.default_current_color,
            default_stroke_scale: self.default_stroke_scale,
            cmds: self.cmds.clone(),
            budget_snapshot: self.budget_snapshot.clone(),
            dropped_text: self.dropped_text,
            anim: None,
        }
    }

    fn compile_snapshot(&self, anim: &AnimatedDoc, snap: AnimSnapshot) -> Result<CompiledSvg, SvgError> {
        let owned = OwnedDoc {
            doc: (*anim.doc).clone(),
            sheet: (*anim.sheet).clone(),
            defs: (*anim.defs).clone(),
            root_vp: self.viewport_size,
        };
        let mut budget = anim.base_budget.clone();
        let mut guard = SvgCompileScratchGuard::checkout();
        let (cmds, dropped_text) = compile_tree_with_anim(
            owned,
            &mut guard.scratch,
            Transform::IDENTITY,
            self.viewport_size,
            &anim.options,
            &mut budget,
            Some(snap),
        )?;
        Ok(CompiledSvg {
            intrinsic: self.intrinsic,
            viewport_size: self.viewport_size,
            root_vb_tf: self.root_vb_tf,
            root_view_box: self.root_view_box,
            root_par: self.root_par,
            default_current_color: self.default_current_color,
            default_stroke_scale: self.default_stroke_scale,
            cmds,
            budget_snapshot: budget,
            dropped_text,
            anim: None,
        })
    }
}
