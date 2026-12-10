//! Vector canvas, text measurement, geometry primitives and scene assembly for [`crate::render`].

pub(crate) mod code;
pub(crate) mod curves;
pub(crate) mod drawing;
pub(crate) mod hover;
mod ink;
pub(crate) mod parts;
pub(crate) mod scenes;
pub(crate) mod shape;
pub(crate) mod svg;

use rune::{Align, Color, El, LineCap, Shape, TextHighlight, TextStyle, Transition, canvas, col, el, text};

use crate::DiagramStyle;
use hover::{Hover, Spot, Trace};
use parts::{LabelKey, Mark, Names, Piece, pieces};

/// The card's padding on each side.
pub(crate) const CARD_PAD: f32 = 16.0;

type Marks<'a> = Option<&'a dyn Fn(&str) -> Vec<TextHighlight>>;

fn marked(el: El, key: &str, marks: Marks<'_>) -> El {
    if let Some(paint) = marks { el.text_highlights(paint(key)) } else { el }
}

/// The widest a diagram's drawing can be for its card to fit `paint.max_width`.
pub(crate) fn room(paint: &DiagramStyle) -> f32 {
    paint.max_width - 2.0 * CARD_PAD - 2.0
}

/// How much a canvas `width` points wide is drawn at to fit its card in `paint.max_width`, down
/// to `paint.min_scale`.
fn fit(width: f32, paint: &DiagramStyle) -> f32 {
    if width <= room(paint) { 1.0 } else { (room(paint) / width).max(paint.min_scale.clamp(0.0, 1.0)) }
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
    if m.wrap && m.code.whole { measure_wrap(s, font, CODE_WRAP) } else { m }
}

pub(crate) fn measure_wrap(s: &str, font: TextStyle, max_w: f32) -> Measured {
    if s.is_empty() {
        return Measured::default();
    }
    let (text, code) = code::split(s);
    let spans = code.spans(font, None);
    let (w, h) = rune::text::measure(&text, &spans, font, None);
    if w <= max_w {
        return Measured { text, size: [w, h], wrap: false, code };
    }
    let (w, h) = rune::text::measure(&text, &spans, font, Some(max_w));
    Measured { text, size: [w, h], wrap: true, code }
}

/// [`measure`], wrapped to the narrowest width that takes as few lines, so the lines come out
/// even and none is a lone word.
pub(crate) fn measure_balanced(s: &str, font: TextStyle) -> Measured {
    let mut m = measure(s, font);
    // Code breaks where its line runs out, as an editor wraps it, not into even lines.
    if !m.wrap || m.code.whole {
        return m;
    }
    let spans = m.code.spans(font, None);
    let (mut lo, mut hi) = (0.0, m.size[0]);
    while hi - lo > 1.0 {
        let mid = (lo + hi) / 2.0;
        let (w, h) = rune::text::measure(&m.text, &spans, font, Some(mid));
        if h > m.size[1] + 0.5 {
            lo = mid;
        } else {
            (hi, m.size[0]) = (mid, w);
        }
    }
    m
}

/// Straight-alpha `top` composited over `bottom` in linear sRGB.
pub(crate) fn over_color(top: Color, bottom: Color) -> Color {
    let a = top.a + bottom.a * (1.0 - top.a);
    if a <= 1e-6 {
        return Color::TRANSPARENT;
    }
    let m = |t: f32, b: f32| (t * top.a + b * bottom.a * (1.0 - top.a)) / a;
    Color { r: m(top.r, bottom.r), g: m(top.g, bottom.g), b: m(top.b, bottom.b), a }
}

/// The outline of a group (a subgraph, a block group, a participant box): the nodes' outline,
/// quieter, so a group reads as a region behind its nodes rather than another node.
pub(crate) fn group_border(paint: &crate::DiagramStyle) -> Color {
    paint.node_border.alpha(paint.node_border.a * 0.7)
}

#[derive(Clone)]
pub(crate) enum Op {
    Fill(Vec<[f32; 2]>, Color),
    Stroke { points: Vec<[f32; 2]>, closed: bool, width: f32, cap: LineCap, color: Color },
}

pub(crate) struct Label {
    pub text: String,
    pub code: code::Code,
    pub at: [f32; 2],
    pub size: [f32; 2],
    pub font: TextStyle,
    pub color: Color,
    pub wrap: bool,
    pub align: Align,
}

/// Drawing in a diagram's own points; [`Canvas::finish`] moves it to the origin and scales it.
#[derive(Default)]
pub(crate) struct Canvas {
    pub(crate) ops: Vec<Op>,
    /// Preserved exact Bézier/polygon specs for opt-in analytic fills, sorted by index in `ops`
    /// (empty / 0 B unless `DiagramStyle::analytic_fills` is enabled).
    pub(crate) op_paths: Vec<(usize, [f32; 2], rune::shape::DiagramPathSpec)>,
    pub(crate) labels: Vec<Label>,
    /// Per node: its outline, where hovering it lights up its traces (empty when not drawn).
    pub(crate) regions: Vec<Vec<[f32; 2]>>,
    /// Per edge: its ends and its drawing in the hover colour.
    pub(crate) traces: Vec<Trace>,
    pub(crate) hover: Option<(Hover, Color)>,
    /// Where each node, edge and frame's drawing starts ([`Canvas::part`]), and their names.
    pub(crate) marks: Vec<Mark>,
    pub(crate) names: Names,
    /// A horizontal diagram turned vertical to fit: its edges are keyed apart from the
    /// horizontal ones'.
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
            self.ops.push(Op::Stroke { points, closed, width, cap: LineCap::Round, color });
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
        path: Option<([f32; 2], rune::shape::DiagramPathSpec)>,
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
        path: Option<([f32; 2], rune::shape::DiagramPathSpec)>,
        fill: Color,
        border: Color,
        width: f32,
    ) {
        self.fill_with_path(points.clone(), path, fill);
        self.stroke(points, true, width, border);
    }

    /// Preserved exact curve spec attached to `self.ops[idx]`, if any.
    pub(crate) fn op_path(&self, idx: usize) -> Option<([f32; 2], &rune::shape::DiagramPathSpec)> {
        let pos = self.op_paths.binary_search_by_key(&idx, |e| e.0).ok()?;
        let (_, origin, spec) = &self.op_paths[pos];
        Some((*origin, spec))
    }

    pub(crate) fn dashed(&mut self, points: &[[f32; 2]], width: f32, color: Color, on: f32, off: f32) {
        let mut dash: Vec<[f32; 2]> = Vec::new();
        let mut drawing = true;
        let mut left = on;
        // Bounded so a huge or non-finite length (where `t += step` stops advancing) can't spin.
        let mut budget = 20_000usize;
        for w in points.windows(2) {
            let (a, b) = (w[0], w[1]);
            let len = dist(a, b);
            if !len.is_finite() {
                continue;
            }
            let mut t = 0.0;
            while t < len {
                let Some(rest) = budget.checked_sub(1) else { return };
                budget = rest;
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
                        self.ops.push(Op::Stroke { points: std::mem::take(&mut dash), closed: false, width, cap: LineCap::Butt, color });
                    }
                    dash.clear();
                    drawing = !drawing;
                    left = if drawing { on } else { off };
                }
            }
        }
        if dash.len() >= 2 {
            self.ops.push(Op::Stroke { points: dash, closed: false, width, cap: LineCap::Butt, color });
        }
    }

    /// `m` centred on `center`.
    pub(crate) fn label(&mut self, m: &Measured, center: [f32; 2], font: TextStyle, color: Color, align: Align) {
        if m.text.is_empty() {
            return;
        }
        let at = [center[0] - m.size[0] / 2.0, center[1] - m.size[1] / 2.0];
        self.label_at(m, at, font, color, align);
    }

    pub(crate) fn label_at(&mut self, m: &Measured, at: [f32; 2], font: TextStyle, color: Color, align: Align) {
        if !m.text.is_empty() {
            self.labels.push(Label { text: m.text.clone(), code: m.code.clone(), at, size: m.size, font, color, wrap: m.wrap, align });
        }
    }

    /// Draws `other` over this.
    pub(crate) fn append(&mut self, other: Canvas) {
        let (base, shift) = (self.ops.len(), self.labels.len());
        self.marks.push((base, shift, None));
        self.marks.extend(other.marks.into_iter().map(|(o, l, p)| (o + base, l + shift, p)));
        self.op_paths.extend(other.op_paths.into_iter().map(|(i, o, s)| (i + base, o, s)));
        self.ops.extend(other.ops);
        self.labels.extend(other.labels);
        self.traces.extend(other.traces.into_iter().map(|t| Trace { label: t.label.map(|(i, g)| (i + shift, g)), ..t }));
    }

    /// The bounding box of everything drawn: `[x0, y0, x1, y1]`.
    fn bounds(&self) -> [f32; 4] {
        let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        let mut add = |p: [f32; 2], r: f32| {
            b = [b[0].min(p[0] - r), b[1].min(p[1] - r), b[2].max(p[0] + r), b[3].max(p[1] + r)];
        };
        for op in &self.ops {
            match op {
                Op::Fill(points, _) => points.iter().for_each(|&p| add(p, 0.0)),
                Op::Stroke { points, width, .. } => points.iter().for_each(|&p| add(p, width / 2.0)),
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
        let paint = |shape: Shape, op: &Op| match op {
            Op::Fill(points, color) => shape.fill(points.iter().map(|&p| map(p)).collect::<Vec<_>>(), *color),
            Op::Stroke { points, closed, width, cap, color } => {
                shape.stroke_with(points.iter().map(|&p| map(p)).collect::<Vec<_>>(), *closed, *width, *cap, *color)
            }
        };
        let (pieces, label_keys) = pieces(&self, map, analytic);
        let hovers = self.hovers(map, paint);
        let labels = self.labels.into_iter().map(|l| Label { at: map(l.at), ..l }).collect();
        let full = [b[2] - b[0] + 2.0 * pad, b[3] - b[1] + 2.0 * pad];
        let size = [full[0] * scale, full[1] * scale];
        let lit = self.hover.map_or(Color::TRANSPARENT, |h| h.1);
        Some(Scene {
            pill,
            title: None,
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

/// A laid-out diagram, drawn the same way every build.
pub(crate) struct Scene {
    pub(crate) title: Option<String>,
    /// The size it's drawn at: [`Self::full`] times [`Self::scale`].
    pub(crate) size: [f32; 2],
    /// The size its pieces, labels and hovers are laid out in, before it shrinks to fit.
    pub(crate) full: [f32; 2],
    /// How much it shrinks to fit the room it has.
    pub(crate) scale: f32,
    /// Each node, edge and frame's drawing, and the rest, in drawing order.
    pub(crate) pieces: Vec<Piece>,
    pub(crate) labels: Vec<Label>,
    pub(crate) label_keys: Vec<LabelKey>,
    /// The hover groups over edges, edge labels and nodes, and what each lights up.
    pub(crate) hovers: Vec<Spot>,
    /// The hover colour.
    lit: Color,
    /// What code inside a prose label sits on.
    pill: Color,
    /// What the pieces draw, in the diagram's own points.
    pub(crate) ops: Vec<Op>,
    /// Translation from `ops` coordinates into `0..full` coordinates.
    pub(crate) ops_offset: [f32; 2],
}

impl Scene {
    pub(crate) fn with_title(mut self, title: Option<String>) -> Self {
        if let Some(t) = title.filter(|t| !t.trim().is_empty()) {
            self.title = Some(t);
        }
        self
    }

    /// The diagram card. `streaming`: its source is still arriving, so each node, edge and frame
    /// new since the last build comes in on its own ([`parts::Kind::enter`]); otherwise
    /// everything shows the frame it mounts.
    pub(crate) fn el(&self, paint: &DiagramStyle, streaming: bool) -> El {
        let still = |t: Transition| if streaming { t } else { Transition::none() };
        let mut card = col()
            .w_full()
            .items_center()
            .padding(CARD_PAD)
            .radius(6.0)
            .fill(paint.surface)
            .border(0.5, paint.surface_border)
            .clip_rounded(6.0)
            .animate_layout()
            .transition(still(Transition::opacity()));
        if self.size[0] > room(paint) + 0.5 {
            // Shrunk as far as `min_scale` lets it and still too wide: its sides fade out under
            // the card's padding rather than stopping at a hard edge.
            card = card.clip_fade(CARD_PAD, 0.0, CARD_PAD, 0.0);
        }
        if let Some(title) = self.title_el(paint, streaming, None) {
            card = card.gap(TITLE_GAP).child(title);
        }
        card.child(self.diagram_el(streaming, None))
    }

    /// The title and drawing without the card around them, and the size they take.
    pub(crate) fn drawing(&self, paint: &DiagramStyle, marks: Marks<'_>) -> (El, [f32; 2]) {
        let mut size = self.size;
        let mut out = col().items_center();
        if let Some(title) = self.title_el(paint, false, marks) {
            let t = measure(self.title.as_deref().unwrap_or_default(), title_font(paint)).size;
            size = [size[0].max(t[0] + 2.0), size[1] + t[1] + TITLE_GAP];
            out = out.gap(TITLE_GAP).child(title);
        }
        (out.child(self.diagram_el(false, marks)), size)
    }

    fn title_el(&self, paint: &DiagramStyle, streaming: bool, marks: Marks<'_>) -> Option<El> {
        let still = if streaming { Transition::opacity() } else { Transition::none() };
        self.title.as_ref().map(|title| marked(text(title.clone()).key("title").font(title_font(paint)).color(paint.text).transition(still), "title", marks))
    }

    fn diagram_el(&self, streaming: bool, marks: Marks<'_>) -> El {
        let [w, h] = self.full;
        let still = |t: Transition| if streaming { t } else { Transition::none() };
        // Fit destinations before springing them. Multiplying a springing canvas size by a
        // second, shrinking scale spring makes edges overshoot and reverse between updates.
        let scale = self.scale;
        let mut body = el().key("fit").absolute(0.0, 0.0).size(self.size[0], self.size[1]).transition(Transition::none());
        for p in &self.pieces {
            // Shapes and lines draw what the labels and the figure's description say.
            body = body.child(p.el(streaming, scale).a11y_hidden());
        }
        let label = |l: &Label, color: Color| {
            // A point of slack so rounding never breaks a measured line.
            let mut t = text(l.text.clone()).font(l.font).color(color).align(l.align).w(l.size[0] + 2.0);
            if !l.code.is_empty() {
                t = t.spans(l.code.spans(l.font, Some(self.pill))).span_radius(3.0);
            }
            if l.wrap { t.wrap() } else { t }
        };
        // Labels and hover groups are placed by offset, as pieces are ([`Piece::el`]).
        for (l, (key, kind)) in self.labels.iter().zip(&self.label_keys) {
            let (enter, delay) = kind.map_or((Transition::opacity(), 0.0), |k| k.label_enter());
            let mut t = marked(label(l, l.color), key, marks).absolute(0.0, 0.0).offset((l.at[0] - 1.0) * scale, l.at[1] * scale).origin(0.0, 0.0).scale(scale).key(key.clone()).transition(still(enter));
            if streaming && delay > 0.0 {
                t = t.enter_delay(delay);
            }
            body = body.child(t);
        }
        // Over the labels, so a lit label's backing covers the one it lights. Unlit until
        // hovered, so they never animate in and their drawing moves at once. One a streaming
        // rebuild drops fades out, unseen, rather than cutting.
        for s in &self.hovers {
            let r = s.rect;
            let mut glow = el()
                .absolute(-r[0] * scale, -r[1] * scale)
                .size(w, h)
                .origin(0.0, 0.0)
                .scale(scale)
                .group_opacity(0.0, 1.0)
                .instant_changes()
                .transition(Transition::none())
                .child(canvas(s.lit.clone()).key("lit").absolute(0.0, 0.0).size(w, h).transition(Transition::none()));
            for &i in &s.labels {
                if let Some(l) = self.labels.get(i) {
                    let t = marked(label(l, self.lit), &self.label_keys[i].0, marks);
                    glow = glow.child(t.absolute(l.at[0] - 1.0, l.at[1]).key(format!("t{i}")).transition(Transition::none()));
                }
            }
            let exit = if streaming { Transition { insertion: rune::Effect::IDENTITY, ..Transition::opacity() } } else { Transition::none() };
            body = body.child(el().key(s.key.clone()).absolute(0.0, 0.0).offset(r[0] * scale, r[1] * scale).size(r[2] * scale, r[3] * scale).hover_group().transition(exit).child(glow).a11y_hidden());
        }
        el().key("diagram").size(self.size[0], self.size[1]).transition(still(Transition::opacity())).child(body)
    }
}

/// What code inside a prose label sits on: a faint wash of the text colour.
pub(crate) fn code_pill(paint: &DiagramStyle) -> Color {
    paint.text.alpha(if paint.surface.to_oklab()[0] < 0.5 { 0.09 } else { 0.07 })
}

/// Points between a diagram's title and its drawing.
pub(crate) const TITLE_GAP: f32 = 12.0;

pub(crate) fn title_font(paint: &DiagramStyle) -> TextStyle {
    TextStyle { size: paint.font.size + 1.0, line_height: paint.font.line_height + 2.0, weight: 600.0, ..paint.font }
}

pub(crate) fn dist(a: [f32; 2], b: [f32; 2]) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    (dx * dx + dy * dy).sqrt()
}

pub(crate) fn lerp(a: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

/// The point at `t` along the cubic from `a` to `b` with controls `c1` and `c2`.
pub(crate) fn bezier(a: [f32; 2], c1: [f32; 2], c2: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    let u = 1.0 - t;
    let (k0, k1, k2, k3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
    [k0 * a[0] + k1 * c1[0] + k2 * c2[0] + k3 * b[0], k0 * a[1] + k1 * c1[1] + k2 * c2[1] + k3 * b[1]]
}

/// Whether `p` is inside the polygon `poly` (even-odd rule); `false` for an empty polygon.
pub(crate) fn contains_polygon(poly: &[[f32; 2]], p: [f32; 2]) -> bool {
    let mut odd = false;
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < a[0] + (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) {
            odd = !odd;
        }
    }
    odd
}

pub(crate) fn unit(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    let d = dist(a, b).max(1e-6);
    [(b[0] - a[0]) / d, (b[1] - a[1]) / d]
}

/// A rectangle with corners of radius `r`, as a polygon.
pub(crate) fn rounded_rect(x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> Vec<[f32; 2]> {
    let r = r.min((x1 - x0) / 2.0).min((y1 - y0) / 2.0).max(0.0);
    if r < 0.5 {
        return vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
    }
    let steps = 6;
    let mut pts = Vec::with_capacity(4 * (steps + 1));
    let corners = [([x1 - r, y0 + r], -90.0f32), ([x1 - r, y1 - r], 0.0), ([x0 + r, y1 - r], 90.0), ([x0 + r, y0 + r], 180.0)];
    for (c, start) in corners {
        for i in 0..=steps {
            let a = (start + 90.0 * i as f32 / steps as f32).to_radians();
            let (sin, cos) = a.sin_cos();
            pts.push([c[0] + r * cos, c[1] + r * sin]);
        }
    }
    pts
}

/// An ellipse's arc from `a0` to `a1` degrees (clockwise on screen), as points.
pub(crate) fn arc(c: [f32; 2], rx: f32, ry: f32, a0: f32, a1: f32, steps: usize) -> Vec<[f32; 2]> {
    (0..=steps)
        .map(|i| {
            let a = (a0 + (a1 - a0) * i as f32 / steps as f32).to_radians();
            let (sin, cos) = a.sin_cos();
            [c[0] + rx * cos, c[1] + ry * sin]
        })
        .collect()
}

pub(crate) fn ellipse(c: [f32; 2], rx: f32, ry: f32) -> Vec<[f32; 2]> {
    let mut pts = arc(c, rx, ry, 0.0, 360.0, 48);
    pts.pop();
    pts
}

/// A filled arrowhead with its tip at `tip`, pointing along `dir` (a unit vector).
pub(crate) fn arrowhead(tip: [f32; 2], dir: [f32; 2], len: f32, width: f32) -> Vec<[f32; 2]> {
    let base = [tip[0] - dir[0] * len, tip[1] - dir[1] * len];
    let n = [-dir[1] * width / 2.0, dir[0] * width / 2.0];
    vec![tip, [base[0] + n[0], base[1] + n[1]], [base[0] - n[0], base[1] - n[1]]]
}

/// A diamond head (for UML composition and aggregation) with its tip at `tip`, along `dir`.
pub(crate) fn diamond_head(tip: [f32; 2], dir: [f32; 2], len: f32, width: f32) -> Vec<[f32; 2]> {
    let mid = [tip[0] - dir[0] * len / 2.0, tip[1] - dir[1] * len / 2.0];
    let tail = [tip[0] - dir[0] * len, tip[1] - dir[1] * len];
    let n = [-dir[1] * width / 2.0, dir[0] * width / 2.0];
    vec![tip, [mid[0] + n[0], mid[1] + n[1]], tail, [mid[0] - n[0], mid[1] - n[1]]]
}

/// A smooth curve through `pts` (Catmull-Rom, as flattened cubics).
pub(crate) fn smooth(pts: &[[f32; 2]]) -> Vec<[f32; 2]> {
    if pts.len() < 3 {
        return pts.to_vec();
    }
    let n = pts.len();
    let tangent = |i: usize| {
        let (a, b) = if i == 0 {
            (pts[0], pts[1])
        } else if i == n - 1 {
            (pts[n - 2], pts[n - 1])
        } else {
            (pts[i - 1], pts[i + 1])
        };
        let k = if i == 0 || i == n - 1 { 1.0 } else { 0.5 };
        [(b[0] - a[0]) * k, (b[1] - a[1]) * k]
    };
    let mut out = vec![pts[0]];
    for i in 0..n - 1 {
        let (a, b) = (pts[i], pts[i + 1]);
        let (ta, tb) = (tangent(i), tangent(i + 1));
        let c1 = [a[0] + ta[0] / 3.0, a[1] + ta[1] / 3.0];
        let c2 = [b[0] - tb[0] / 3.0, b[1] - tb[1] / 3.0];
        let steps = ((dist(a, c1) + dist(c1, c2) + dist(c2, b)) / 4.0).ceil().clamp(2.0, 48.0) as usize;
        for s in 1..=steps {
            out.push(bezier(a, c1, c2, b, s as f32 / steps as f32));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{bezier, contains_polygon};

    #[test]
    fn an_empty_polygon_contains_nothing() {
        assert!(!contains_polygon(&[], [0.0, 0.0]));
        assert!(!contains_polygon(&[[0.0, 0.0]], [0.0, 0.0]), "a single point has no area");
    }

    #[test]
    fn polygon_membership_follows_the_even_odd_rule() {
        let square = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
        assert!(contains_polygon(&square, [5.0, 5.0]));
        assert!(!contains_polygon(&square, [15.0, 5.0]));
        assert!(!contains_polygon(&square, [-1.0, 5.0]));
        let ell = [[0.0, 0.0], [6.0, 0.0], [6.0, 2.0], [2.0, 2.0], [2.0, 6.0], [0.0, 6.0]];
        assert!(contains_polygon(&ell, [1.0, 1.0]));
        assert!(!contains_polygon(&ell, [4.0, 4.0]), "the notch is outside");
    }

    #[test]
    fn a_cubic_hits_its_ends_and_midpoint() {
        let (a, c1, c2, b) = ([0.0, 0.0], [0.0, 4.0], [10.0, 6.0], [10.0, 10.0]);
        assert_eq!(bezier(a, c1, c2, b, 0.0), a);
        assert_eq!(bezier(a, c1, c2, b, 1.0), b);
        assert_eq!(bezier(a, c1, c2, b, 0.5), [5.0, 5.0]);
    }
}
