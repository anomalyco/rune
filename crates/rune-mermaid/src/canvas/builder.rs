//! Vector canvas, text measurement, and scene assembly used by native rendering and the
//! `mermaid.wasm` guest (omitted from the thin browser `wasm32` host).

use crate::compat::{Align, Color, LineCap, Shape, TextStyle};

use super::code;
use super::geometry::{dist, lerp};
use super::hover::{Hover, Regions, Trace};
use super::ink;
use super::model::{Label, Op, Scene, room, sanitize_font};
use super::parts::{Mark, Names, pieces};
use crate::DiagramStyle;

/// Smallest fit scale allowed when shrinking a diagram, keeping `1.0 / scale` finite.
const MIN_FIT_SCALE: f32 = 1.0e-3;

/// Maximum dash/gap steps expanded for a single dashed polyline when building a [`Shape`].
pub(crate) const MAX_DASH_STEPS: usize = 20_000;

/// Maximum dash/gap steps expanded across an entire diagram's [`Shape`] pieces (or hover overlays)
/// so a small diagram with many long dashed lines cannot exhaust memory.
pub(crate) const MAX_SCENE_DASH_STEPS: usize = 65_536;

crate::tls::thread_local! {
    static SVG_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` with [`Canvas::finish`] skipping `pieces` and `hovers` construction, for callers that
/// only serialize `Scene::ops` and `Scene::labels` to SVG (and do not cache the returned scene).
#[allow(dead_code)]
pub(crate) fn with_svg_only<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            SVG_ONLY.with(|flag| flag.set(self.0));
        }
    }
    let prev = SVG_ONLY.with(|flag| flag.replace(true));
    let _reset = Reset(prev);
    f()
}

/// Expands `points` into alternating `on`/`off` dash polylines, bounded by both
/// [`MAX_DASH_STEPS`] and `*budget` (decrementing `*budget` by the steps consumed).
pub(crate) fn expand_dashes(
    points: &[[f32; 2]],
    on: f32,
    off: f32,
    budget: &mut usize,
    mut emit: impl FnMut(Vec<[f32; 2]>),
) {
    if !on.is_finite() || on <= 0.0 || !off.is_finite() || off <= 0.0 {
        return;
    }
    let mut dash: Vec<[f32; 2]> = Vec::new();
    let mut drawing = true;
    let mut left = on;
    // Bounded so a huge or non-finite length (where `t += step` stops advancing) can't spin.
    let cap = (*budget).min(MAX_DASH_STEPS);
    let mut rem = cap;
    for w in points.windows(2) {
        let (a, b) = (w[0], w[1]);
        let len = dist(a, b);
        if !len.is_finite() {
            continue;
        }
        let mut t = 0.0;
        while t < len {
            let Some(rest) = rem.checked_sub(1) else {
                *budget -= cap - rem;
                return;
            };
            rem = rest;
            let step = left.min(len - t);
            let p0 = lerp(a, b, t / len);
            let p1 = lerp(a, b, (t + step) / len);
            if drawing {
                if dash.is_empty() {
                    dash.push(p0);
                }
                dash.push(p1);
            }
            t += step;
            left -= step;
            if left <= 1e-3 {
                if drawing && dash.len() >= 2 {
                    emit(std::mem::take(&mut dash));
                }
                dash.clear();
                drawing = !drawing;
                left = if drawing { on } else { off };
            }
        }
    }
    *budget -= cap - rem;
    if dash.len() >= 2 {
        emit(dash);
    }
}

/// Appends an [`Op::Stroke`] to `shape`, expanding any `dash` pattern within `budget`.
pub(super) fn push_stroke(
    mut shape: Shape,
    op: &Op,
    map: &dyn Fn([f32; 2]) -> [f32; 2],
    budget: &mut usize,
) -> Shape {
    let Op::Stroke { points, closed, width, cap, color, dash } = op else {
        return shape;
    };
    if let Some([on, off]) = *dash {
        expand_dashes(points, on, off, budget, |mut run| {
            for p in &mut run {
                *p = map(*p);
            }
            let cur = std::mem::replace(&mut shape, Shape::new());
            shape = cur.stroke_with(run, false, *width, *cap, *color);
        });
        shape
    } else {
        shape.stroke_with(
            points.iter().map(|&p| map(p)).collect::<Vec<_>>(),
            *closed,
            *width,
            *cap,
            *color,
        )
    }
}

/// How much a canvas `width` points wide is drawn at to fit its card in `paint.max_width`, down
/// to `paint.min_scale`.
fn fit(width: f32, paint: &DiagramStyle) -> f32 {
    let avail = room(paint);
    if !width.is_finite() || width <= 0.0 || avail.is_nan() || width <= avail {
        1.0
    } else {
        let floor = if paint.min_scale.is_finite() { paint.min_scale.clamp(0.0, 1.0) } else { 0.75 };
        (avail.max(0.0) / width).max(floor).clamp(MIN_FIT_SCALE, 1.0)
    }
}

/// Text measured for a diagram: its size, whether it wraps at [`WRAP`], and which of it is
/// code ([`code::split`]).
#[derive(Clone, Default)]
pub(crate) struct Measured {
    pub text: String,
    pub size: [f32; 2],
    pub wrap: bool,
    pub code: code::Code,
}

/// Labels wider than this wrap.
const WRAP: f32 = 200.0;
/// Code wraps later: a broken line of code reads worse than a long one.
const CODE_WRAP: f32 = 320.0;

pub(crate) fn measure(s: &str, font: TextStyle) -> Measured {
    let m = measure_wrap(s, font, WRAP);
    if m.wrap && m.code.whole {
        measure_wrap(s, font, CODE_WRAP)
    } else {
        m
    }
}

pub(crate) fn measure_wrap(s: &str, font: TextStyle, max_w: f32) -> Measured {
    if s.is_empty() {
        return Measured::default();
    }
    let font = sanitize_font(font);
    let (text, code) = code::split(s);
    let spans = code.spans(font, None);
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let (w, h, wrap) = crate::compat::text::measure_wrapped(&text, &spans, font, max_w);
        Measured {
            text,
            size: [w, h],
            wrap,
            code,
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let (w, h) = crate::compat::text::measure(&text, &spans, font, None);
        if w <= max_w {
            return Measured {
                text,
                size: [w, h],
                wrap: false,
                code,
            };
        }
        let (w, h) = crate::compat::text::measure(&text, &spans, font, Some(max_w));
        Measured {
            text,
            size: [w, h],
            wrap: true,
            code,
        }
    }
}

/// [`measure`], wrapped to the narrowest width that takes as few lines, so the lines come out
/// even and none is a lone word.
pub(crate) fn measure_balanced(s: &str, font: TextStyle) -> Measured {
    let font = sanitize_font(font);
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        if s.is_empty() {
            return Measured::default();
        }
        let (text, code) = code::split(s);
        let spans = code.spans(font, None);
        let (w, h, wrap) = if code.whole {
            crate::compat::text::measure_wrapped(&text, &spans, font, CODE_WRAP)
        } else {
            crate::compat::text::measure_balanced(&text, &spans, font, WRAP)
        };
        Measured {
            text,
            size: [w, h],
            wrap,
            code,
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let mut m = measure(s, font);
        // Code breaks where its line runs out, as an editor wraps it, not into even lines.
        if !m.wrap || m.code.whole {
            return m;
        }
        let (mut lo, mut hi) = (0.0, m.size[0]);
        if !hi.is_finite() {
            return m;
        }
        let spans = m.code.spans(font, None);
        let mut iters = 0u8;
        while hi - lo > 1.0 && iters < 32 {
            iters += 1;
            let mid = lo + (hi - lo) * 0.5;
            let (w, h) = crate::compat::text::measure(&m.text, &spans, font, Some(mid));
            if h > m.size[1] + 0.5 {
                lo = mid;
            } else {
                (hi, m.size[0]) = (mid, w);
            }
        }
        m
    }
}

/// Straight-alpha `top` composited over `bottom` in linear sRGB.
pub(crate) fn over_color(top: Color, bottom: Color) -> Color {
    let a = top.a + bottom.a * (1.0 - top.a);
    if a <= 1e-6 {
        return Color::TRANSPARENT;
    }
    let m = |t: f32, b: f32| (t * top.a + b * bottom.a * (1.0 - top.a)) / a;
    Color {
        r: m(top.r, bottom.r),
        g: m(top.g, bottom.g),
        b: m(top.b, bottom.b),
        a,
    }
}

/// The outline of a group (a subgraph, a block group, a participant box): the nodes' outline,
/// quieter, so a group reads as a region behind its nodes rather than another node.
pub(crate) fn group_border(paint: &crate::DiagramStyle) -> Color {
    paint.node_border.alpha(paint.node_border.a * 0.7)
}

/// Drawing in a diagram's own points; [`Canvas::finish`] moves it to the origin and scales it.
#[derive(Default)]
pub(crate) struct Canvas {
    pub(crate) ops: Vec<Op>,
    /// First op, optional far-side range and exact ports in draw order.
    pub(crate) routes: Vec<(usize, Option<std::ops::Range<usize>>, super::model::RouteInk)>,
    /// Preserved exact Bézier/polygon specs for opt-in analytic fills, sorted by index in `ops`
    /// (empty / 0 B unless `DiagramStyle::analytic_fills` is enabled).
    pub(crate) op_paths: Vec<(usize, [f32; 2], crate::compat::shape::DiagramPathSpec)>,
    pub(crate) labels: Vec<Label>,
    /// Per node: its outline, where hovering it lights up its traces (empty when not drawn).
    pub(crate) regions: Regions,
    /// Per edge: its ends and its drawing in the hover colour.
    pub(crate) traces: Vec<Trace>,
    pub(crate) hover: Option<(Hover, Color)>,
    /// Where each node, edge and frame's drawing starts ([`Canvas::part`]), and their names.
    pub(crate) marks: Vec<Mark>,
    pub(crate) names: Names,
    /// A horizontal diagram turned vertical to fit. Its origin changes, not its identity.
    pub(crate) turned: bool,
}

impl Canvas {
    pub(crate) fn fill(&mut self, points: Vec<[f32; 2]>, color: Color) {
        if points.len() >= 3 {
            self.ops.push(Op::Fill(points, color));
        }
    }

    pub(crate) fn stroke(&mut self, points: Vec<[f32; 2]>, closed: bool, width: f32, color: Color) {
        if points.len() >= 2 {
            self.ops.push(Op::Stroke {
                points,
                closed,
                width,
                cap: LineCap::Round,
                color,
                dash: None,
            });
        }
    }

    /// A filled outline.
    pub(crate) fn shape(&mut self, points: Vec<[f32; 2]>, fill: Color, border: Color, width: f32) {
        self.fill(points.clone(), fill);
        self.stroke(points, true, width, border);
    }

    /// A fill that optionally retains its exact vector curve spec for opt-in analytic rendering.
    pub(crate) fn fill_with_path(
        &mut self,
        points: Vec<[f32; 2]>,
        path: Option<([f32; 2], crate::compat::shape::DiagramPathSpec)>,
        color: Color,
    ) {
        if points.len() >= 3 {
            let idx = self.ops.len();
            self.ops.push(Op::Fill(points, color));
            if let Some((origin, spec)) = path {
                self.op_paths.push((idx, origin, spec));
            }
        }
    }

    /// A filled and stroked outline that optionally retains its exact fill curve spec.
    pub(crate) fn shape_with_path(
        &mut self,
        points: Vec<[f32; 2]>,
        path: Option<([f32; 2], crate::compat::shape::DiagramPathSpec)>,
        fill: Color,
        border: Color,
        width: f32,
    ) {
        self.fill_with_path(points.clone(), path, fill);
        self.stroke(points, true, width, border);
    }

    /// Preserved exact curve spec attached to `self.ops[idx]`, if any.
    pub(crate) fn op_path(&self, idx: usize) -> Option<([f32; 2], &crate::compat::shape::DiagramPathSpec)> {
        let pos = self.op_paths.binary_search_by_key(&idx, |e| e.0).ok()?;
        let (_, origin, spec) = &self.op_paths[pos];
        Some((*origin, spec))
    }

    pub(crate) fn dashed(
        &mut self,
        points: &[[f32; 2]],
        width: f32,
        color: Color,
        on: f32,
        off: f32,
    ) {
        if points.len() < 2 || !on.is_finite() || on <= 0.0 || !off.is_finite() || off < 0.0 {
            return;
        }
        let dash = (off > 0.0).then_some([on, off]);
        let mut run: Vec<[f32; 2]> = Vec::new();
        for w in points.windows(2) {
            let (a, b) = (w[0], w[1]);
            let len = dist(a, b);
            if !len.is_finite() {
                if run.len() >= 2 {
                    self.ops.push(Op::Stroke {
                        points: std::mem::take(&mut run),
                        closed: false,
                        width,
                        cap: LineCap::Butt,
                        color,
                        dash,
                    });
                } else {
                    run.clear();
                }
                continue;
            }
            if len == 0.0 {
                continue;
            }
            if run.is_empty() {
                run.push(a);
            }
            run.push(b);
        }
        if run.len() >= 2 {
            self.ops.push(Op::Stroke {
                points: run,
                closed: false,
                width,
                cap: LineCap::Butt,
                color,
                dash,
            });
        }
    }

    /// `m` centred on `center`.
    pub(crate) fn label(
        &mut self,
        m: &Measured,
        center: [f32; 2],
        font: TextStyle,
        color: Color,
        align: Align,
    ) {
        if m.text.is_empty() {
            return;
        }
        let at = [center[0] - m.size[0] / 2.0, center[1] - m.size[1] / 2.0];
        self.label_at(m, at, font, color, align);
    }

    pub(crate) fn label_at(
        &mut self,
        m: &Measured,
        at: [f32; 2],
        font: TextStyle,
        color: Color,
        align: Align,
    ) {
        if !m.text.is_empty() {
            self.labels.push(Label {
                text: m.text.clone(),
                code: m.code.clone(),
                at,
                size: m.size,
                font: sanitize_font(font),
                color,
                wrap: m.wrap,
                align,
            });
        }
    }

    /// Draws `other` over this.
    pub(crate) fn append(&mut self, other: Canvas) {
        let (base, shift) = (self.ops.len(), self.labels.len());
        self.marks.push((base, shift, None));
        self.marks.extend(
            other
                .marks
                .into_iter()
                .map(|(o, l, p)| (o + base, l + shift, p)),
        );
        self.op_paths
            .extend(other.op_paths.into_iter().map(|(i, o, s)| (i + base, o, s)));
        self.routes.extend(other.routes.into_iter().map(|(i, cut, ink)| (i + base, cut, ink)));
        self.ops.extend(other.ops);
        self.labels.extend(other.labels);
        self.traces.extend(other.traces.into_iter().map(|t| Trace {
            label: t.label.map(|(i, g)| (i + shift, g)),
            ..t
        }));
    }

    /// The bounding box of everything drawn: `[x0, y0, x1, y1]`.
    fn bounds(&self) -> [f32; 4] {
        let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        let mut add = |p: [f32; 2], r: f32| {
            b = [
                b[0].min(p[0] - r),
                b[1].min(p[1] - r),
                b[2].max(p[0] + r),
                b[3].max(p[1] + r),
            ];
        };
        for op in &self.ops {
            match op {
                Op::Fill(points, _) => points.iter().for_each(|&p| add(p, 0.0)),
                Op::Stroke { points, width, .. } => {
                    points.iter().for_each(|&p| add(p, width / 2.0))
                }
            }
        }
        for l in &self.labels {
            add(l.at, 0.0);
            add([l.at[0] + l.size[0], l.at[1] + l.size[1]], 0.0);
        }
        if b[0] > b[2] { [0.0; 4] } else { b }
    }

    pub(crate) fn width(&self) -> f32 {
        let b = self.bounds();
        b[2] - b[0]
    }

    /// What [`Self::finish`] draws: the bounds, from no further in than a streaming build's
    /// last corner ([`crate::layout::steady::origin`]).
    fn drawn(&self) -> [f32; 4] {
        let b = self.bounds();
        let [left, top] = crate::layout::steady::origin(b, self.turned);
        [left, top, b[2], b[3]]
    }

    pub(crate) fn finish_fit(self, paint: &DiagramStyle) -> Option<Scene> {
        let b = self.drawn();
        let scale = fit(b[2] - b[0], paint);
        self.finish(scale, paint)
    }

    pub(crate) fn finish(mut self, scale: f32, paint: &DiagramStyle) -> Option<Scene> {
        let scale = if scale.is_finite() { scale.max(MIN_FIT_SCALE) } else { 1.0 };
        if self.ops.is_empty() && self.labels.is_empty() {
            return None;
        }
        ink::flatten(&mut self.ops, &mut self.traces, paint.surface);
        let pill = code_pill(paint);
        let b = self.drawn();
        // Store full-size drawing; Scene::el fits each destination before animating it.
        // Labels scale without changing font metrics. Lines scale with everything else, as an
        // SVG's do: a floor here would be baked into the full-size drawing, so a diagram shrunk
        // far to fit would draw fat lines once something magnifies it again.
        let pad = 1.0 / scale;
        let map = |p: [f32; 2]| [p[0] - b[0] + pad, p[1] - b[1] + pad];
        let analytic = paint.analytic_fills.then_some(paint.path_budget);
        let (pieces, label_keys, hovers) = if SVG_ONLY.with(std::cell::Cell::get) {
            (Vec::new(), Vec::new(), Vec::new())
        } else {
            let hover_budget = std::cell::Cell::new(MAX_SCENE_DASH_STEPS);
            let paint = |shape: Shape, op: &Op| match op {
                Op::Fill(points, color) => {
                    shape.fill(points.iter().map(|&p| map(p)).collect::<Vec<_>>(), *color)
                }
                op @ Op::Stroke { .. } => {
                    let mut rem = hover_budget.get();
                    let out = push_stroke(shape, op, &map, &mut rem);
                    hover_budget.set(rem);
                    out
                }
            };
            let (pieces, label_keys) = pieces(&self, map, analytic);
            let hovers = self.hovers(map, paint);
            (pieces, label_keys, hovers)
        };
        let labels = self
            .labels
            .into_iter()
            .map(|l| Label { at: map(l.at), ..l })
            .collect();
        let full = [b[2] - b[0] + 2.0 * pad, b[3] - b[1] + 2.0 * pad];
        let size = [full[0] * scale, full[1] * scale];
        let lit = self.hover.map_or(Color::TRANSPARENT, |h| h.1);
        Some(Scene {
            turned: self.turned,
            pill,
            title: None,
            title_size: None,
            size,
            full,
            scale,
            pieces,
            labels,
            label_keys,
            hovers,
            lit,
            ops: self.ops,
            ops_offset: [pad - b[0], pad - b[1]],
        })
    }
}

/// What code inside a prose label sits on: a faint wash of the text colour.
pub(crate) fn code_pill(paint: &DiagramStyle) -> Color {
    paint.text.alpha(if paint.surface.to_oklab()[0] < 0.5 {
        0.09
    } else {
        0.07
    })
}
