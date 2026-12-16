//! Retained, renderer-agnostic animated vector scene graph ([`VectorScene`], [`VectorGroup`],
//! [`VectorNode`], [`VectorFit`]).

use crate::shape::{FillRule, Path, Shape};

use super::item::{VectorShape, clamp_alpha};
use super::sink::{ShapeSink, VectorMatteMode, VectorSink};
use super::style::max_dur;
use super::track::{Track, TrackActivity, f32_time_eps};
use super::transform::{Affine2, Transform2D};

/// Hard recursion bound on nested [`VectorGroup`] depth to prevent stack overflow on
/// pathologically deep scene trees.
pub const MAX_GROUP_DEPTH: usize = 64;

const ALPHA_EPS: f32 = 1e-4;

/// How a [`VectorScene`]'s `view_box` is placed inside a target viewport `[width, height]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum VectorFit {
    /// Stretch independently on X and Y to fill the viewport (SVG `preserveAspectRatio="none"`).
    #[default]
    Stretch,
    /// Uniform scale so the entire `view_box` fits inside the viewport, centered (`xMidYMid meet`).
    Contain,
    /// Uniform scale so the `view_box` covers the entire viewport, centered (`xMidYMid slice`).
    Cover,
    /// Keep `1:1` scene coordinates anchored at the top-left origin `[0.0, 0.0]`.
    None,
}

impl VectorFit {
    /// Computes the root [`Affine2`] mapping `view_box` into `viewport`.
    /// Returns `None` when either box has a non-finite or non-positive dimension.
    pub fn transform(self, view_box: [f32; 2], viewport: [f32; 2]) -> Option<Affine2> {
        let [bx, by] = view_box;
        let [vw, vh] = viewport;
        if !(bx.is_finite()
            && by.is_finite()
            && vw.is_finite()
            && vh.is_finite()
            && bx > 0.0
            && by > 0.0
            && vw > 0.0
            && vh > 0.0)
        {
            return None;
        }
        let m = match self {
            Self::Stretch => Affine2::scale(vw / bx, vh / by),
            Self::Contain => {
                let s = (vw / bx).min(vh / by);
                Affine2::translate((vw - bx * s) * 0.5, (vh - by * s) * 0.5)
                    .concat(Affine2::uniform_scale(s))
            }
            Self::Cover => {
                let s = (vw / bx).max(vh / by);
                Affine2::translate((vw - bx * s) * 0.5, (vh - by * s) * 0.5)
                    .concat(Affine2::uniform_scale(s))
            }
            Self::None => Affine2::IDENTITY,
        };
        m.is_finite().then_some(m)
    }
}

/// Static or animated vector clip path attached to a [`VectorGroup`].
#[derive(Clone, Debug, PartialEq)]
pub struct VectorClip {
    pub path: Track<Path>,
    pub rule: FillRule,
}

impl VectorClip {
    /// Creates a clip path under [`FillRule::NonZero`].
    pub fn new(path: impl Into<Track<Path>>) -> Self {
        Self { path: path.into(), rule: FillRule::NonZero }
    }

    /// Sets the clip fill rule.
    #[inline]
    pub const fn rule(mut self, rule: FillRule) -> Self {
        self.rule = rule;
        self
    }
}

/// Static or animated track matte attached to a [`VectorGroup`].
#[derive(Clone, Debug, PartialEq)]
pub struct VectorMatte {
    pub mode: VectorMatteMode,
    pub path: Track<Path>,
    pub rule: FillRule,
}

impl VectorMatte {
    /// Creates a track matte with `mode` and `path` under [`FillRule::NonZero`].
    pub fn new(mode: VectorMatteMode, path: impl Into<Track<Path>>) -> Self {
        Self { mode, path: path.into(), rule: FillRule::NonZero }
    }

    /// Sets the matte fill rule.
    #[inline]
    pub const fn rule(mut self, rule: FillRule) -> Self {
        self.rule = rule;
        self
    }
}

/// Hierarchical vector group composing local transform and opacity over its child nodes.
#[derive(Clone, Debug, PartialEq)]
pub struct VectorGroup {
    pub name: Option<String>,
    pub transform: Track<Transform2D>,
    pub opacity: Track<f32>,
    pub visible: bool,
    /// Optional active time window `[start_secs, end_secs)` in scene seconds.
    pub time_range: Option<[f32; 2]>,
    /// Optional vector clip path in local group coordinates.
    pub clip: Option<VectorClip>,
    /// Optional track matte in local group coordinates.
    pub matte: Option<VectorMatte>,
    pub children: Vec<VectorNode>,
}

impl Default for VectorGroup {
    fn default() -> Self {
        Self::new()
    }
}

impl VectorGroup {
    /// Creates an empty visible group with identity transform and full opacity.
    pub fn new() -> Self {
        Self {
            name: None,
            transform: Track::constant(Transform2D::IDENTITY),
            opacity: Track::constant(1.0),
            visible: true,
            time_range: None,
            clip: None,
            matte: None,
            children: Vec::new(),
        }
    }

    /// Assigns an optional debug/authoring name.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Sets the group's local transform (static or animated).
    pub fn transform(mut self, transform: impl Into<Track<Transform2D>>) -> Self {
        self.transform = transform.into();
        self
    }

    /// Sets the group's local opacity multiplier (`0.0..=1.0`, static or animated).
    pub fn opacity(mut self, opacity: impl Into<Track<f32>>) -> Self {
        self.opacity = opacity.into();
        self
    }

    /// Toggles visibility for this group and its subtree.
    #[inline]
    pub const fn visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    /// Restricts this group to active scene seconds `[start_secs, end_secs)`.
    /// Non-finite bounds are ignored.
    pub fn time_range(mut self, start_secs: f32, end_secs: f32) -> Self {
        if start_secs.is_finite() && end_secs.is_finite() {
            self.time_range = Some([start_secs.max(0.0), end_secs.max(0.0)]);
        }
        self
    }

    /// Attaches a vector clip path evaluated in local group coordinates.
    pub fn clip(mut self, clip: VectorClip) -> Self {
        self.clip = Some(clip);
        self
    }

    /// Attaches a track matte evaluated in local group coordinates.
    pub fn matte(mut self, matte: VectorMatte) -> Self {
        self.matte = Some(matte);
        self
    }

    /// Appends a child [`VectorShape`].
    pub fn shape(mut self, shape: VectorShape) -> Self {
        self.children.push(VectorNode::Shape(shape));
        self
    }

    /// Appends a nested child [`VectorGroup`].
    pub fn group(mut self, group: VectorGroup) -> Self {
        self.children.push(VectorNode::Group(group));
        self
    }

    /// Appends any child [`VectorNode`].
    pub fn node(mut self, node: impl Into<VectorNode>) -> Self {
        self.children.push(node.into());
        self
    }

    /// Appends a child node in place.
    pub fn push(&mut self, node: impl Into<VectorNode>) {
        self.children.push(node.into());
    }

    /// Returns child nodes in painter order.
    #[inline]
    pub fn children(&self) -> &[VectorNode] {
        &self.children
    }

    /// Mutable access to child nodes in painter order.
    #[inline]
    pub fn children_mut(&mut self) -> &mut Vec<VectorNode> {
        &mut self.children
    }

    fn node_count(&self, depth: usize) -> usize {
        if depth >= MAX_GROUP_DEPTH {
            return 1;
        }
        1 + self.children.iter().map(|n| n.node_count(depth + 1)).sum::<usize>()
    }

    #[inline]
    fn active_at(&self, t: f64, hold_end: bool) -> bool {
        let Some([s, e]) = self.time_range else {
            return true;
        };
        if !s.is_finite() || !e.is_finite() || e <= s {
            return false;
        }
        let start = s.max(0.0) as f64;
        let end = e.max(0.0) as f64;
        if t + f32_time_eps(start) < start {
            return false;
        }
        if hold_end {
            t <= end + f32_time_eps(end)
        } else {
            t + f32_time_eps(end) < end
        }
    }

    fn duration(&self, depth: usize) -> f32 {
        if !self.visible || depth >= MAX_GROUP_DEPTH {
            return 0.0;
        }
        let mut d = max_dur(self.transform.duration(), self.opacity.duration());
        if let Some([s, e]) = self.time_range
            && s.is_finite()
            && e.is_finite()
            && e > s
        {
            d = max_dur(d, e);
        }
        if let Some(clip) = &self.clip {
            d = max_dur(d, clip.path.duration());
        }
        if let Some(matte) = &self.matte {
            d = max_dur(d, matte.path.duration());
        }
        for child in &self.children {
            d = max_dur(d, child.duration(depth + 1));
        }
        d
    }

    fn is_constant(&self, depth: usize) -> bool {
        if !self.visible || depth >= MAX_GROUP_DEPTH {
            return true;
        }
        self.time_range.is_none()
            && self.transform.is_constant()
            && self.opacity.is_constant()
            && self.clip.as_ref().is_none_or(|c| c.path.is_constant())
            && self.matte.as_ref().is_none_or(|m| m.path.is_constant())
            && self.children.iter().all(|c| c.is_constant(depth + 1))
    }

    fn activity_at(&self, t: f64, forward: bool, depth: usize) -> TrackActivity {
        if !self.visible || self.children.is_empty() || depth >= MAX_GROUP_DEPTH {
            return TrackActivity::Static;
        }
        let mut range_wake: Option<f64> = None;
        if let Some([s, e]) = self.time_range {
            if !s.is_finite() || !e.is_finite() || e <= s {
                return TrackActivity::Static;
            }
            let start = s.max(0.0) as f64;
            let end = e.max(0.0) as f64;
            if forward {
                if t + f32_time_eps(start) < start {
                    return TrackActivity::HoldUntil(start);
                }
                if t + f32_time_eps(end) >= end {
                    return TrackActivity::Static;
                }
                range_wake = Some(end);
            } else {
                let start_eps = f32_time_eps(start);
                let end_eps = f32_time_eps(end);
                if t > end + end_eps {
                    return TrackActivity::HoldUntil(end);
                }
                if t + end_eps >= end {
                    return TrackActivity::Changing;
                }
                if t + start_eps < start {
                    return TrackActivity::Static;
                }
                if start > 0.0 {
                    if t <= start + start_eps {
                        return TrackActivity::Changing;
                    }
                    range_wake = Some(start);
                }
            }
        }
        let mut act = self
            .transform
            .activity_at(t, forward)
            .merge(self.opacity.activity_at(t, forward), forward);
        if let Some(clip) = &self.clip {
            act = act.merge(clip.path.activity_at(t, forward), forward);
        }
        if let Some(matte) = &self.matte {
            act = act.merge(matte.path.activity_at(t, forward), forward);
        }
        if act == TrackActivity::Changing {
            return act;
        }
        for child in &self.children {
            act = act.merge(child.activity_at(t, forward, depth + 1), forward);
            if act == TrackActivity::Changing {
                return act;
            }
        }
        if let Some(bound) = range_wake {
            act = act.merge(TrackActivity::HoldUntil(bound), forward);
        }
        act
    }

    fn evaluate(
        &self,
        t: f64,
        hold_end: bool,
        parent_xform: Affine2,
        parent_opacity: f32,
        depth: usize,
        sink: &mut impl VectorSink,
    ) {
        if !self.visible
            || self.children.is_empty()
            || depth >= MAX_GROUP_DEPTH
            || !self.active_at(t, hold_end)
        {
            return;
        }
        let opacity = parent_opacity * clamp_alpha(self.opacity.sample(t));
        if opacity <= ALPHA_EPS {
            return;
        }
        let world = parent_xform.concat(self.transform.sample(t).to_affine());
        if !world.is_finite() {
            return;
        }
        sink.begin_group(world, opacity);
        if let Some(clip) = &self.clip {
            let path = clip.path.sample(t);
            sink.push_clip(&path, clip.rule, world);
        }
        if let Some(matte) = &self.matte {
            let path = matte.path.sample(t);
            sink.push_matte(matte.mode, &path, matte.rule, world);
        }
        for child in &self.children {
            child.evaluate(t, hold_end, world, opacity, depth + 1, sink);
        }
        if self.matte.is_some() {
            sink.pop_matte();
        }
        if self.clip.is_some() {
            sink.pop_clip();
        }
        sink.end_group();
    }
}

/// One node in a [`VectorScene`] or [`VectorGroup`].
#[derive(Clone, Debug, PartialEq)]
pub enum VectorNode {
    Group(VectorGroup),
    Shape(VectorShape),
}

impl From<VectorGroup> for VectorNode {
    #[inline]
    fn from(group: VectorGroup) -> Self {
        Self::Group(group)
    }
}

impl From<VectorShape> for VectorNode {
    #[inline]
    fn from(shape: VectorShape) -> Self {
        Self::Shape(shape)
    }
}

impl VectorNode {
    fn node_count(&self, depth: usize) -> usize {
        match self {
            Self::Group(g) => g.node_count(depth),
            Self::Shape(_) => 1,
        }
    }

    fn duration(&self, depth: usize) -> f32 {
        match self {
            Self::Group(g) => g.duration(depth),
            Self::Shape(s) => s.duration(),
        }
    }

    fn is_constant(&self, depth: usize) -> bool {
        match self {
            Self::Group(g) => g.is_constant(depth),
            Self::Shape(s) => s.is_constant(),
        }
    }

    fn activity_at(&self, t: f64, forward: bool, depth: usize) -> TrackActivity {
        match self {
            Self::Group(g) => g.activity_at(t, forward, depth),
            Self::Shape(s) => s.activity_at(t, forward),
        }
    }

    fn evaluate(
        &self,
        t: f64,
        hold_end: bool,
        parent_xform: Affine2,
        parent_opacity: f32,
        depth: usize,
        sink: &mut impl VectorSink,
    ) {
        match self {
            Self::Group(g) => g.evaluate(t, hold_end, parent_xform, parent_opacity, depth, sink),
            Self::Shape(s) => s.evaluate(t, parent_xform, parent_opacity, sink),
        }
    }
}

/// A retained, multicolour, resolution-independent animated vector scene decoupled from SVG and
/// from any specific rendering backend.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VectorScene {
    view_box: [f32; 2],
    explicit_duration: Option<f32>,
    indefinite: bool,
    nodes: Vec<VectorNode>,
}

impl VectorScene {
    /// Creates an empty vector scene with logical coordinate box `width × height`.
    /// Non-finite or non-positive dimensions sanitize to `0.0`.
    pub fn new(width: f32, height: f32) -> Self {
        let clean = |v: f32| if v.is_finite() && v > 0.0 { v } else { 0.0 };
        Self {
            view_box: [clean(width), clean(height)],
            explicit_duration: None,
            indefinite: false,
            nodes: Vec::new(),
        }
    }

    /// Sets an explicit minimum clip duration in seconds (for example, to preserve a trailing
    /// hold before looping). Non-finite or negative values clear the override.
    pub fn duration_secs(mut self, seconds: f32) -> Self {
        self.explicit_duration = (seconds.is_finite() && seconds >= 0.0).then_some(seconds);
        self
    }

    /// Marks the scene's natural loop behavior under
    /// [`AnimPlayback::AUTO`](rune_motion::AnimPlayback::AUTO): `true` loops continuously; `false`
    /// (the default) plays once and holds.
    #[inline]
    pub const fn indefinite(mut self, indefinite: bool) -> Self {
        self.indefinite = indefinite;
        self
    }

    /// Appends a top-level [`VectorShape`].
    pub fn shape(mut self, shape: VectorShape) -> Self {
        self.nodes.push(VectorNode::Shape(shape));
        self
    }

    /// Appends a top-level [`VectorGroup`].
    pub fn group(mut self, group: VectorGroup) -> Self {
        self.nodes.push(VectorNode::Group(group));
        self
    }

    /// Appends a top-level [`VectorNode`].
    pub fn node(mut self, node: impl Into<VectorNode>) -> Self {
        self.nodes.push(node.into());
        self
    }

    /// The scene's logical `[width, height]` coordinate box.
    #[inline]
    pub const fn view_box(&self) -> [f32; 2] {
        self.view_box
    }

    /// Top-level nodes in painter order.
    #[inline]
    pub fn nodes(&self) -> &[VectorNode] {
        &self.nodes
    }

    /// Mutable top-level nodes in painter order.
    #[inline]
    pub fn nodes_mut(&mut self) -> &mut Vec<VectorNode> {
        &mut self.nodes
    }

    /// Total count of groups and shapes across the scene tree (bounded by [`MAX_GROUP_DEPTH`]).
    pub fn node_count(&self) -> usize {
        self.nodes.iter().map(|n| n.node_count(0)).sum()
    }

    /// True when the scene has no top-level nodes.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// True when the scene naturally repeats under
    /// [`AnimPlayback::AUTO`](rune_motion::AnimPlayback::AUTO).
    #[inline]
    pub const fn is_indefinite(&self) -> bool {
        self.indefinite
    }

    /// Effective clip duration in seconds: maximum of every visible animated track's duration and
    /// any explicit [`Self::duration_secs`] override.
    pub fn duration(&self) -> f32 {
        let mut d = self.explicit_duration.unwrap_or(0.0);
        for node in &self.nodes {
            d = max_dur(d, node.duration(0));
        }
        d
    }

    /// True when every visible node has only constant tracks (zero per-frame animation needed).
    pub fn is_static(&self) -> bool {
        self.nodes.iter().all(|n| n.is_constant(0))
    }

    /// Classifies whether any visible track in the scene is changing at `time_secs` or resting on
    /// a flat hold in the given playback direction (`forward == true` for positive velocity).
    pub fn activity_at(&self, time_secs: f64, forward: bool) -> TrackActivity {
        let mut act = TrackActivity::Static;
        for node in &self.nodes {
            act = act.merge(node.activity_at(time_secs, forward, 0), forward);
            if act == TrackActivity::Changing {
                return act;
            }
        }
        act
    }

    /// Normalizes a clip timestamp in seconds honoring `hold_end` and natural [`Self::indefinite`]
    /// wrapping.
    pub(crate) fn normalize_time(&self, time_secs: f64, hold_end: bool) -> f64 {
        let t = if time_secs.is_finite() && time_secs > 0.0 { time_secs } else { 0.0 };
        let dur = self.duration() as f64;
        if dur <= 0.0 {
            return 0.0;
        }
        if hold_end {
            t.min(dur)
        } else if self.indefinite && t >= dur {
            t.rem_euclid(dur)
        } else {
            t
        }
    }

    /// Evaluates the scene at `time_secs` into any [`VectorSink`].
    pub fn evaluate(&self, time_secs: f64, sink: &mut impl VectorSink) {
        self.evaluate_with(time_secs, false, Affine2::IDENTITY, sink);
    }

    /// Evaluates the scene at `time_secs` (with `hold_end` boundary semantics and a root
    /// placement transform `root_transform`) into `sink`.
    pub fn evaluate_with(
        &self,
        time_secs: f64,
        hold_end: bool,
        root_transform: Affine2,
        sink: &mut impl VectorSink,
    ) {
        if !root_transform.is_finite() {
            return;
        }
        let t = self.normalize_time(time_secs, hold_end);
        sink.begin_scene(self.view_box);
        for node in &self.nodes {
            node.evaluate(t, hold_end, root_transform, 1.0, 0, sink);
        }
        sink.end_scene();
    }

    /// Samples the scene at `time_secs` into a freshly allocated [`Shape`] carrying the scene's
    /// `view_box`.
    pub fn sample_shape(&self, time_secs: f64) -> Shape {
        let mut out = Shape::with_capacity(self.nodes.len());
        self.sample_into_at(time_secs, false, &mut out);
        out
    }

    /// Clears `out` (preserving allocated capacity) and samples the scene at `time_secs`.
    pub fn sample_into(&self, time_secs: f64, out: &mut Shape) {
        self.sample_into_at(time_secs, false, out);
    }

    /// Clears `out` (preserving allocated capacity) and samples the scene at `(time_secs, hold_end)`.
    pub fn sample_into_at(&self, time_secs: f64, hold_end: bool, out: &mut Shape) {
        out.clear();
        let mut sink = ShapeSink::new(out);
        self.evaluate_with(time_secs, hold_end, Affine2::IDENTITY, &mut sink);
    }

    /// Samples the scene at `time_secs` placed inside `viewport = [width, height]` according to
    /// `fit` (resolution-independent aspect fit without overwriting `Shape::view_box`).
    pub fn sample_shape_in(&self, viewport: [f32; 2], time_secs: f64, fit: VectorFit) -> Shape {
        let mut out = Shape::with_capacity(self.nodes.len());
        self.sample_into_in(viewport, time_secs, false, fit, &mut out);
        out
    }

    /// Clears `out` and samples the scene placed inside `viewport = [width, height]` according to
    /// `fit`. Leaves `out` empty when `view_box` or `viewport` is invalid (`<= 0` or non-finite).
    pub fn sample_into_in(
        &self,
        viewport: [f32; 2],
        time_secs: f64,
        hold_end: bool,
        fit: VectorFit,
        out: &mut Shape,
    ) {
        out.clear();
        let Some(root) = fit.transform(self.view_box, viewport) else {
            return;
        };
        let mut sink = ShapeSink::without_view_box(out);
        self.evaluate_with(time_secs, hold_end, root, &mut sink);
    }

    /// Samples the scene at normalized `progress` in `0.0..=1.0` (holding the final keyframe at
    /// `progress >= 1.0` even for indefinite scenes).
    pub fn sample_progress(&self, progress: f32) -> Shape {
        let mut out = Shape::with_capacity(self.nodes.len());
        self.sample_progress_into(progress, &mut out);
        out
    }

    /// Clears `out` and samples at normalized `progress` in `0.0..=1.0`.
    pub fn sample_progress_into(&self, progress: f32, out: &mut Shape) {
        let p = if progress.is_finite() {
            progress.clamp(0.0, 1.0)
        } else if !progress.is_nan() && progress.is_sign_positive() {
            1.0
        } else {
            0.0
        };
        let dur = self.duration() as f64;
        let t = (p as f64) * dur;
        let hold_end = p >= 1.0 && dur > 0.0;
        self.sample_into_at(t, hold_end, out);
    }
}