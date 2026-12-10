//! CSS for an exported element: its Taffy style as flexbox, its paint and its text.

use std::borrow::Cow;
use std::fmt::Write;

use taffy::geometry::{Line, Rect};
use taffy::style::{
    AlignContentKeyword, AlignItemsKeyword, AlignmentSafety, CompactLength, Display, FlexDirection,
    FlexWrap, GridAutoFlow, GridPlacement, GridTemplateComponent, LengthPercentage,
    LengthPercentageAuto, Overflow, Position, RepetitionCount, Style, TrackSizingFunction,
};

use super::{escape_cow, write_escaped};
use crate::color::Color;
use crate::el::{GradientGeometry, RadialGradient, TextSpec, Visual};

mod svg;
pub(super) use svg::svg;

pub(super) type Decls = Vec<(&'static str, Cow<'static, str>)>;

pub(super) fn write_u64(out: &mut String, mut v: u64) {
    if v == 0 { out.push('0'); return; }
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    while v > 0 { i -= 1; buf[i] = b'0' + (v % 10) as u8; v /= 10; }
    out.push_str(std::str::from_utf8(&buf[i..]).unwrap_or("0"));
}

fn write_i64(out: &mut String, n: i64) {
    if n < 0 { out.push('-'); }
    write_u64(out, n.unsigned_abs());
}

pub(super) fn write_num(out: &mut String, v: f32) {
    let r = (v * 100.0).round() / 100.0;
    if r == r.trunc() { write_i64(out, r as i64); } else { write!(out, "{r}").ok(); }
}

fn num(v: f32) -> Cow<'static, str> {
    let r = (v * 100.0).round() / 100.0;
    if r == 0.0 { return Cow::Borrowed("0"); }
    if r == 1.0 { return Cow::Borrowed("1"); }
    let mut s = String::with_capacity(8);
    if r == r.trunc() { write_i64(&mut s, r as i64); } else { write!(s, "{r}").ok(); }
    Cow::Owned(s)
}

/// Formats a flex factor so small positive weights (e.g. `0.001`) stay non-zero in CSS rather
/// than rounding to `0` and disabling flexing.
fn flex_num(v: f32) -> Cow<'static, str> {
    if v > 0.0 && v < 0.01 { let mut s = String::with_capacity(8); write!(s, "{v}").ok(); Cow::Owned(s) } else { num(v) }
}

pub(super) fn write_px(out: &mut String, v: f32) {
    if v == 0.0 { out.push('0'); } else { write_num(out, v); out.push_str("px"); }
}

pub(super) fn px(v: f32) -> Cow<'static, str> {
    if v == 0.0 { Cow::Borrowed("0") } else { let mut s = String::with_capacity(10); write_num(&mut s, v); s.push_str("px"); Cow::Owned(s) }
}

/// A length, percentage, `auto` or `fit-content`; `None` for what CSS can't take as is (calc, fr).
pub(super) fn len(raw: CompactLength) -> Option<Cow<'static, str>> {
    match raw.tag() {
        CompactLength::LENGTH_TAG => Some(px(raw.value())),
        CompactLength::PERCENT_TAG => {
            let pct = raw.value() * 100.0;
            if pct == 100.0 { Some(Cow::Borrowed("100%")) }
            else if pct == 50.0 { Some(Cow::Borrowed("50%")) }
            else { let mut s = String::with_capacity(8); write_num(&mut s, pct); s.push('%'); Some(Cow::Owned(s)) }
        }
        CompactLength::AUTO_TAG => Some(Cow::Borrowed("auto")),
        CompactLength::FIT_CONTENT_KEYWORD_TAG => Some(Cow::Borrowed("fit-content")),
        _ => None,
    }
}

fn write_track_len(out: &mut String, raw: CompactLength) -> bool {
    match raw.tag() {
        CompactLength::FR_TAG => { write_num(out, raw.value()); out.push_str("fr"); true }
        CompactLength::MIN_CONTENT_TAG => { out.push_str("min-content"); true }
        CompactLength::MAX_CONTENT_TAG => { out.push_str("max-content"); true }
        CompactLength::FIT_CONTENT_PX_TAG => { out.push_str("fit-content("); write_px(out, raw.value()); out.push(')'); true }
        CompactLength::FIT_CONTENT_PERCENT_TAG => { out.push_str("fit-content("); write_num(out, raw.value() * 100.0); out.push_str("%)"); true }
        CompactLength::LENGTH_TAG => { write_px(out, raw.value()); true }
        CompactLength::PERCENT_TAG => { write_num(out, raw.value() * 100.0); out.push('%'); true }
        CompactLength::AUTO_TAG => { out.push_str("auto"); true }
        CompactLength::FIT_CONTENT_KEYWORD_TAG => { out.push_str("fit-content"); true }
        _ => false,
    }
}

fn write_track(out: &mut String, t: TrackSizingFunction) -> bool {
    let (min, max) = (t.min.into_raw(), t.max.into_raw());
    if min == max {
        write_track_len(out, min)
    } else if min.tag() == CompactLength::AUTO_TAG
        && matches!(
            max.tag(),
            CompactLength::FR_TAG | CompactLength::FIT_CONTENT_PX_TAG | CompactLength::FIT_CONTENT_PERCENT_TAG
        )
    {
        write_track_len(out, max)
    } else {
        let mark = out.len();
        out.push_str("minmax(");
        if !write_track_len(out, min) { out.truncate(mark); return false; }
        out.push(',');
        if !write_track_len(out, max) { out.truncate(mark); return false; }
        out.push(')');
        true
    }
}

fn grid_tracks<S: taffy::CheapCloneStr>(list: &[GridTemplateComponent<S>]) -> Option<Cow<'static, str>> {
    if list.is_empty() { return None; }
    let mut out = String::new();
    for (idx, c) in list.iter().enumerate() {
        if idx > 0 { out.push(' '); }
        match c {
            GridTemplateComponent::Single(t) => if !write_track(&mut out, *t) { return None; },
            GridTemplateComponent::Repeat(r) => {
                if r.tracks.is_empty() { return None; }
                out.push_str("repeat(");
                match r.count {
                    RepetitionCount::Count(n) => write_u64(&mut out, u64::from(n)),
                    RepetitionCount::AutoFill => out.push_str("auto-fill"),
                    RepetitionCount::AutoFit => out.push_str("auto-fit"),
                }
                out.push(',');
                for (ti, t) in r.tracks.iter().enumerate() {
                    if ti > 0 { out.push(' '); }
                    if !write_track(&mut out, *t) { return None; }
                }
                out.push(')');
            }
        }
    }
    Some(Cow::Owned(out))
}

const fn flex_direction_css(dir: FlexDirection) -> &'static str {
    match dir {
        FlexDirection::Row => "row",
        FlexDirection::Column => "column",
        FlexDirection::RowReverse => "row-reverse",
        FlexDirection::ColumnReverse => "column-reverse",
    }
}

fn flex_wrap_css(wrap: FlexWrap) -> Cow<'static, str> {
    match wrap {
        FlexWrap::NoWrap => Cow::Borrowed("no-wrap"),
        FlexWrap::Wrap => Cow::Borrowed("wrap"),
        FlexWrap::WrapReverse => Cow::Borrowed("wrap-reverse"),
        // Another crate in the graph may unify `taffy/flexbox_balance`.
        #[allow(unreachable_patterns)]
        other => {
            struct Kebab<'a>(&'a mut String, bool);
            impl Write for Kebab<'_> {
                fn write_str(&mut self, s: &str) -> std::fmt::Result {
                    for c in s.chars() {
                        if c.is_ascii_uppercase() { if self.1 { self.0.push('-'); } self.0.push(c.to_ascii_lowercase()); } else { self.0.push(c); }
                        self.1 = true;
                    }
                    Ok(())
                }
            }
            let mut out = String::new();
            let mut w = Kebab(&mut out, false);
            write!(w, "{other:?}").ok();
            Cow::Owned(out)
        }
    }
}

const fn align_items_css(kw: AlignItemsKeyword, safety: AlignmentSafety) -> &'static str {
    let pair = match kw {
        AlignItemsKeyword::Normal => ["normal", "safe normal"],
        AlignItemsKeyword::Start => ["start", "safe start"],
        AlignItemsKeyword::End => ["end", "safe end"],
        AlignItemsKeyword::FlexStart => ["flex-start", "safe flex-start"],
        AlignItemsKeyword::FlexEnd => ["flex-end", "safe flex-end"],
        AlignItemsKeyword::SelfStart => ["self-start", "safe self-start"],
        AlignItemsKeyword::SelfEnd => ["self-end", "safe self-end"],
        AlignItemsKeyword::Center => ["center", "safe center"],
        AlignItemsKeyword::Baseline => ["baseline", "safe baseline"],
        AlignItemsKeyword::Stretch => ["stretch", "safe stretch"],
    };
    pair[matches!(safety, AlignmentSafety::Safe) as usize]
}

const fn align_content_css(kw: AlignContentKeyword, safety: AlignmentSafety) -> &'static str {
    let pair = match kw {
        AlignContentKeyword::Normal => ["normal", "safe normal"],
        AlignContentKeyword::Start => ["start", "safe start"],
        AlignContentKeyword::End => ["end", "safe end"],
        AlignContentKeyword::FlexStart => ["flex-start", "safe flex-start"],
        AlignContentKeyword::FlexEnd => ["flex-end", "safe flex-end"],
        AlignContentKeyword::Center => ["center", "safe center"],
        AlignContentKeyword::Stretch => ["stretch", "safe stretch"],
        AlignContentKeyword::SpaceBetween => ["space-between", "safe space-between"],
        AlignContentKeyword::SpaceEvenly => ["space-evenly", "safe space-evenly"],
        AlignContentKeyword::SpaceAround => ["space-around", "safe space-around"],
    };
    pair[matches!(safety, AlignmentSafety::Safe) as usize]
}

#[inline]
fn srgb_rgba8(c: Color) -> [u8; 4] {
    let enc = |v: f32| (crate::color::srgb_encode(v) * 255.0).round() as u8;
    [enc(c.r), enc(c.g), enc(c.b), (c.a * 255.0).round() as u8]
}

pub(super) fn write_color(out: &mut String, c: Color) {
    const H: &[u8; 16] = b"0123456789abcdef";
    let [r, g, b, a] = srgb_rgba8(c);
    let buf = [b'#', H[(r >> 4) as usize], H[(r & 0xf) as usize], H[(g >> 4) as usize], H[(g & 0xf) as usize], H[(b >> 4) as usize], H[(b & 0xf) as usize], H[(a >> 4) as usize], H[(a & 0xf) as usize]];
    out.push_str(std::str::from_utf8(&buf[..if a == 0xff { 7 } else { 9 }]).unwrap_or("#000000"));
}

fn color(c: Color) -> Cow<'static, str> {
    match srgb_rgba8(c) {
        [0, 0, 0, 0xff] => Cow::Borrowed("#000000"),
        [0xff, 0xff, 0xff, 0xff] => Cow::Borrowed("#ffffff"),
        [0, 0, 0, 0] => Cow::Borrowed("#00000000"),
        _ => { let mut s = String::with_capacity(9); write_color(&mut s, c); Cow::Owned(s) }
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

fn root_height_bound(raw: CompactLength, viewport_h: f32) -> Option<Cow<'static, str>> {
    match raw.tag() {
        CompactLength::LENGTH_TAG if raw.value().is_finite() => Some(px(raw.value().max(0.0))),
        CompactLength::PERCENT_TAG if raw.value().is_finite() => Some(px((raw.value() * viewport_h).max(0.0))),
        CompactLength::FIT_CONTENT_KEYWORD_TAG => Some(Cow::Borrowed("fit-content")),
        _ => None,
    }
}

fn rect_shorthand(r: Rect<CompactLength>) -> Option<Cow<'static, str>> {
    let v = [r.top, r.right, r.bottom, r.left].map(|c| len(c).unwrap_or(Cow::Borrowed("0")));
    if v.iter().all(|x| x == "0") { return None; }
    if v[0] == v[2] && v[1] == v[3] {
        if v[0] == v[1] { let [top, ..] = v; return Some(top); }
        let mut out = String::with_capacity(v[0].len() + 1 + v[1].len());
        out.push_str(&v[0]); out.push(' '); out.push_str(&v[1]);
        return Some(Cow::Owned(out));
    }
    let mut out = String::with_capacity(v[0].len() + v[1].len() + v[2].len() + v[3].len() + 3);
    for (i, s) in v.iter().enumerate() { if i > 0 { out.push(' '); } out.push_str(s); }
    Some(Cow::Owned(out))
}

/// The element's box: what differs from a Rune element's defaults, which the page's base rule
/// (`display: flex; position: relative; box-sizing: border-box`) already sets.
pub(super) fn layout(s: &Style, root_box: RootBox) -> Decls {
    let mut d: Decls = Vec::new();
    let push_len = |d: &mut Decls, prop: &'static str, raw: CompactLength, default: &str| {
        if let Some(v) = len(raw) && v != default { d.push((prop, v)); }
    };
    match s.display {
        Display::Flex => {}
        Display::Grid => d.push(("display", Cow::Borrowed("grid"))),
        Display::None => d.push(("display", Cow::Borrowed("none"))),
        _ => d.push(("display", Cow::Borrowed("block"))),
    }
    if let Some(cols) = grid_tracks(&s.grid_template_columns) { d.push(("grid-template-columns", cols)); }
    if let Some(rows) = grid_tracks(&s.grid_template_rows) { d.push(("grid-template-rows", rows)); }
    match s.grid_auto_flow {
        GridAutoFlow::Row => {}
        GridAutoFlow::Column => d.push(("grid-auto-flow", Cow::Borrowed("column"))),
        GridAutoFlow::RowDense => d.push(("grid-auto-flow", Cow::Borrowed("row dense"))),
        GridAutoFlow::ColumnDense => d.push(("grid-auto-flow", Cow::Borrowed("column dense"))),
    }
    if let Some(v) = place(&s.grid_column) { d.push(("grid-column", v)); }
    if let Some(v) = place(&s.grid_row) { d.push(("grid-row", v)); }
    if s.flex_direction != FlexDirection::Row { d.push(("flex-direction", Cow::Borrowed(flex_direction_css(s.flex_direction)))); }
    if s.flex_wrap != FlexWrap::NoWrap { d.push(("flex-wrap", flex_wrap_css(s.flex_wrap))); }
    if s.align_items.keyword != AlignItemsKeyword::Normal { d.push(("align-items", Cow::Borrowed(align_items_css(s.align_items.keyword, s.align_items.safety)))); }
    if let Some(a) = s.align_self { d.push(("align-self", Cow::Borrowed(align_items_css(a.keyword, a.safety)))); }
    if s.justify_content.keyword != AlignContentKeyword::Normal { d.push(("justify-content", Cow::Borrowed(align_content_css(s.justify_content.keyword, s.justify_content.safety)))); }
    if s.align_content.keyword != AlignContentKeyword::Normal { d.push(("align-content", Cow::Borrowed(align_content_css(s.align_content.keyword, s.align_content.safety)))); }
    if s.justify_items.keyword != AlignItemsKeyword::Normal { d.push(("justify-items", Cow::Borrowed(align_items_css(s.justify_items.keyword, s.justify_items.safety)))); }
    if let Some(j) = s.justify_self { d.push(("justify-self", Cow::Borrowed(align_items_css(j.keyword, j.safety)))); }
    push_len(&mut d, "row-gap", s.gap.height.into_raw(), "0");
    push_len(&mut d, "column-gap", s.gap.width.into_raw(), "0");
    if s.flex_grow != 0.0 { d.push(("flex-grow", flex_num(s.flex_grow))); }
    if s.flex_shrink != 1.0 { d.push(("flex-shrink", flex_num(s.flex_shrink))); }
    push_len(&mut d, "flex-basis", s.flex_basis.into_raw(), "auto");
    if matches!(s.position, Position::Absolute | Position::Fixed) {
        d.push(("position", Cow::Borrowed("absolute")));
        for (prop, raw) in [
            ("left", s.inset.left.into_raw()), ("right", s.inset.right.into_raw()),
            ("top", s.inset.top.into_raw()), ("bottom", s.inset.bottom.into_raw()),
        ] {
            push_len(&mut d, prop, raw, "auto");
        }
    }
    match root_box {
        RootBox::FitHeight => {
            // The root fills the page's width and grows with its content.
            d.push(("width", Cow::Borrowed("100%")));
        }
        RootBox::FixedHeight(viewport_h) => {
            // A window root fills the page's width and holds a definite height from `--size` so
            // `h_full` / percentage-height descendants do not collapse to zero.
            d.push(("width", Cow::Borrowed("100%")));
            d.push(("height", root_height_bound(s.size.height.into_raw(), viewport_h).unwrap_or_else(|| px(viewport_h))));
            if let Some(v) = root_height_bound(s.min_size.height.into_raw(), viewport_h) { d.push(("min-height", v)); }
            if let Some(v) = root_height_bound(s.max_size.height.into_raw(), viewport_h) { d.push(("max-height", v)); }
        }
        RootBox::Child => {
            for (prop, raw) in [
                ("width", s.size.width.into_raw()), ("height", s.size.height.into_raw()),
                ("min-width", s.min_size.width.into_raw()), ("min-height", s.min_size.height.into_raw()),
                ("max-width", s.max_size.width.into_raw()), ("max-height", s.max_size.height.into_raw()),
            ] {
                push_len(&mut d, prop, raw, "auto");
            }
        }
    }
    if let Some(r) = s.aspect_ratio { d.push(("aspect-ratio", num(r))); }
    for (prop, r) in [
        ("margin", s.margin.map(LengthPercentageAuto::into_raw)),
        ("padding", s.padding.map(LengthPercentage::into_raw)),
        ("border-width", s.border.map(LengthPercentage::into_raw)),
    ] {
        if let Some(v) = rect_shorthand(r) { d.push((prop, v)); }
    }
    let overflow = |o: Overflow| match o {
        Overflow::Visible => None,
        Overflow::Clip => Some("clip"),
        Overflow::Hidden => Some("hidden"),
        Overflow::Scroll => Some("auto"),
    };
    if let Some(v) = overflow(s.overflow.x) { d.push(("overflow-x", Cow::Borrowed(v))); }
    if let Some(v) = overflow(s.overflow.y) { d.push(("overflow-y", Cow::Borrowed(v))); }
    d
}

/// A grid child's place in columns or rows (`El::grid_place`, `El::grid_cell`): `3 / span 2`.
fn place(l: &Line<GridPlacement>) -> Option<Cow<'static, str>> {
    let mut s = String::new();
    match (&l.start, &l.end) {
        (GridPlacement::Line(a), GridPlacement::Span(n)) => { s.reserve(16); write_i64(&mut s, i64::from(a.as_i16())); s.push_str(" / span "); write_u64(&mut s, u64::from(*n)); }
        (GridPlacement::Line(a), GridPlacement::Line(b)) => { s.reserve(12); write_i64(&mut s, i64::from(a.as_i16())); s.push_str(" / "); write_i64(&mut s, i64::from(b.as_i16())); }
        (GridPlacement::Line(a), GridPlacement::Auto) => write_i64(&mut s, i64::from(a.as_i16())),
        (GridPlacement::Span(n), GridPlacement::Auto) => { s.reserve(10); s.push_str("span "); write_u64(&mut s, u64::from(*n)); }
        _ => return None,
    }
    Some(Cow::Owned(s))
}

fn blur_css(v: f32) -> Cow<'static, str> {
    let mut s = String::with_capacity(14); s.push_str("blur("); write_px(&mut s, v); s.push(')'); Cow::Owned(s)
}

/// Fill, gradients, border, corners, shadows, opacity, blurs and soft clips, for an element
/// `size` points big.
pub(super) fn paint(v: &Visual, size: (f32, f32), reduced_transparency: bool, d: &mut Decls) {
    // Rune paints the fill, then gradients, then a wrapped/tiled image on top: CSS lists
    // background layers top first, with the colour last.
    let mut bg = String::new();
    let mut wrapped_bg = false;
    if let Some(([rx, ry, rw, rh], wrap)) = v.cold.pixels_wrap
        && rw > 0.0 && rh > 0.0 && rx.is_finite() && ry.is_finite() && rw.is_finite() && rh.is_finite()
        && let Some(url) = v.cold.pixels.as_ref().and_then(|p| p.source_url())
    {
        const CSS_URL_LUT: [u8; 256] = {
            let mut t = [0u8; 256];
            t[b'\\' as usize] = 1;
            t[b'"' as usize] = 2;
            t[b'\n' as usize] = 3;
            t[b'\r' as usize] = 3;
            t
        };
        const CSS_URL_ESC: [&str; 4] = ["", "\\\\", "\\\"", ""];
        let repeat = match wrap {
            crate::PixelsWrap::Repeat => "repeat",
            crate::PixelsWrap::Mirror | crate::PixelsWrap::Extend => "no-repeat",
        };
        bg.push_str("url(\"");
        let mut last = 0;
        for (i, &b) in url.as_bytes().iter().enumerate() {
            let idx = CSS_URL_LUT[b as usize];
            if idx != 0 {
                bg.push_str(&url[last..i]);
                bg.push_str(CSS_URL_ESC[idx as usize]);
                last = i + 1;
            }
        }
        bg.push_str(&url[last..]);
        bg.push_str("\") ");
        write_px(&mut bg, rx); bg.push(' '); write_px(&mut bg, ry);
        bg.push_str(" / ");
        write_px(&mut bg, rw); bg.push(' '); write_px(&mut bg, rh);
        bg.push(' '); bg.push_str(repeat);
        wrapped_bg = true;
    }
    if let Some(r) = v.cold.radial.as_deref() { if !bg.is_empty() { bg.push(','); } write_gradient(&mut bg, r, size); }
    if let Some(g) = v.cold.gradient.as_deref() {
        if !bg.is_empty() { bg.push(','); }
        bg.push_str("linear-gradient("); write_color(&mut bg, g[0]); bg.push(','); write_color(&mut bg, g[1]); bg.push(')');
    }
    if v.fill.a > 0.0 {
        if bg.is_empty() { d.push(("background", color(v.fill))); }
        else { bg.push(','); write_color(&mut bg, v.fill); d.push(("background", Cow::Owned(bg))); }
    } else if !bg.is_empty() {
        d.push(("background", Cow::Owned(bg)));
    }
    if wrapped_bg && v.cold.image_filter == crate::ImageFilter::Nearest {
        d.push(("image-rendering", Cow::Borrowed("pixelated")));
    }
    if let Some(clip) = v.cold.clip && !v.cold.clip_fade_while_moving { mask(v.cold.clip_axes.mask_fade(clip), if v.cold.clip_radius.is_some() { crate::el::ClipAxes::Both } else { v.cold.clip_axes }, d); }
    let r = v.radii();
    if r.iter().any(|&c| c > 0.0) {
        let value = if r.iter().all(|&c| c == r[0]) {
            px(r[0])
        } else {
            let mut s = String::with_capacity(28);
            for (i, &c) in r.iter().enumerate() { if i > 0 { s.push(' '); } write_px(&mut s, c); }
            Cow::Owned(s)
        };
        d.push(("border-radius", value));
    }
    let laid_out_border = d.iter().any(|(p, _)| *p == "border-width");
    let mut shadows = String::new();
    if v.border_width() > 0.0 && v.border().a > 0.0 {
        if laid_out_border {
            d.push(("border-style", Cow::Borrowed("solid")));
            d.push(("border-color", color(v.border())));
        } else if let Some([t, r, b, l]) = v.cold.border_sides {
            for (x, y, w) in [(0.0, t, t), (-r, 0.0, r), (0.0, -b, b), (l, 0.0, l)] {
                if w > 0.0 {
                    if !shadows.is_empty() { shadows.push(','); }
                    shadows.push_str("inset "); write_px(&mut shadows, x); shadows.push(' ');
                    write_px(&mut shadows, y); shadows.push_str(" 0 0 "); write_color(&mut shadows, v.border());
                }
            }
        } else {
            shadows.push_str("inset 0 0 0 "); write_px(&mut shadows, v.border_width());
            shadows.push(' '); write_color(&mut shadows, v.border());
        }
    }
    for s in &v.cold.shadows {
        if !shadows.is_empty() { shadows.push(','); }
        if s.inset { shadows.push_str("inset "); }
        write_px(&mut shadows, s.x); shadows.push(' '); write_px(&mut shadows, s.y); shadows.push(' ');
        write_px(&mut shadows, s.blur); shadows.push(' '); write_px(&mut shadows, s.spread);
        shadows.push(' '); write_color(&mut shadows, s.color);
    }
    if !shadows.is_empty() { d.push(("box-shadow", Cow::Owned(shadows))); }
    let opacity = v.opacity * v.layer_opacity;
    if opacity < 0.999 { d.push(("opacity", num(opacity))); }
    if (v.cold.clip.is_some() || v.cold.clip_radius.is_some())
        && !d.iter().any(|(p, _)| p.starts_with("overflow"))
    {
        match if v.cold.clip_radius.is_some() { crate::el::ClipAxes::Both } else { v.cold.clip_axes } {
            crate::el::ClipAxes::Both => d.push(("overflow", Cow::Borrowed("hidden"))),
            crate::el::ClipAxes::X => { d.push(("overflow-x", Cow::Borrowed("clip"))); d.push(("overflow-y", Cow::Borrowed("visible"))); }
            crate::el::ClipAxes::Y => { d.push(("overflow-x", Cow::Borrowed("visible"))); d.push(("overflow-y", Cow::Borrowed("clip"))); }
        }
    }
    if v.cold.backdrop_blur > 0.0 && !reduced_transparency { d.push(("backdrop-filter", blur_css(v.cold.backdrop_blur))); }
    if v.blur > 0.0 { d.push(("filter", blur_css(v.blur))); }
    if v.cold.slant != 0.0 && size.0 > 0.0 && size.1 > 0.0 {
        let lean = (v.cold.slant.abs() * size.1).min(size.0);
        if lean > 0.0 {
            let l = px(lean);
            let mut poly = String::with_capacity(56);
            if v.cold.slant > 0.0 {
                poly.push_str("polygon("); poly.push_str(&l); poly.push_str(" 0,100% 0,calc(100% - ");
                poly.push_str(&l); poly.push_str(") 100%,0 100%)");
            } else {
                poly.push_str("polygon(0 0,calc(100% - "); poly.push_str(&l); poly.push_str(") 0,100% 100%,");
                poly.push_str(&l); poly.push_str(" 100%)");
            }
            d.push(("clip-path", Cow::Owned(poly)));
        }
    }
}

fn write_css_stops(out: &mut String, stops: &[(f32, Color)]) {
    for (i, &(t, c)) in stops.iter().enumerate() {
        if i > 0 { out.push(','); }
        write_color(out, c); out.push(' '); write_num(out, t * 100.0); out.push('%');
    }
}

/// A radial gradient's radii as percentages of the box, so it scales with the box between the
/// widths the page was taken at.
fn write_gradient(out: &mut String, r: &RadialGradient, (w, h): (f32, f32)) {
    match r.geometry {
        GradientGeometry::Radial { center, radius } => {
            let write_pct = |out: &mut String, rad: f32, side: f32| {
                if side > 0.0 { write_num(out, rad / side * 100.0); out.push('%'); } else { write_px(out, rad); }
            };
            out.push_str("radial-gradient(");
            write_pct(out, radius[0], w); out.push(' '); write_pct(out, radius[1], h);
            out.push_str(" at "); write_num(out, center[0] * 100.0); out.push_str("% ");
            write_num(out, center[1] * 100.0); out.push_str("%,");
            write_css_stops(out, &r.stops); out.push(')');
        }
        GradientGeometry::Linear { angle } => {
            out.push_str("linear-gradient("); write_num(out, angle.to_degrees()); out.push_str("deg,");
            write_css_stops(out, &r.stops); out.push(')');
        }
        GradientGeometry::Conic { center, from_angle } => {
            out.push_str("conic-gradient(from "); write_num(out, from_angle); out.push_str("rad at ");
            write_num(out, center[0] * 100.0); out.push_str("% ");
            write_num(out, center[1] * 100.0); out.push_str("%,");
            write_css_stops(out, &r.stops); out.push(')');
        }
    }
}

/// A soft clip as a mask: one ramp per axis, intersected. Rune eases a positive width and ramps a
/// negative one linearly; CSS ramps both, which meet at the middle of the fade.
fn mask([l, t, r, b]: [f32; 4], axes: crate::el::ClipAxes, d: &mut Decls) {
    let write_ramp = |out: &mut String, to: &str, a: f32, z: f32| {
        if !out.is_empty() { out.push(','); }
        out.push_str("linear-gradient(to "); out.push_str(to); out.push(',');
        if a != 0.0 { out.push_str("transparent 0,#000 "); write_px(out, a.abs()); } else { out.push_str("#000 0"); }
        out.push(',');
        if z != 0.0 { out.push_str("#000 calc(100% - "); write_px(out, z.abs()); out.push_str("),transparent 100%"); } else { out.push_str("#000 100%"); }
        out.push(')');
    };
    let mut image = String::new();
    let mut count = 0u8;
    if l != 0.0 || r != 0.0 { write_ramp(&mut image, "right", l, r); count += 1; }
    if t != 0.0 || b != 0.0 { write_ramp(&mut image, "bottom", t, b); count += 1; }
    if count == 0 { return; }
    d.push(("-webkit-mask-image", Cow::Owned(image.clone())));
    d.push(("mask-image", Cow::Owned(image)));
    if axes != crate::el::ClipAxes::Both { d.push(("mask-clip", Cow::Borrowed("no-clip"))); }
    if count == 2 {
        d.push(("-webkit-mask-composite", Cow::Borrowed("source-in")));
        d.push(("mask-composite", Cow::Borrowed("intersect")));
    }
}

fn family(f: crate::tok::Family) -> Cow<'static, str> {
    match f {
        crate::tok::Family::Sans => Cow::Borrowed("var(--rune-sans)"),
        crate::tok::Family::Mono | crate::tok::Family::SystemMono => Cow::Borrowed("var(--rune-mono)"),
        crate::tok::Family::Named(name) => {
            let clean = crate::runtime::web_a11y::sanitize_font_family(name);
            if clean.is_empty() {
                Cow::Borrowed("var(--rune-sans)")
            } else {
                let mut s = String::with_capacity(clean.len() + 2);
                s.push('"'); s.push_str(&clean); s.push('"');
                Cow::Owned(s)
            }
        }
    }
}

/// The text's font, colour, alignment and wrapping.
pub(super) fn text(spec: &TextSpec, d: &mut Decls) {
    let s = spec.style;
    if !d.iter().any(|(p, _)| *p == "display") { d.push(("display", Cow::Borrowed("block"))); }
    d.push(("font-family", family(s.family)));
    d.push(("font-size", px(s.size)));
    d.push(("font-weight", num(s.weight)));
    let line_height_css = match spec.cold.line_height_mode {
        crate::text::LineHeightMode::FontMetrics => Cow::Borrowed("normal"),
        _ => px(if s.line_height > 0.0 { s.line_height } else { s.size * 1.25 }),
    };
    d.push(("line-height", line_height_css));
    if s.tracking != 0.0 { d.push(("letter-spacing", px(s.tracking))); }
    if s.italic { d.push(("font-style", Cow::Borrowed("italic"))); }
    if let Some(tt) = crate::runtime::web_a11y::text_transform_name(spec.case()) {
        d.push(("text-transform", Cow::Borrowed(tt)));
    }
    d.push(("color", color(spec.color)));
    match spec.align {
        crate::el::Align::Start => {}
        crate::el::Align::Center => d.push(("text-align", Cow::Borrowed("center"))),
        crate::el::Align::End => d.push(("text-align", Cow::Borrowed("right"))),
    }
    if spec.justify { d.push(("text-align", Cow::Borrowed("justify"))); }
    match spec.cold.align_y {
        crate::el::Align::Start => {}
        crate::el::Align::Center => d.push(("align-content", Cow::Borrowed("center"))),
        crate::el::Align::End => d.push(("align-content", Cow::Borrowed("end"))),
    }
    if spec.cold.text_indent != 0.0 {
        d.push(("text-indent", px(spec.cold.text_indent)));
    } else {
        match spec.cold.hanging_indent {
            crate::text::HangingIndent::None => {}
            crate::text::HangingIndent::Points(pt) => { let mut v = String::with_capacity(28); write_px(&mut v, pt); v.push_str(" hanging each-line"); d.push(("text-indent", Cow::Owned(v))); }
            crate::text::HangingIndent::Chars(n) => { let mut v = String::with_capacity(26); write_u64(&mut v, u64::from(n)); v.push_str("ch hanging each-line"); d.push(("text-indent", Cow::Owned(v))); }
        }
    }
    if let Some(grad) = spec.cold.text_gradient.as_deref().filter(|g| !g.is_empty()) {
        let mut img = String::with_capacity(64);
        img.push_str("linear-gradient("); write_num(&mut img, grad.angle().to_degrees()); img.push_str("deg,"); write_css_stops(&mut img, grad.stops()); img.push(')');
        d.push(("background-image", Cow::Owned(img)));
        d.push(("background-origin", Cow::Borrowed("content-box")));
        d.push(("-webkit-background-clip", Cow::Borrowed("text")));
        d.push(("background-clip", Cow::Borrowed("text")));
        d.push(("-webkit-text-fill-color", Cow::Borrowed("transparent")));
    }
    if let Some(st) = spec.cold.text_stroke.filter(|st| st.width > 0.0 && st.color.a > 0.0) {
        let mut val = String::with_capacity(20); write_px(&mut val, st.width * 2.0); val.push(' '); write_color(&mut val, st.color);
        d.push(("-webkit-text-stroke", Cow::Owned(val)));
        d.push(("paint-order", Cow::Borrowed("stroke fill")));
    }
    if !spec.cold.text_shadows.is_empty() {
        let mut shadows = String::new();
        for sh in spec.cold.text_shadows.iter().filter(|sh| sh.color.a > 0.0) {
            if !shadows.is_empty() { shadows.push_str(", "); }
            write_px(&mut shadows, sh.x); shadows.push(' '); write_px(&mut shadows, sh.y); shadows.push(' ');
            write_px(&mut shadows, sh.blur); shadows.push(' '); write_color(&mut shadows, sh.color);
        }
        if !shadows.is_empty() { d.push(("text-shadow", Cow::Owned(shadows))); }
    }
    if spec.truncate {
        d.push(("white-space", Cow::Borrowed("pre")));
        d.push(("overflow", Cow::Borrowed("hidden")));
        d.push(("text-overflow", Cow::Borrowed("ellipsis")));
    } else {
        d.push(("white-space", Cow::Borrowed(if spec.wrap { "pre-wrap" } else { "pre" })));
        if spec.wrap_anywhere() { d.push(("overflow-wrap", Cow::Borrowed("anywhere"))); }
        if spec.pretty() { d.push(("text-wrap-style", Cow::Borrowed("pretty"))); }
    }
    if spec.cold.mono_tab_columns != crate::text::DEFAULT_MONO_TAB_COLUMNS
        && (matches!(spec.style.family, crate::tok::Family::Mono | crate::tok::Family::SystemMono)
            || spec.spans.iter().any(|s| s.mono))
    {
        let mut val = String::with_capacity(4);
        write_u64(&mut val, u64::from(spec.cold.mono_tab_columns.get()));
        d.push(("tab-size", Cow::Owned(val)));
    }
}

/// The text with its spans (weight, size, colour, code backgrounds, underlines) and its links.
pub(super) fn text_html(spec: &TextSpec, input: Option<&crate::el::InputSpec>) -> String {
    let content = spec.display_str(input);
    if content.is_empty() && spec.cold.source.is_some() {
        return spec
            .extract_slice_for(content, 0, 0, crate::el::Extract::EXPORT)
            .map(|t| match escape_cow(&t) { Cow::Borrowed(_) => t.into_owned(), Cow::Owned(s) => s })
            .unwrap_or_default();
    }
    let hrefs: Vec<Option<String>> = spec.cold.links.iter()
        .map(|l| spec.resolved_link_href(l, crate::el::LinkIds::Relative))
        .collect();
    let mut cuts: Vec<usize> = Vec::with_capacity(
        2 + (spec.spans.len() + spec.cold.no_wrap_ranges.len() + spec.cold.case_ranges.len() + spec.cold.span_styles.len() + spec.cold.links.len()) * 2,
    );
    cuts.extend([0, content.len()]);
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
    let mut out = String::with_capacity(content.len());
    let mut style = String::new();
    let mut span_feats: Vec<([u8; 4], u16)> = Vec::new();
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
                out.push_str("<a href=\""); write_escaped(&mut out, href); out.push_str("\">");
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
        style.clear();
        span_feats.clear();
        if let Some(&(_, _, range_case)) = spec.cold.case_ranges.iter().rev().find(|&&(s, e, _)| (s as usize) <= a && b <= e as usize)
            && Some(range_case) != spec.case()
            && let Some(tt) = crate::runtime::web_a11y::text_transform_name(Some(range_case))
        {
            style.push_str("text-transform:");
            style.push_str(tt);
            style.push(';');
        }
        let mut span_ul = None; if let Some(s) = spec.spans.iter().rev().find(|s| (s.start as usize) <= a && b <= s.end as usize) {
            if let Some(w) = s.weight { style.push_str("font-weight:"); write_num(&mut style, w); style.push(';'); }
            if s.mono { style.push_str("font-family:var(--rune-mono);"); }
            if let Some(z) = s.size { style.push_str("font-size:"); write_px(&mut style, z); style.push(';'); }
            if let Some(c) = s.color { style.push_str("color:"); write_color(&mut style, c); style.push(';'); }
            if let Some(c) = s.bg { style.push_str("background:"); write_color(&mut style, c); style.push_str(";border-radius:3px;padding:0 "); write_px(&mut style, s.bg_pad); style.push(';'); }
            if s.italic { style.push_str("font-style:italic;"); }
            span_ul = s.underline;
        } super::deco::write_text_decorations(&mut style, spec, a, b, span_ul);
        let mut span_fam: Option<&crate::text::SpanFamily> = None;
        let mut span_baseline: Option<f32> = None;
        let mut span_expand_lh = false;
        let mut span_lhm: Option<crate::text::LineHeightMode> = None;
        let mut span_letter_spacing: Option<f32> = None;
        for ss in &spec.cold.span_styles {
            if (ss.start() as usize) <= a && b <= ss.end() as usize {
                span_fam = ss.span_family().or(span_fam);
                for &(tag, val) in ss.span_features() { crate::text::push_feature(&mut span_feats, tag, val); }
                span_baseline = ss.span_baseline_offset().or(span_baseline);
                span_expand_lh = ss.span_expand_line_height().unwrap_or(span_expand_lh);
                span_lhm = ss.span_line_height_mode().or(span_lhm);
                span_letter_spacing = ss.span_letter_spacing().or(span_letter_spacing);
            }
        }
        if let Some(mode) = span_lhm {
            match mode {
                crate::text::LineHeightMode::Relative => {
                    let ratio = if spec.style.size > 0.0 { spec.style.line_px() / spec.style.size } else { 1.25 };
                    style.push_str("line-height:"); write_num(&mut style, ratio); style.push(';');
                }
                crate::text::LineHeightMode::Absolute => {
                    style.push_str("line-height:"); write_px(&mut style, spec.style.line_px()); style.push(';');
                }
                crate::text::LineHeightMode::FontMetrics => {
                    style.push_str("line-height:normal;");
                }
                crate::text::LineHeightMode::TopAligned => {
                    style.push_str("line-height:"); write_px(&mut style, spec.style.line_px()); style.push_str(";vertical-align:top;");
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
                    style.push_str("font-family:"); write_escaped(&mut style, list); style.push_str(",var(--rune-sans);");
                }
            }
        }
        if !span_feats.is_empty() {
            style.push_str("font-feature-settings:");
            for (idx, (tag, val)) in span_feats.iter().enumerate() {
                if idx > 0 { style.push(','); }
                if let Ok(t) = std::str::from_utf8(tag) {
                    style.push('\''); style.push_str(t); style.push_str("' "); write_u64(&mut style, u64::from(*val));
                }
            }
            style.push(';');
        }
        if let Some(ls) = span_letter_spacing {
            style.push_str("letter-spacing:"); write_px(&mut style, ls); style.push(';');
        }
        if let Some(off) = span_baseline && off != 0.0 {
            style.push_str("vertical-align:"); write_px(&mut style, off); style.push(';');
            if !span_expand_lh {
                style.push_str("line-height:0;");
            }
        }
        if style.is_empty() {
            write_escaped(&mut out, &text);
        } else {
            out.push_str("<span style=\""); out.push_str(style.trim_end_matches(';')); out.push_str("\">");
            write_escaped(&mut out, &text); out.push_str("</span>");
        }
    }
    if open_nowrap.is_some() { out.push_str("</span>"); }
    if open_link.is_some() { out.push_str("</a>"); }
    out
}
