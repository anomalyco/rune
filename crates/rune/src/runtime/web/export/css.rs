//! CSS for an exported element: its Taffy style as flexbox, its paint and its text.

use std::fmt::Write;

use taffy::geometry::Line;
use taffy::style::{
    CompactLength, Display, FlexDirection, FlexWrap, GridAutoFlow, GridPlacement, GridTemplateComponent, Overflow, Position, RepetitionCount,
    Style, TrackSizingFunction,
};

use super::escape;
use crate::color::Color;
use crate::el::{GradientGeometry, RadialGradient, TextSpec, Visual};

pub(super) type Decls = Vec<(&'static str, String)>;

fn num(v: f32) -> String {
    let r = (v * 100.0).round() / 100.0;
    if r == r.trunc() { format!("{}", r as i64) } else { format!("{r}") }
}

/// Formats a flex factor so small positive weights (e.g. `0.001`) stay non-zero in CSS rather
/// than rounding to `0` and disabling flexing.
fn flex_num(v: f32) -> String {
    if v > 0.0 && v < 0.01 { format!("{v}") } else { num(v) }
}

pub(super) fn px(v: f32) -> String {
    if v == 0.0 { "0".into() } else { format!("{}px", num(v)) }
}

/// A length, percentage, `auto` or `fit-content`; `None` for what CSS can't take as is (calc, fr).
pub(super) fn len(raw: CompactLength) -> Option<String> {
    match raw.tag() {
        CompactLength::LENGTH_TAG => Some(px(raw.value())),
        CompactLength::PERCENT_TAG => Some(format!("{}%", num(raw.value() * 100.0))),
        CompactLength::AUTO_TAG => Some("auto".into()),
        CompactLength::FIT_CONTENT_KEYWORD_TAG => Some("fit-content".into()),
        _ => None,
    }
}

fn track_len(raw: CompactLength) -> Option<String> {
    match raw.tag() {
        CompactLength::FR_TAG => Some(format!("{}fr", num(raw.value()))),
        CompactLength::MIN_CONTENT_TAG => Some("min-content".into()),
        CompactLength::MAX_CONTENT_TAG => Some("max-content".into()),
        CompactLength::FIT_CONTENT_PX_TAG => Some(format!("fit-content({})", px(raw.value()))),
        CompactLength::FIT_CONTENT_PERCENT_TAG => Some(format!("fit-content({}%)", num(raw.value() * 100.0))),
        _ => len(raw),
    }
}

fn track(t: TrackSizingFunction) -> Option<String> {
    let (min, max) = (t.min.into_raw(), t.max.into_raw());
    if min == max {
        track_len(min)
    } else if min.tag() == CompactLength::AUTO_TAG
        && matches!(
            max.tag(),
            CompactLength::FR_TAG
                | CompactLength::FIT_CONTENT_PX_TAG
                | CompactLength::FIT_CONTENT_PERCENT_TAG
        )
    {
        track_len(max)
    } else {
        Some(format!("minmax({},{})", track_len(min)?, track_len(max)?))
    }
}

fn grid_tracks<S: taffy::CheapCloneStr>(list: &[GridTemplateComponent<S>]) -> Option<String> {
    if list.is_empty() { return None; }
    let mut parts = Vec::with_capacity(list.len());
    for c in list {
        match c {
            GridTemplateComponent::Single(t) => parts.push(track(*t)?),
            GridTemplateComponent::Repeat(r) => {
                let count = match r.count {
                    RepetitionCount::Count(n) => n.to_string(),
                    RepetitionCount::AutoFill => "auto-fill".into(),
                    RepetitionCount::AutoFit => "auto-fit".into(),
                };
                let mut tracks = Vec::with_capacity(r.tracks.len());
                for t in &r.tracks { tracks.push(track(*t)?); }
                if tracks.is_empty() { return None; }
                parts.push(format!("repeat({count},{})", tracks.join(" ")));
            }
        }
    }
    Some(parts.join(" "))
}

/// A Rust variant name in CSS's spelling: `SpaceBetween` to `space-between`.
fn kebab(debug: String) -> String {
    let mut out = String::new();
    for (k, c) in debug.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if k > 0 { out.push('-'); }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

pub(super) fn color(c: Color) -> String {
    let hex = c.hex();
    match hex.strip_suffix("ff") {
        Some(opaque) => opaque.to_owned(),
        None => hex,
    }
}

/// How the exported root sizes vertically in CSS (`Child` for non-root elements).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum RootBox {
    /// A non-root element: emit its authored width/height/min/max declarations.
    Child,
    /// A content-sized root (`fit_content_height`, `web_document`, or scrollable playground
    /// stage): fill width and grow vertically with content.
    FitHeight,
    /// A fixed-viewport window root: fill width and hold a definite height so `h_full` /
    /// percentage-height descendants resolve against the exported viewport height.
    FixedHeight(f32),
}

fn push_root_height_bound(d: &mut Decls, prop: &'static str, raw: CompactLength, viewport_h: f32) {
    match raw.tag() {
        CompactLength::LENGTH_TAG if raw.value().is_finite() => d.push((prop, px(raw.value().max(0.0)))),
        CompactLength::PERCENT_TAG if raw.value().is_finite() => d.push((prop, px((raw.value() * viewport_h).max(0.0)))),
        CompactLength::FIT_CONTENT_KEYWORD_TAG => d.push((prop, "fit-content".into())),
        _ => {}
    }
}

/// The element's box: what differs from a Rune element's defaults, which the page's base rule
/// (`display: flex; position: relative; box-sizing: border-box`) already sets.
pub(super) fn layout(s: &Style, root_box: RootBox) -> Decls {
    let mut d: Decls = Vec::new();
    let push_len = |d: &mut Decls, prop: &'static str, raw: CompactLength, default: &str| {
        if let Some(v) = len(raw).filter(|v| v != default) { d.push((prop, v)); }
    };
    match s.display {
        Display::Flex => {}
        Display::Grid => d.push(("display", "grid".into())),
        Display::None => d.push(("display", "none".into())),
        _ => d.push(("display", "block".into())),
    }
    if let Some(cols) = grid_tracks(&s.grid_template_columns) { d.push(("grid-template-columns", cols)); }
    if let Some(rows) = grid_tracks(&s.grid_template_rows) { d.push(("grid-template-rows", rows)); }
    match s.grid_auto_flow {
        GridAutoFlow::Row => {}
        GridAutoFlow::Column => d.push(("grid-auto-flow", "column".into())),
        GridAutoFlow::RowDense => d.push(("grid-auto-flow", "row dense".into())),
        GridAutoFlow::ColumnDense => d.push(("grid-auto-flow", "column dense".into())),
    }
    if let Some(v) = place(&s.grid_column) { d.push(("grid-column", v)); }
    if let Some(v) = place(&s.grid_row) { d.push(("grid-row", v)); }
    if s.flex_direction != FlexDirection::Row { d.push(("flex-direction", kebab(format!("{:?}", s.flex_direction)))); }
    if s.flex_wrap != FlexWrap::NoWrap { d.push(("flex-wrap", kebab(format!("{:?}", s.flex_wrap)))); }
    let align = |keyword: String, safe: bool| if safe { format!("safe {}", kebab(keyword)) } else { kebab(keyword) };
    let safe = |debug: String| debug == "Safe";
    if format!("{:?}", s.align_items.keyword) != "Normal" {
        d.push(("align-items", align(format!("{:?}", s.align_items.keyword), safe(format!("{:?}", s.align_items.safety)))));
    }
    if let Some(a) = s.align_self { d.push(("align-self", align(format!("{:?}", a.keyword), safe(format!("{:?}", a.safety))))); }
    if format!("{:?}", s.justify_content.keyword) != "Normal" {
        d.push(("justify-content", align(format!("{:?}", s.justify_content.keyword), safe(format!("{:?}", s.justify_content.safety)))));
    }
    if format!("{:?}", s.align_content.keyword) != "Normal" {
        d.push(("align-content", align(format!("{:?}", s.align_content.keyword), safe(format!("{:?}", s.align_content.safety)))));
    }
    if format!("{:?}", s.justify_items.keyword) != "Normal" {
        d.push(("justify-items", align(format!("{:?}", s.justify_items.keyword), safe(format!("{:?}", s.justify_items.safety)))));
    }
    if let Some(j) = s.justify_self { d.push(("justify-self", align(format!("{:?}", j.keyword), safe(format!("{:?}", j.safety))))); }
    push_len(&mut d, "row-gap", s.gap.height.into_raw(), "0");
    push_len(&mut d, "column-gap", s.gap.width.into_raw(), "0");
    if s.flex_grow != 0.0 { d.push(("flex-grow", flex_num(s.flex_grow))); }
    if s.flex_shrink != 1.0 { d.push(("flex-shrink", flex_num(s.flex_shrink))); }
    push_len(&mut d, "flex-basis", s.flex_basis.into_raw(), "auto");
    if matches!(s.position, Position::Absolute | Position::Fixed) {
        d.push(("position", "absolute".into()));
        push_len(&mut d, "left", s.inset.left.into_raw(), "auto");
        push_len(&mut d, "right", s.inset.right.into_raw(), "auto");
        push_len(&mut d, "top", s.inset.top.into_raw(), "auto");
        push_len(&mut d, "bottom", s.inset.bottom.into_raw(), "auto");
    }
    match root_box {
        RootBox::FitHeight => {
            // The root fills the page's width and grows with its content.
            d.push(("width", "100%".into()));
        }
        RootBox::FixedHeight(viewport_h) => {
            // A window root fills the page's width and holds a definite height from `--size` so
            // `h_full` / percentage-height descendants do not collapse to zero.
            d.push(("width", "100%".into()));
            let raw_h = s.size.height.into_raw();
            match raw_h.tag() {
                CompactLength::LENGTH_TAG if raw_h.value().is_finite() => {
                    d.push(("height", px(raw_h.value().max(0.0))));
                }
                CompactLength::PERCENT_TAG if raw_h.value().is_finite() => {
                    d.push(("height", px((raw_h.value() * viewport_h).max(0.0))));
                }
                CompactLength::FIT_CONTENT_KEYWORD_TAG => {
                    d.push(("height", "fit-content".into()));
                }
                _ => {
                    d.push(("height", px(viewport_h)));
                }
            }
            push_root_height_bound(&mut d, "min-height", s.min_size.height.into_raw(), viewport_h);
            push_root_height_bound(&mut d, "max-height", s.max_size.height.into_raw(), viewport_h);
        }
        RootBox::Child => {
            push_len(&mut d, "width", s.size.width.into_raw(), "auto");
            push_len(&mut d, "height", s.size.height.into_raw(), "auto");
            push_len(&mut d, "min-width", s.min_size.width.into_raw(), "auto");
            push_len(&mut d, "min-height", s.min_size.height.into_raw(), "auto");
            push_len(&mut d, "max-width", s.max_size.width.into_raw(), "auto");
            push_len(&mut d, "max-height", s.max_size.height.into_raw(), "auto");
        }
    }
    if let Some(r) = s.aspect_ratio { d.push(("aspect-ratio", num(r))); }
    let sides = |r: &taffy::geometry::Rect<CompactLength>| [r.top, r.right, r.bottom, r.left].map(len);
    let shorthand = |vals: [Option<String>; 4]| -> Option<String> {
        let v: Vec<String> = vals.into_iter().map(|v| v.unwrap_or_else(|| "0".into())).collect();
        if v.iter().all(|x| x == "0") { return None; }
        Some(if v[0] == v[2] && v[1] == v[3] {
            if v[0] == v[1] { v[0].clone() } else { format!("{} {}", v[0], v[1]) }
        } else {
            v.join(" ")
        })
    };
    let raw = |r: taffy::geometry::Rect<CompactLength>| r;
    let margin = raw(taffy::geometry::Rect {
        left: s.margin.left.into_raw(), right: s.margin.right.into_raw(), top: s.margin.top.into_raw(), bottom: s.margin.bottom.into_raw(),
    });
    let padding = raw(taffy::geometry::Rect {
        left: s.padding.left.into_raw(), right: s.padding.right.into_raw(), top: s.padding.top.into_raw(), bottom: s.padding.bottom.into_raw(),
    });
    let border = raw(taffy::geometry::Rect {
        left: s.border.left.into_raw(), right: s.border.right.into_raw(), top: s.border.top.into_raw(), bottom: s.border.bottom.into_raw(),
    });
    if let Some(v) = shorthand(sides(&margin)) { d.push(("margin", v)); }
    if let Some(v) = shorthand(sides(&padding)) { d.push(("padding", v)); }
    if let Some(v) = shorthand(sides(&border)) { d.push(("border-width", v)); }
    let overflow = |o: Overflow| match o {
        Overflow::Visible => None,
        Overflow::Clip => Some("clip"),
        Overflow::Hidden => Some("hidden"),
        Overflow::Scroll => Some("auto"),
    };
    if let Some(v) = overflow(s.overflow.x) { d.push(("overflow-x", v.into())); }
    if let Some(v) = overflow(s.overflow.y) { d.push(("overflow-y", v.into())); }
    d
}

/// A grid child's place in columns or rows (`El::grid_place`, `El::grid_cell`): `3 / span 2`.
fn place(l: &Line<GridPlacement>) -> Option<String> {
    match (&l.start, &l.end) {
        (GridPlacement::Line(a), GridPlacement::Span(n)) => Some(format!("{} / span {n}", a.as_i16())),
        (GridPlacement::Line(a), GridPlacement::Line(b)) => Some(format!("{} / {}", a.as_i16(), b.as_i16())),
        (GridPlacement::Line(a), GridPlacement::Auto) => Some(a.as_i16().to_string()),
        (GridPlacement::Span(n), GridPlacement::Auto) => Some(format!("span {n}")),
        _ => None,
    }
}

/// Fill, gradients, border, corners, shadows, opacity, blurs and soft clips, for an element
/// `size` points big.
pub(super) fn paint(v: &Visual, size: (f32, f32), reduced_transparency: bool, d: &mut Decls) {
    // Rune paints the fill, then gradients, then a wrapped/tiled image on top: CSS lists
    // background layers top first, with the colour last.
    let mut layers: Vec<String> = Vec::new();
    let mut wrapped_bg = false;
    if let Some(([rx, ry, rw, rh], wrap)) = v.cold.pixels_wrap
        && rw > 0.0 && rh > 0.0 && rx.is_finite() && ry.is_finite() && rw.is_finite() && rh.is_finite()
        && let Some(url) = v.cold.pixels.as_ref().and_then(|p| p.source_url())
    {
        let repeat = match wrap {
            crate::PixelsWrap::Repeat => "repeat",
            crate::PixelsWrap::Mirror | crate::PixelsWrap::Extend => "no-repeat",
        };
        let mut safe_url = String::with_capacity(url.len());
        for c in url.chars() {
            match c {
                '\\' => safe_url.push_str("\\\\"),
                '"' => safe_url.push_str("\\\""),
                '\n' | '\r' => {}
                c => safe_url.push(c),
            }
        }
        layers.push(format!("url(\"{safe_url}\") {} {} / {} {} {repeat}", px(rx), px(ry), px(rw), px(rh)));
        wrapped_bg = true;
    }
    if let Some(r) = v.cold.radial.as_deref() { layers.push(gradient(r, size)); }
    if let Some(g) = v.cold.gradient.as_deref() { layers.push(format!("linear-gradient({},{})", color(g[0]), color(g[1]))); }
    if v.fill.a > 0.0 { layers.push(color(v.fill)); }
    if !layers.is_empty() { d.push(("background", layers.join(","))); }
    if wrapped_bg && v.cold.image_filter == crate::ImageFilter::Nearest {
        d.push(("image-rendering", "pixelated".into()));
    }
    if let Some(clip) = v.cold.clip && !v.cold.clip_fade_while_moving { mask(v.cold.clip_axes.mask_fade(clip), if v.cold.clip_radius.is_some() { crate::el::ClipAxes::Both } else { v.cold.clip_axes }, d); }
    let r = v.radii();
    if r.iter().any(|&c| c > 0.0) {
        let value = if r.iter().all(|&c| c == r[0]) { px(r[0]) } else { r.map(px).join(" ") };
        d.push(("border-radius", value));
    }
    let laid_out_border = d.iter().any(|(p, _)| *p == "border-width");
    let mut shadows: Vec<String> = Vec::new();
    if v.border_width() > 0.0 && v.border().a > 0.0 {
        if laid_out_border {
            d.push(("border-style", "solid".into()));
            d.push(("border-color", color(v.border())));
        } else if let Some([t, r, b, l]) = v.cold.border_sides {
            for (x, y, w) in [(0.0, t, t), (-r, 0.0, r), (0.0, -b, b), (l, 0.0, l)] {
                if w > 0.0 { shadows.push(format!("inset {} {} 0 0 {}", px(x), px(y), color(v.border()))); }
            }
        } else {
            shadows.push(format!("inset 0 0 0 {} {}", px(v.border_width()), color(v.border())));
        }
    }
    for s in &v.cold.shadows {
        let inset = if s.inset { "inset " } else { "" };
        shadows.push(format!("{inset}{} {} {} {} {}", px(s.x), px(s.y), px(s.blur), px(s.spread), color(s.color)));
    }
    if !shadows.is_empty() { d.push(("box-shadow", shadows.join(","))); }
    let opacity = v.opacity * v.layer_opacity;
    if opacity < 0.999 { d.push(("opacity", num(opacity))); }
    if (v.cold.clip.is_some() || v.cold.clip_radius.is_some())
        && !d.iter().any(|(p, _)| p.starts_with("overflow"))
    {
        match if v.cold.clip_radius.is_some() { crate::el::ClipAxes::Both } else { v.cold.clip_axes } {
            crate::el::ClipAxes::Both => d.push(("overflow", "hidden".into())),
            crate::el::ClipAxes::X => { d.push(("overflow-x", "clip".into())); d.push(("overflow-y", "visible".into())); }
            crate::el::ClipAxes::Y => { d.push(("overflow-x", "visible".into())); d.push(("overflow-y", "clip".into())); }
        }
    }
    if v.cold.backdrop_blur > 0.0 && !reduced_transparency { d.push(("backdrop-filter", format!("blur({})", px(v.cold.backdrop_blur)))); }
    if v.blur > 0.0 { d.push(("filter", format!("blur({})", px(v.blur)))); }
    if v.cold.slant != 0.0 && size.0 > 0.0 && size.1 > 0.0 {
        let lean = (v.cold.slant.abs() * size.1).min(size.0);
        if lean > 0.0 {
            let l = px(lean);
            let poly = if v.cold.slant > 0.0 {
                format!("polygon({l} 0,100% 0,calc(100% - {l}) 100%,0 100%)")
            } else {
                format!("polygon(0 0,calc(100% - {l}) 0,100% 100%,{l} 100%)")
            };
            d.push(("clip-path", poly));
        }
    }
}

/// A radial gradient's radii as percentages of the box, so it scales with the box between the
/// widths the page was taken at.
fn gradient(r: &RadialGradient, (w, h): (f32, f32)) -> String {
    let stops: Vec<String> = r.stops.iter().map(|&(t, c)| format!("{} {}%", color(c), num(t * 100.0))).collect();
    match r.geometry {
        GradientGeometry::Radial { center, radius } => {
            let pct = |r: f32, side: f32| if side > 0.0 { format!("{}%", num(r / side * 100.0)) } else { px(r) };
            format!("radial-gradient({} {} at {}% {}%,{})", pct(radius[0], w), pct(radius[1], h),
                num(center[0] * 100.0), num(center[1] * 100.0), stops.join(","))
        }
        GradientGeometry::Linear { angle } => format!("linear-gradient({}deg,{})", num(angle.to_degrees()), stops.join(",")),
        GradientGeometry::Conic { center, from_angle } => format!(
            "conic-gradient(from {}rad at {}% {}%,{})",
            num(from_angle),
            num(center[0] * 100.0),
            num(center[1] * 100.0),
            stops.join(","),
        ),
    }
}

/// A soft clip as a mask: one ramp per axis, intersected. Rune eases a positive width and ramps a
/// negative one linearly; CSS ramps both, which meet at the middle of the fade.
fn mask([l, t, r, b]: [f32; 4], axes: crate::el::ClipAxes, d: &mut Decls) {
    let ramp = |to: &str, a: f32, z: f32| -> Option<String> {
        if a == 0.0 && z == 0.0 { return None; }
        let side = |w: f32, from_end: bool| -> Vec<String> {
            let at = |p: f32| if from_end { format!("calc(100% - {})", px(p)) } else { px(p) };
            let edge = if from_end { "100%" } else { "0" };
            let mut s = vec![format!("transparent {edge}"), format!("#000 {}", at(w.abs()))];
            if from_end { s.reverse(); }
            s
        };
        let mut stops = if a != 0.0 { side(a, false) } else { vec!["#000 0".to_owned()] };
        stops.extend(if z != 0.0 { side(z, true) } else { vec!["#000 100%".to_owned()] });
        Some(format!("linear-gradient(to {to},{})", stops.join(",")))
    };
    let layers: Vec<String> = [ramp("right", l, r), ramp("bottom", t, b)].into_iter().flatten().collect();
    if layers.is_empty() { return; }
    let image = layers.join(",");
    d.push(("-webkit-mask-image", image.clone()));
    d.push(("mask-image", image));
    if axes != crate::el::ClipAxes::Both { d.push(("mask-clip", "no-clip".into())); }
    if layers.len() == 2 {
        d.push(("-webkit-mask-composite", "source-in".into()));
        d.push(("mask-composite", "intersect".into()));
    }
}

fn family(f: crate::tok::Family) -> String {
    match f {
        crate::tok::Family::Sans => "var(--rune-sans)".into(),
        crate::tok::Family::Mono | crate::tok::Family::SystemMono => "var(--rune-mono)".into(),
        crate::tok::Family::Named(name) => {
            let clean = crate::runtime::web_a11y::sanitize_font_family(name);
            if clean.is_empty() { "var(--rune-sans)".into() } else { format!("\"{clean}\"") }
        }
    }
}

/// The text's font, colour, alignment and wrapping.
pub(super) fn text(spec: &TextSpec, d: &mut Decls) {
    let s = spec.style;
    if !d.iter().any(|(p, _)| *p == "display") { d.push(("display", "block".into())); }
    d.push(("font-family", family(s.family)));
    d.push(("font-size", px(s.size)));
    d.push(("font-weight", num(s.weight)));
    let line_height_css = match spec.cold.line_height_mode {
        crate::text::LineHeightMode::FontMetrics => "normal".into(),
        _ => px(if s.line_height > 0.0 { s.line_height } else { s.size * 1.25 }),
    };
    d.push(("line-height", line_height_css));
    if s.tracking != 0.0 { d.push(("letter-spacing", px(s.tracking))); }
    if s.italic { d.push(("font-style", "italic".into())); }
    if let Some(tt) = crate::runtime::web_a11y::text_transform_name(spec.case()) {
        d.push(("text-transform", tt.into()));
    }
    d.push(("color", color(spec.color)));
    match spec.align {
        crate::el::Align::Start => {}
        crate::el::Align::Center => d.push(("text-align", "center".into())),
        crate::el::Align::End => d.push(("text-align", "right".into())),
    }
    if spec.justify { d.push(("text-align", "justify".into())); }
    match spec.cold.align_y {
        crate::el::Align::Start => {}
        crate::el::Align::Center => d.push(("align-content", "center".into())),
        crate::el::Align::End => d.push(("align-content", "end".into())),
    }
    if spec.cold.text_indent != 0.0 {
        d.push(("text-indent", px(spec.cold.text_indent)));
    } else {
        match spec.cold.hanging_indent {
            crate::text::HangingIndent::None => {}
            crate::text::HangingIndent::Points(pt) => d.push(("text-indent", format!("{} hanging each-line", px(pt)))),
            crate::text::HangingIndent::Chars(n) => d.push(("text-indent", format!("{n}ch hanging each-line"))),
        }
    }
    if let Some(grad) = spec.cold.text_gradient.as_deref().filter(|g| !g.is_empty()) {
        let stops: Vec<String> = grad.stops().iter().map(|&(t, c)| format!("{} {}%", color(c), num(t * 100.0))).collect();
        d.push(("background-image", format!("linear-gradient({}deg,{})", num(grad.angle().to_degrees()), stops.join(","))));
        d.push(("background-origin", "content-box".into()));
        d.push(("-webkit-background-clip", "text".into()));
        d.push(("background-clip", "text".into()));
        d.push(("-webkit-text-fill-color", "transparent".into()));
    }
    if let Some(st) = spec.cold.text_stroke.filter(|st| st.width > 0.0 && st.color.a > 0.0) {
        d.push(("-webkit-text-stroke", format!("{} {}", px(st.width * 2.0), color(st.color))));
        d.push(("paint-order", "stroke fill".into()));
    }
    if !spec.cold.text_shadows.is_empty() {
        let shadows: Vec<String> = spec
            .cold
            .text_shadows
            .iter()
            .filter(|sh| sh.color.a > 0.0)
            .map(|sh| format!("{} {} {} {}", px(sh.x), px(sh.y), px(sh.blur), color(sh.color)))
            .collect();
        if !shadows.is_empty() {
            d.push(("text-shadow", shadows.join(", ")));
        }
    }
    if spec.truncate {
        d.push(("white-space", "pre".into()));
        d.push(("overflow", "hidden".into()));
        d.push(("text-overflow", "ellipsis".into()));
    } else {
        d.push(("white-space", if spec.wrap { "pre-wrap" } else { "pre" }.into()));
        if spec.wrap_anywhere() { d.push(("overflow-wrap", "anywhere".into())); }
        if spec.pretty() { d.push(("text-wrap-style", "pretty".into())); }
    }
    if spec.cold.mono_tab_columns != crate::text::DEFAULT_MONO_TAB_COLUMNS
        && (matches!(spec.style.family, crate::tok::Family::Mono | crate::tok::Family::SystemMono)
            || spec.spans.iter().any(|s| s.mono))
    {
        d.push(("tab-size", spec.cold.mono_tab_columns.get().to_string()));
    }
}

/// The text with its spans (weight, size, colour, code backgrounds, underlines) and its links.
pub(super) fn text_html(spec: &TextSpec, input: Option<&crate::el::InputSpec>) -> String {
    let content = spec.display_str(input);
    if content.is_empty() && spec.cold.source.is_some() {
        return spec
            .extract_slice_for(content, 0, 0, crate::el::Extract::EXPORT)
            .map(|t| escape(&t))
            .unwrap_or_default();
    }
    let hrefs: Vec<Option<String>> = spec.cold.links.iter()
        .map(|l| spec.resolved_link_href(l, crate::el::LinkIds::Relative))
        .collect();
    let mut cuts: Vec<usize> = vec![0, content.len()];
    for s in &spec.spans { cuts.extend([s.start as usize, s.end as usize]); }
    for &(s, e) in &spec.cold.no_wrap_ranges { cuts.extend([s as usize, e as usize]); }
    for &(s, e, _) in &spec.cold.case_ranges { cuts.extend([s as usize, e as usize]); }
    for s in &spec.cold.span_styles { cuts.extend([s.start() as usize, s.end() as usize]); } super::deco::push_cuts(&mut cuts, spec);
    for (k, l) in spec.cold.links.iter().enumerate() {
        if hrefs[k].is_some() { cuts.extend([l.start as usize, l.end as usize]); }
    }
    // A labelled image says its label once: no piece starts inside it.
    let images: Vec<(usize, usize)> = spec.labelled_images().map(|(a, b, _)| (a as usize, b as usize)).collect();
    cuts.extend(images.iter().flat_map(|&(a, b)| [a, b]));
    cuts.retain(|&c| c <= content.len() && content.is_char_boundary(c) && !images.iter().any(|&(a, b)| a < c && c < b));
    cuts.sort_unstable();
    cuts.dedup();
    let mut out = String::new();
    let mut open_link: Option<usize> = None;
    let mut open_nowrap: Option<usize> = None;
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let link = spec.cold.links.iter().enumerate()
            .find(|&(k, l)| hrefs[k].is_some() && (l.start as usize) <= a && b <= l.end as usize)
            .map(|(k, _)| k);
        let nowrap = spec.cold.no_wrap_ranges.iter().enumerate()
            .find(|&(_, &(s, e))| (s as usize) <= a && b <= e as usize)
            .map(|(k, _)| k);
        if link != open_link {
            if open_nowrap.take().is_some() { out.push_str("</span>"); }
            if open_link.is_some() { out.push_str("</a>"); }
            if let Some(k) = link && let Some(href) = &hrefs[k] {
                write!(out, "<a href=\"{}\">", escape(href)).ok();
            }
            open_link = link;
        }
        if nowrap != open_nowrap {
            if open_nowrap.is_some() { out.push_str("</span>"); }
            if nowrap.is_some() { out.push_str("<span style=\"white-space:pre\">"); }
            open_nowrap = nowrap;
        }
        // What a reader of the page sees: no uncopied bytes, an image by its label.
        let Some(text) = spec.extract_slice_for(content, a as u32, b as u32, crate::el::Extract::EXPORT) else { continue };
        if text.is_empty() { continue; }
        let piece = escape(&text);
        let mut style = String::new();
        if let Some(&(_, _, range_case)) = spec.cold.case_ranges.iter().rev().find(|&&(s, e, _)| (s as usize) <= a && b <= e as usize)
            && Some(range_case) != spec.case()
            && let Some(tt) = crate::runtime::web_a11y::text_transform_name(Some(range_case))
        {
            style.push_str("text-transform:");
            style.push_str(tt);
            style.push(';');
        }
        let mut span_ul = None; if let Some(s) = spec.spans.iter().rev().find(|s| (s.start as usize) <= a && b <= s.end as usize) {
            if let Some(w) = s.weight { write!(style, "font-weight:{};", num(w)).ok(); }
            if s.mono { style.push_str("font-family:var(--rune-mono);"); }
            if let Some(z) = s.size { write!(style, "font-size:{};", px(z)).ok(); }
            if let Some(c) = s.color { write!(style, "color:{};", color(c)).ok(); }
            if let Some(c) = s.bg { write!(style, "background:{};border-radius:3px;padding:0 {};", color(c), px(s.bg_pad)).ok(); }
            if s.italic { style.push_str("font-style:italic;"); }
            span_ul = s.underline;
        } super::deco::write_text_decorations(&mut style, spec, a, b, span_ul);
        let mut span_fam: Option<&crate::text::SpanFamily> = None;
        let mut span_feats: Vec<([u8; 4], u16)> = Vec::new();
        let mut span_baseline: Option<f32> = None;
        let mut span_expand_lh = false;
        let mut span_lhm: Option<crate::text::LineHeightMode> = None;
        let mut span_letter_spacing: Option<f32> = None;
        for ss in &spec.cold.span_styles {
            if (ss.start() as usize) <= a && b <= ss.end() as usize {
                if ss.span_family().is_some() {
                    span_fam = ss.span_family();
                }
                for &(tag, val) in ss.span_features() {
                    crate::text::push_feature(&mut span_feats, tag, val);
                }
                if let Some(off) = ss.span_baseline_offset() {
                    span_baseline = Some(off);
                }
                if let Some(exp) = ss.span_expand_line_height() {
                    span_expand_lh = exp;
                }
                if ss.span_line_height_mode().is_some() {
                    span_lhm = ss.span_line_height_mode();
                }
                if let Some(ls) = ss.span_letter_spacing() {
                    span_letter_spacing = Some(ls);
                }
            }
        }
        if let Some(mode) = span_lhm {
            match mode {
                crate::text::LineHeightMode::Relative => {
                    let ratio = if spec.style.size > 0.0 { spec.style.line_px() / spec.style.size } else { 1.25 };
                    write!(style, "line-height:{};", num(ratio)).ok();
                }
                crate::text::LineHeightMode::Absolute => {
                    write!(style, "line-height:{};", px(spec.style.line_px())).ok();
                }
                crate::text::LineHeightMode::FontMetrics => {
                    style.push_str("line-height:normal;");
                }
                crate::text::LineHeightMode::TopAligned => {
                    write!(style, "line-height:{};vertical-align:top;", px(spec.style.line_px())).ok();
                }
            }
        } else if spec.cold.line_height_mode == crate::text::LineHeightMode::TopAligned && !style.is_empty() {
            style.push_str("vertical-align:top;");
        }
        if let Some(fam) = span_fam {
            match fam {
                crate::text::SpanFamily::Sans => style.push_str("font-family:var(--rune-sans);"),
                crate::text::SpanFamily::Mono => style.push_str("font-family:var(--rune-mono);"),
                crate::text::SpanFamily::SystemMono => style.push_str("font-family:ui-monospace,monospace;"),
                crate::text::SpanFamily::Named(list) => {
                    write!(style, "font-family:{},var(--rune-sans);", escape(list)).ok();
                }
            }
        }
        if !span_feats.is_empty() {
            style.push_str("font-feature-settings:");
            for (idx, (tag, val)) in span_feats.iter().enumerate() {
                if idx > 0 { style.push(','); }
                if let Ok(t) = std::str::from_utf8(tag) {
                    write!(style, "'{t}' {val}").ok();
                }
            }
            style.push(';');
        }
        if let Some(ls) = span_letter_spacing {
            write!(style, "letter-spacing:{};", px(ls)).ok();
        }
        if let Some(off) = span_baseline && off != 0.0 {
            write!(style, "vertical-align:{};", px(off)).ok();
            if !span_expand_lh {
                style.push_str("line-height:0;");
            }
        }
        if style.is_empty() {
            out.push_str(&piece);
        } else {
            write!(out, "<span style=\"{}\">{piece}</span>", style.trim_end_matches(';')).ok();
        }
    }
    if open_nowrap.is_some() { out.push_str("</span>"); }
    if open_link.is_some() { out.push_str("</a>"); }
    out
}

/// A shape as inline SVG: fills as paths, strokes as polylines, stretched like Rune's.
pub(super) fn svg(shape: &crate::Shape, size: (f32, f32)) -> String {
    let [w, h] = shape.view_box.unwrap_or([size.0, size.1]);
    let mut out = format!(
        "<svg viewBox=\"0 0 {} {}\" preserveAspectRatio=\"none\" width=\"100%\" height=\"100%\" aria-hidden=\"true\" focusable=\"false\">",
        num(w), num(h),
    );
    let points = |pts: &[[f32; 2]]| pts.iter().map(|p| format!("{},{}", num(p[0]), num(p[1]))).collect::<Vec<_>>().join(" ");
    let mut defs = String::new();
    let mut grad_id = 0usize;
    let mut add_grad = |g: &crate::shape::Gradient, bounds: [f32; 4]| -> String {
        let id = format!("sg{grad_id}");
        grad_id += 1;
        let stops: String = g
            .stops()
            .iter()
            .map(|&(t, c)| format!("<stop offset=\"{}%\" stop-color=\"{}\"/>", num(t * 100.0), color(c)))
            .collect();
        match g.kind() {
            crate::shape::GradientKind::Linear { start, end } => {
                write!(
                    defs,
                    "<linearGradient id=\"{id}\" gradientUnits=\"userSpaceOnUse\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\">{stops}</linearGradient>",
                    num(start[0]), num(start[1]), num(end[0]), num(end[1]),
                ).ok();
            }
            crate::shape::GradientKind::LinearAngle { angle } => {
                let (bw, bh) = ((bounds[2] - bounds[0]).max(0.0), (bounds[3] - bounds[1]).max(0.0));
                let (cx, cy) = ((bounds[0] + bounds[2]) * 0.5, (bounds[1] + bounds[3]) * 0.5);
                let (sin, cos) = angle.sin_cos();
                let (dx, dy) = (sin, -cos);
                let half = (dx.abs() * bw + dy.abs() * bh) * 0.5;
                write!(
                    defs,
                    "<linearGradient id=\"{id}\" gradientUnits=\"userSpaceOnUse\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\">{stops}</linearGradient>",
                    num(cx - dx * half), num(cy - dy * half), num(cx + dx * half), num(cy + dy * half),
                ).ok();
            }
            crate::shape::GradientKind::Radial { center, radius, rotation } => {
                let [cx, cy] = center;
                let [rx, ry] = radius;
                let r = rx.max(ry).max(1e-3);
                let mut xf = String::new();
                if rotation.abs() > 1e-6 || (rx - ry).abs() > 1e-4 {
                    write!(
                        xf,
                        " gradientTransform=\"translate({} {}) rotate({}) scale({} {}) translate({} {})\"",
                        num(cx), num(cy), num(rotation.to_degrees()), num(rx / r), num(ry / r), num(-cx), num(-cy),
                    ).ok();
                }
                write!(
                    defs,
                    "<radialGradient id=\"{id}\" gradientUnits=\"userSpaceOnUse\" cx=\"{}\" cy=\"{}\" r=\"{}\"{xf}>{stops}</radialGradient>",
                    num(cx), num(cy), num(r),
                ).ok();
            }
        }
        format!("url(#{id})")
    };
    let pts_bounds = |pts: &[[f32; 2]]| -> [f32; 4] {
        pts.iter()
            .filter(|p| p[0].is_finite() && p[1].is_finite())
            .fold([f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY], |b, p| {
                [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]
            })
    };
    let mut body = String::new();
    // Consecutive fills of one colour and edge rendering mode share a path.
    let mut fill: Option<(Color, bool, String)> = None;
    let flush = |body: &mut String, fill: &mut Option<(Color, bool, String)>| {
        if let Some((c, aa, d)) = fill.take() {
            let sr = if aa { "" } else { " shape-rendering=\"crispEdges\"" };
            write!(body, "<path fill=\"{}\"{sr} d=\"{d}\"/>", color(c)).ok();
        }
    };
    for op in &shape.ops {
        match op {
            crate::shape::Op::Fill { points: pts, color: c, anti_alias: aa } => {
                if fill.as_ref().is_some_and(|(fc, faa, _)| fc != c || faa != aa) { flush(&mut body, &mut fill); }
                let d = &mut fill.get_or_insert_with(|| (*c, *aa, String::new())).2;
                write!(d, "M{}Z", points(pts).replace(' ', "L")).ok();
            }
            crate::shape::Op::Tris { points: pts, colors } => {
                if colors.is_empty() { continue; }
                for (i, tri) in pts.as_chunks::<3>().0.iter().enumerate() {
                    if tri.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) { continue; }
                    let c = colors[i.min(colors.len() - 1)];
                    if fill.as_ref().is_some_and(|(fc, faa, _)| *fc != c || !*faa) { flush(&mut body, &mut fill); }
                    let d = &mut fill.get_or_insert_with(|| (c, true, String::new())).2;
                    write!(d, "M{}Z", points(tri).replace(' ', "L")).ok();
                }
            }
            crate::shape::Op::FillCompound { .. } | crate::shape::Op::FillArea { .. } => {
                let (contours, rule, c, aa) = match op {
                    crate::shape::Op::FillCompound { contours, rule, color, anti_alias } => (contours.as_slice(), *rule, *color, *anti_alias),
                    crate::shape::Op::FillArea { area, color, anti_alias } => (area.contours(), area.rule(), *color, *anti_alias),
                    _ => unreachable!(),
                };
                flush(&mut body, &mut fill);
                let mut d = String::new();
                for pts in contours {
                    write!(d, "M{}Z", points(pts).replace(' ', "L")).ok();
                }
                if !d.is_empty() {
                    let rule_attr = if rule == crate::shape::FillRule::EvenOdd { " fill-rule=\"evenodd\"" } else { "" };
                    let sr = if aa { "" } else { " shape-rendering=\"crispEdges\"" };
                    write!(body, "<path fill=\"{}\"{rule_attr}{sr} d=\"{d}\"/>", color(c)).ok();
                }
            }
            crate::shape::Op::FillDiagram { spec, offset, color: c, .. } => {
                flush(&mut body, &mut fill);
                let mut d = String::new();
                spec.write_svg_path_data(&mut d, *offset);
                if !d.is_empty() {
                    let rule_attr = if spec.fill_rule() == crate::shape::FillRule::EvenOdd { " fill-rule=\"evenodd\"" } else { "" };
                    let sr = if spec.anti_alias() { "" } else { " shape-rendering=\"crispEdges\"" };
                    write!(body, "<path fill=\"{}\"{rule_attr}{sr} d=\"{d}\"/>", color(*c)).ok();
                }
            }
            crate::shape::Op::Stroke { points: pts, closed, width, cap, color: c } => {
                flush(&mut body, &mut fill);
                let el = if *closed { "polygon" } else { "polyline" };
                let cap = svg_line_cap(*cap);
                write!(body, "<{el} fill=\"none\" stroke=\"{}\" stroke-width=\"{}\" stroke-linecap=\"{cap}\" stroke-linejoin=\"round\" vector-effect=\"non-scaling-stroke\" points=\"{}\"/>",
                    color(*c), num(*width), points(pts)).ok();
            }
            crate::shape::Op::StrokeStyled { points: pts, closed, width, style, color: c } => {
                flush(&mut body, &mut fill);
                let el = if *closed { "polygon" } else { "polyline" };
                let cap = svg_line_cap(style.cap());
                let join = match style.join() {
                    crate::shape::LineJoin::Miter => "miter",
                    crate::shape::LineJoin::Round => "round",
                    crate::shape::LineJoin::Bevel => "bevel",
                };
                write!(body, "<{el} fill=\"none\" stroke=\"{}\" stroke-width=\"{}\" stroke-linecap=\"{cap}\" stroke-linejoin=\"{join}\"",
                    color(*c), num(*width)).ok();
                if style.join() == crate::shape::LineJoin::Miter {
                    write!(body, " stroke-miterlimit=\"{}\"", num(style.miter_limit())).ok();
                }
                if style.is_dashed() {
                    body.push_str(" stroke-dasharray=\"");
                    for (idx, &d) in style.dash_array().iter().enumerate() {
                        if idx > 0 { body.push(' '); }
                        body.push_str(&num(d));
                    }
                    body.push('"');
                    if style.dash_offset() != 0.0 {
                        write!(body, " stroke-dashoffset=\"{}\"", num(style.dash_offset())).ok();
                    }
                }
                write!(body, " vector-effect=\"non-scaling-stroke\" points=\"{}\"/>", points(pts)).ok();
            }
            crate::shape::Op::Rect { rect: [rx, ry, rw, rh], radii, color: c } => {
                flush(&mut body, &mut fill);
                write_svg_rect(&mut body, [*rx, *ry, *rw, *rh], *radii, &color(*c));
            }
            crate::shape::Op::FillGradient { points: pts, gradient: g } => {
                flush(&mut body, &mut fill);
                if pts.len() >= 3 && !g.is_empty() {
                    let paint = add_grad(g, pts_bounds(pts));
                    write!(body, "<path fill=\"{paint}\" d=\"M{}Z\"/>", points(pts).replace(' ', "L")).ok();
                }
            }
            crate::shape::Op::FillCompoundGradient { .. } | crate::shape::Op::FillAreaGradient { .. } => {
                let (contours, rule, g) = match op {
                    crate::shape::Op::FillCompoundGradient { contours, rule, gradient } => (contours.as_slice(), *rule, gradient),
                    crate::shape::Op::FillAreaGradient { area, gradient } => (area.contours(), area.rule(), gradient),
                    _ => unreachable!(),
                };
                flush(&mut body, &mut fill);
                let mut d = String::new();
                let mut b = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
                for pts in contours {
                    write!(d, "M{}Z", points(pts).replace(' ', "L")).ok();
                    let cb = pts_bounds(pts);
                    b = [b[0].min(cb[0]), b[1].min(cb[1]), b[2].max(cb[2]), b[3].max(cb[3])];
                }
                if !d.is_empty() && !g.is_empty() {
                    let paint = add_grad(g, b);
                    let attr = if rule == crate::shape::FillRule::EvenOdd {
                        " fill-rule=\"evenodd\""
                    } else {
                        ""
                    };
                    write!(body, "<path fill=\"{paint}\"{attr} d=\"{d}\"/>").ok();
                }
            }
            crate::shape::Op::RectGradient { rect: [rx, ry, rw, rh], radii, gradient: g } => {
                flush(&mut body, &mut fill);
                if !g.is_empty() {
                    let paint = add_grad(g, [*rx, *ry, *rx + *rw, *ry + *rh]);
                    write_svg_rect(&mut body, [*rx, *ry, *rw, *rh], *radii, &paint);
                }
            }
        }
    }
    flush(&mut body, &mut fill);
    if !defs.is_empty() {
        write!(out, "<defs>{defs}</defs>").ok();
    }
    out.push_str(&body);
    out.push_str("</svg>");
    out
}

fn svg_line_cap(cap: crate::shape::LineCap) -> &'static str {
    match cap {
        crate::shape::LineCap::Butt => "butt",
        crate::shape::LineCap::Round => "round",
        crate::shape::LineCap::Square => "square",
    }
}

fn write_svg_rect(out: &mut String, [rx, ry, rw, rh]: [f32; 4], radii: [f32; 4], fill: &str) {
    let [mut tl, mut tr, mut br, mut bl] = radii.map(|r| r.max(0.0));
    let mut f = 1.0f32;
    if tl + tr > rw { f = f.min(rw / (tl + tr)); }
    if bl + br > rw { f = f.min(rw / (bl + br)); }
    if tl + bl > rh { f = f.min(rh / (tl + bl)); }
    if tr + br > rh { f = f.min(rh / (tr + br)); }
    [tl, tr, br, bl] = [tl * f, tr * f, br * f, bl * f];
    if tl == 0.0 && tr == 0.0 && br == 0.0 && bl == 0.0 {
        write!(out, "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{fill}\"/>",
            num(rx), num(ry), num(rw), num(rh)).ok();
    } else if tl == tr && tr == br && br == bl {
        write!(out, "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"{}\" ry=\"{}\" fill=\"{fill}\"/>",
            num(rx), num(ry), num(rw), num(rh), num(tl), num(tl)).ok();
    } else {
        let (x0, y0, x1, y1) = (rx, ry, rx + rw, ry + rh);
        write!(
            out,
            "<path fill=\"{fill}\" d=\"M{},{} H{} A{},{},0,0,1,{},{} V{} A{},{},0,0,1,{},{} H{} A{},{},0,0,1,{},{} V{} A{},{},0,0,1,{},{} Z\"/>",
            num(x0 + tl), num(y0),
            num(x1 - tr), num(tr), num(tr), num(x1), num(y0 + tr),
            num(y1 - br), num(br), num(br), num(x1 - br), num(y1),
            num(x0 + bl), num(bl), num(bl), num(x0), num(y1 - bl),
            num(y0 + tl), num(tl), num(tl), num(x0 + tl), num(y0),
        ).ok();
    }
}
