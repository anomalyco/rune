//! CSS for an exported element: its Taffy style as flexbox, its paint and its text.

use std::borrow::Cow;
use std::fmt::Write;

use rune_layout::prelude::{
    Line, Rect,
    AlignContentKeyword, AlignItemsKeyword, AlignmentSafety, CompactLength, Display, FlexDirection,
    FlexWrap, GridAutoFlow, GridPlacement, GridTemplateComponent, LengthPercentage,
    LengthPercentageAuto, Overflow, Position, RepetitionCount, Style, TrackSizingFunction,
};

use super::page::BoundedWriter;
use crate::color::Color;
use crate::el::{GradientGeometry, RadialGradient, TextSpec, Visual};

#[doc(hidden)] pub mod svg;
#[doc(hidden)] pub use svg::svg;

#[doc(hidden)] pub type Decls = Vec<(&'static str, Cow<'static, str>)>;

#[inline]
fn push_b(d: &mut Decls, prop: &'static str, val: &'static str) { d.push((prop, Cow::Borrowed(val))); }

#[doc(hidden)] pub fn write_u64(out: &mut String, mut v: u64) {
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

#[doc(hidden)] pub fn write_num(out: &mut String, v: f32) {
    if !v.is_finite() { out.push('0'); return; }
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

#[doc(hidden)] pub fn write_px(out: &mut String, v: f32) {
    if v == 0.0 { out.push('0'); } else { write_num(out, v); out.push_str("px"); }
}

fn write_pxs(out: &mut String, vals: &[f32]) {
    for (i, &v) in vals.iter().enumerate() { if i > 0 { out.push(' '); } write_px(out, v); }
}

fn push_css_px(out: &mut String, prop: &str, v: f32) { out.push_str(prop); write_px(out, v); out.push(';'); }
fn push_css_num(out: &mut String, prop: &str, v: f32) { out.push_str(prop); write_num(out, v); out.push(';'); }

#[doc(hidden)] pub fn px(v: f32) -> Cow<'static, str> {
    if v == 0.0 { Cow::Borrowed("0") } else { let mut s = String::with_capacity(10); write_num(&mut s, v); s.push_str("px"); Cow::Owned(s) }
}

/// A length, percentage, `auto` or `fit-content`; `None` for what CSS can't take as is (calc, fr).
#[doc(hidden)] pub fn len(raw: CompactLength) -> Option<Cow<'static, str>> {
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
    let (min, max) = (t.min_raw(), t.max_raw());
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

fn grid_tracks(list: &[GridTemplateComponent]) -> Option<Cow<'static, str>> {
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

#[doc(hidden)] pub fn write_color(out: &mut String, c: Color) {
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
#[doc(hidden)] pub enum RootBox {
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
#[doc(hidden)] pub fn layout(s: &Style, root_box: RootBox) -> Decls {
    let mut d: Decls = Vec::new();
    let push_len = |d: &mut Decls, prop: &'static str, raw: CompactLength, default: &str| {
        if let Some(v) = len(raw) && v != default { d.push((prop, v)); }
    };
    if let Some(v) = match s.display { Display::Flex => None, Display::Grid => Some("grid"), Display::None => Some("none"), _ => Some("block") } { push_b(&mut d, "display", v); }
    if let Some(cols) = grid_tracks(&s.grid_template_columns) { d.push(("grid-template-columns", cols)); }
    if let Some(rows) = grid_tracks(&s.grid_template_rows) { d.push(("grid-template-rows", rows)); }
    if let Some(v) = match s.grid_auto_flow { GridAutoFlow::Row => None, GridAutoFlow::Column => Some("column"), GridAutoFlow::RowDense => Some("row dense"), GridAutoFlow::ColumnDense => Some("column dense") } { push_b(&mut d, "grid-auto-flow", v); }
    if let Some(v) = place(&s.grid_column) { d.push(("grid-column", v)); }
    if let Some(v) = place(&s.grid_row) { d.push(("grid-row", v)); }
    if s.flex_direction != FlexDirection::Row { push_b(&mut d, "flex-direction", flex_direction_css(s.flex_direction)); }
    if s.flex_wrap != FlexWrap::NoWrap { d.push(("flex-wrap", flex_wrap_css(s.flex_wrap))); }
    if s.align_items.keyword != AlignItemsKeyword::Normal { push_b(&mut d, "align-items", align_items_css(s.align_items.keyword, s.align_items.safety)); }
    if let Some(a) = s.align_self { push_b(&mut d, "align-self", align_items_css(a.keyword, a.safety)); }
    if s.justify_content.keyword != AlignContentKeyword::Normal { push_b(&mut d, "justify-content", align_content_css(s.justify_content.keyword, s.justify_content.safety)); }
    if s.align_content.keyword != AlignContentKeyword::Normal { push_b(&mut d, "align-content", align_content_css(s.align_content.keyword, s.align_content.safety)); }
    if s.justify_items.keyword != AlignItemsKeyword::Normal { push_b(&mut d, "justify-items", align_items_css(s.justify_items.keyword, s.justify_items.safety)); }
    if let Some(j) = s.justify_self { push_b(&mut d, "justify-self", align_items_css(j.keyword, j.safety)); }
    push_len(&mut d, "row-gap", s.gap.height.into_raw(), "0");
    push_len(&mut d, "column-gap", s.gap.width.into_raw(), "0");
    if s.flex_grow != 0.0 { d.push(("flex-grow", flex_num(s.flex_grow))); }
    if s.flex_shrink != 1.0 { d.push(("flex-shrink", flex_num(s.flex_shrink))); }
    push_len(&mut d, "flex-basis", s.flex_basis.into_raw(), "auto");
    if matches!(s.position, Position::Absolute | Position::Fixed) {
        push_b(&mut d, "position", "absolute");
        for (prop, raw) in [("left", s.inset.left), ("right", s.inset.right), ("top", s.inset.top), ("bottom", s.inset.bottom)] {
            push_len(&mut d, prop, raw.into_raw(), "auto");
        }
    }
    match root_box {
        RootBox::FitHeight => push_b(&mut d, "width", "100%"),
        RootBox::FixedHeight(vh) => {
            // Window root fills width and holds a definite height so percentage-height descendants resolve.
            push_b(&mut d, "width", "100%");
            d.push(("height", root_height_bound(s.size.height.into_raw(), vh).unwrap_or_else(|| px(vh))));
            for (prop, raw) in [("min-height", s.min_size.height), ("max-height", s.max_size.height)] {
                if let Some(v) = root_height_bound(raw.into_raw(), vh) { d.push((prop, v)); }
            }
        }
        RootBox::Child => for (prop, raw) in [
            ("width", s.size.width.into_raw()), ("height", s.size.height.into_raw()),
            ("min-width", s.min_size.width.into_raw()), ("min-height", s.min_size.height.into_raw()),
            ("max-width", s.max_size.width.into_raw()), ("max-height", s.max_size.height.into_raw()),
        ] { push_len(&mut d, prop, raw, "auto"); },
    }
    if let Some(r) = s.aspect_ratio { d.push(("aspect-ratio", num(r))); }
    for (prop, r) in [
        ("margin", s.margin.map(LengthPercentageAuto::into_raw)),
        ("padding", s.padding.map(LengthPercentage::into_raw)),
        ("border-width", s.border.map(LengthPercentage::into_raw)),
    ] { if let Some(v) = rect_shorthand(r) { d.push((prop, v)); } }
    for (prop, o) in [("overflow-x", s.overflow.x), ("overflow-y", s.overflow.y)] {
        if let Some(v) = match o { Overflow::Visible => None, Overflow::Clip => Some("clip"), Overflow::Hidden => Some("hidden"), Overflow::Scroll => Some("auto") } { push_b(&mut d, prop, v); }
    }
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
#[doc(hidden)] pub fn paint(v: &Visual, size: (f32, f32), reduced_transparency: bool, d: &mut Decls) {
    // Rune paints the fill, then gradients, then a wrapped/tiled image on top: CSS lists
    // background layers top first, with the colour last.
    let mut bg = String::new();
    let mut wrapped_bg = false;
    if let Some(([rx, ry, rw, rh], wrap)) = v.cold.pixels_wrap
        && rw > 0.0 && rh > 0.0 && rx.is_finite() && ry.is_finite() && rw.is_finite() && rh.is_finite()
        && let Some(url) = v.cold.pixels.as_ref()
            .and_then(|p| p.source_url())
            .and_then(|u| crate::open_url::check_image_url(u).ok())
    {
        const CSS_URL_LUT: [u8; 256] = {
            let mut t = [0u8; 256];
            t[b'\\' as usize] = 1; t[b'"' as usize] = 2; t[b'\n' as usize] = 3; t[b'\r' as usize] = 3;
            t[b'\'' as usize] = 4; t[b'<' as usize] = 5; t[b'>' as usize] = 6;
            t
        };
        const CSS_URL_ESC: [&str; 7] = ["", "\\\\", "\\\"", "", "\\'", "\\3c ", "\\3e "];
        let repeat = if matches!(wrap, crate::PixelsWrap::Repeat) { "repeat" } else { "no-repeat" };
        bg.push_str("url(\"");
        let mut last = 0;
        for (i, &b) in url.as_bytes().iter().enumerate() {
            let idx = CSS_URL_LUT[b as usize];
            if idx != 0 { bg.push_str(&url[last..i]); bg.push_str(CSS_URL_ESC[idx as usize]); last = i + 1; }
        }
        bg.push_str(&url[last..]); bg.push_str("\") ");
        write_pxs(&mut bg, &[rx, ry]); bg.push_str(" / "); write_pxs(&mut bg, &[rw, rh]);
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
    if wrapped_bg && v.cold.image_filter == crate::ImageFilter::Nearest { push_b(d, "image-rendering", "pixelated"); }
    if let Some(clip) = v.cold.clip && !v.cold.clip_fade_while_moving { mask(v.cold.clip_axes.mask_fade(clip), if v.cold.clip_radius.is_some() { crate::el::ClipAxes::Both } else { v.cold.clip_axes }, d); }
    let r = v.radii();
    if r.iter().any(|&c| c > 0.0) {
        let value = if r.iter().all(|&c| c == r[0]) { px(r[0]) } else { let mut s = String::with_capacity(28); write_pxs(&mut s, &r); Cow::Owned(s) };
        d.push(("border-radius", value));
    }
    let laid_out_border = d.iter().any(|(p, _)| *p == "border-width");
    let mut shadows = String::new();
    if v.border_width() > 0.0 && v.border().a > 0.0 {
        if laid_out_border {
            push_b(d, "border-style", "solid");
            d.push(("border-color", color(v.border())));
        } else if let Some([t, r, b, l]) = v.cold.border_sides {
            for (x, y, w) in [(0.0, t, t), (-r, 0.0, r), (0.0, -b, b), (l, 0.0, l)] {
                if w > 0.0 {
                    if !shadows.is_empty() { shadows.push(','); }
                    shadows.push_str("inset "); write_pxs(&mut shadows, &[x, y]);
                    shadows.push_str(" 0 0 "); write_color(&mut shadows, v.border());
                }
            }
        } else {
            shadows.push_str("inset 0 0 0 "); write_px(&mut shadows, v.border_width()); shadows.push(' '); write_color(&mut shadows, v.border());
        }
    }
    for s in &v.cold.shadows {
        if !shadows.is_empty() { shadows.push(','); }
        if s.inset { shadows.push_str("inset "); }
        write_pxs(&mut shadows, &[s.x, s.y, s.blur, s.spread]); shadows.push(' '); write_color(&mut shadows, s.color);
    }
    if !shadows.is_empty() { d.push(("box-shadow", Cow::Owned(shadows))); }
    let opacity = v.opacity * v.layer_opacity;
    if opacity < 0.999 { d.push(("opacity", num(opacity))); }
    if (v.cold.clip.is_some() || v.cold.clip_radius.is_some()) && !d.iter().any(|(p, _)| p.starts_with("overflow")) {
        match if v.cold.clip_radius.is_some() { crate::el::ClipAxes::Both } else { v.cold.clip_axes } {
            crate::el::ClipAxes::Both => push_b(d, "overflow", "hidden"),
            crate::el::ClipAxes::X => { push_b(d, "overflow-x", "clip"); push_b(d, "overflow-y", "visible"); }
            crate::el::ClipAxes::Y => { push_b(d, "overflow-x", "visible"); push_b(d, "overflow-y", "clip"); }
        }
    }
    if v.cold.backdrop_blur > 0.0 && !reduced_transparency { d.push(("backdrop-filter", blur_css(v.cold.backdrop_blur))); }
    if v.blur > 0.0 { d.push(("filter", blur_css(v.blur))); }
    if v.cold.slant != 0.0 && size.0 > 0.0 && size.1 > 0.0 {
        let lean = (v.cold.slant.abs() * size.1).min(size.0);
        if lean > 0.0 {
            let l = px(lean);
            let mut poly = String::with_capacity(56);
            let l: &str = &l;
            let parts = if v.cold.slant > 0.0 {
                ["polygon(", l, " 0,100% 0,calc(100% - ", l, ") 100%,0 100%)"]
            } else {
                ["polygon(0 0,calc(100% - ", l, ") 0,100% 100%,", l, " 100%)"]
            };
            for p in parts { poly.push_str(p); }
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

fn write_linear_grad(out: &mut String, deg: f32, stops: &[(f32, Color)]) {
    out.push_str("linear-gradient("); write_num(out, deg); out.push_str("deg,"); write_css_stops(out, stops); out.push(')');
}

/// A radial gradient's radii as percentages of the box, so it scales with the box between the
/// widths the page was taken at.
fn write_gradient(out: &mut String, r: &RadialGradient, (w, h): (f32, f32)) {
    let write_at = |out: &mut String, center: [f32; 2]| {
        out.push_str(" at "); write_num(out, center[0] * 100.0); out.push_str("% "); write_num(out, center[1] * 100.0); out.push_str("%,");
    };
    match r.geometry {
        GradientGeometry::Radial { center, radius } => {
            let write_pct = |out: &mut String, rad: f32, side: f32| if side > 0.0 { write_num(out, rad / side * 100.0); out.push('%'); } else { write_px(out, rad); };
            out.push_str("radial-gradient("); write_pct(out, radius[0], w); out.push(' '); write_pct(out, radius[1], h);
            write_at(out, center); write_css_stops(out, &r.stops); out.push(')');
        }
        GradientGeometry::Linear { angle } => write_linear_grad(out, angle.to_degrees(), &r.stops),
        GradientGeometry::Conic { center, from_angle } => {
            out.push_str("conic-gradient(from "); write_num(out, from_angle); out.push_str("rad");
            write_at(out, center); write_css_stops(out, &r.stops); out.push(')');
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
    if axes != crate::el::ClipAxes::Both { push_b(d, "mask-clip", "no-clip"); }
    if count == 2 { push_b(d, "-webkit-mask-composite", "source-in"); push_b(d, "mask-composite", "intersect"); }
}

fn sanitize_span_family(list: &str) -> String {
    let base = crate::runtime::web_a11y::sanitize_font_family(list);
    let mut out = String::with_capacity(base.len());
    for ch in base.chars() {
        if !matches!(ch, '(' | ')' | ':' | '/') {
            out.push(ch);
        }
    }
    let trimmed = out.trim();
    if trimmed.len() == out.len() { out } else { trimmed.to_owned() }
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
#[doc(hidden)] pub fn text(spec: &TextSpec, d: &mut Decls) {
    let s = spec.style;
    if !d.iter().any(|(p, _)| *p == "display") { push_b(d, "display", "block"); }
    d.push(("font-family", family(s.family)));
    d.push(("font-size", px(s.size)));
    d.push(("font-weight", num(s.weight)));
    let lh = if matches!(spec.cold.line_height_mode, crate::text::LineHeightMode::FontMetrics) {
        Cow::Borrowed("normal")
    } else {
        px(if s.line_height > 0.0 { s.line_height } else { s.size * 1.25 })
    };
    d.push(("line-height", lh));
    if s.tracking != 0.0 { d.push(("letter-spacing", px(s.tracking))); }
    if s.italic { push_b(d, "font-style", "italic"); }
    if let Some(tt) = crate::runtime::web_a11y::text_transform_name(spec.case()) { push_b(d, "text-transform", tt); }
    d.push(("color", color(spec.color)));
    if let Some(a) = match spec.align { crate::el::Align::Start => None, crate::el::Align::Center => Some("center"), crate::el::Align::End => Some("right") } { push_b(d, "text-align", a); }
    if spec.justify { push_b(d, "text-align", "justify"); }
    if let Some(a) = match spec.cold.align_y { crate::el::Align::Start => None, crate::el::Align::Center => Some("center"), crate::el::Align::End => Some("end") } { push_b(d, "align-content", a); }
    if spec.cold.text_indent != 0.0 {
        d.push(("text-indent", px(spec.cold.text_indent)));
    } else {
        match spec.cold.hanging_indent {
            crate::text::HangingIndent::None => {}
            crate::text::HangingIndent::Points(pt) => { let mut v = String::with_capacity(28); write_px(&mut v, pt); v.push_str(" hanging each-line"); d.push(("text-indent", Cow::Owned(v))); }
            crate::text::HangingIndent::Chars(n) => { let mut v = String::with_capacity(26); write_u64(&mut v, u64::from(n)); v.push_str("ch hanging each-line"); d.push(("text-indent", Cow::Owned(v))); }
            // CSS has no per-line indent from a line's own leading whitespace: wrap flush instead.
            crate::text::HangingIndent::LeadingWhitespace { .. } => {}
        }
    }
    if let Some(grad) = spec.cold.text_gradient.as_deref().filter(|g| !g.is_empty()) {
        let mut img = String::with_capacity(64);
        write_linear_grad(&mut img, grad.angle().to_degrees(), grad.stops());
        d.push(("background-image", Cow::Owned(img)));
        for (k, v) in [("background-origin", "content-box"), ("-webkit-background-clip", "text"), ("background-clip", "text"), ("-webkit-text-fill-color", "transparent")] { push_b(d, k, v); }
    }
    if let Some(st) = spec.cold.text_stroke.filter(|st| st.width > 0.0 && st.color.a > 0.0) {
        let mut val = String::with_capacity(20); write_px(&mut val, st.width * 2.0); val.push(' '); write_color(&mut val, st.color);
        d.push(("-webkit-text-stroke", Cow::Owned(val)));
        push_b(d, "paint-order", "stroke fill");
    }
    if !spec.cold.text_shadows.is_empty() {
        let mut shadows = String::new();
        for sh in spec.cold.text_shadows.iter().filter(|sh| sh.color.a > 0.0) {
            if !shadows.is_empty() { shadows.push_str(", "); }
            write_pxs(&mut shadows, &[sh.x, sh.y, sh.blur]); shadows.push(' '); write_color(&mut shadows, sh.color);
        }
        if !shadows.is_empty() { d.push(("text-shadow", Cow::Owned(shadows))); }
    }
    if spec.truncate {
        for (k, v) in [("white-space", "pre"), ("overflow", "hidden"), ("text-overflow", "ellipsis")] { push_b(d, k, v); }
    } else {
        push_b(d, "white-space", if spec.wrap { "pre-wrap" } else { "pre" });
        if spec.wrap_anywhere() { push_b(d, "overflow-wrap", "anywhere"); }
        if spec.pretty() { push_b(d, "text-wrap-style", "pretty"); } else if spec.balance() { push_b(d, "text-wrap-style", "balance"); }
    }
    if spec.cold.mono_tab_columns != crate::text::DEFAULT_MONO_TAB_COLUMNS
        && (matches!(spec.style.family, crate::tok::Family::Mono | crate::tok::Family::SystemMono) || spec.spans.iter().any(|s| s.mono))
    {
        let mut val = String::with_capacity(4); write_u64(&mut val, u64::from(spec.cold.mono_tab_columns.get()));
        d.push(("tab-size", Cow::Owned(val)));
    }
}

/// The text with its spans (weight, size, colour, code backgrounds, underlines) and its links.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn text_html(spec: &TextSpec, input: Option<&crate::el::InputSpec>) -> String {
    let mut writer = BoundedWriter::new(0, None);
    text_html_bounded(spec, input, &mut writer)
        .expect("unbounded text_html cannot exceed byte limit")
}

/// Writes escaped inline HTML for a text node through `writer`, aborting immediately with
/// `Err(running_bytes)` once exceeding the configured byte cap (even partway through a single
/// large rich-text node).
#[doc(hidden)] pub fn text_html_bounded(
    spec: &TextSpec,
    input: Option<&crate::el::InputSpec>,
    writer: &mut BoundedWriter,
) -> Result<String, usize> {
    let content = spec.display_str(input);
    if content.is_empty() && spec.cold.source.is_some() {
        let mut out = String::new();
        if let Some(t) = spec.extract_slice_for(content, 0, 0, crate::el::Extract::EXPORT) {
            writer.push_escaped(&mut out, &t)?;
        }
        return Ok(out);
    }
    let hrefs: Vec<Option<String>> = spec.cold.links.iter()
        .map(|l| spec.resolved_link_href(l, crate::el::LinkIds::Relative))
        .collect();
    let mut cuts: Vec<usize> = Vec::with_capacity(
        2 + (spec.spans.len() + spec.cold.no_wrap_ranges.len() + spec.cold.case_ranges.len() + spec.cold.span_styles.len() + spec.cold.links.len()) * 2,
    );
    cuts.extend([0, content.len()]);
    spec.spans.for_each_color_range(|s, e, _| cuts.extend([s as usize, e as usize]));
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
    rune_core::sort::sort_usize(&mut cuts);
    cuts.dedup();
    let cap = writer.remaining().map_or(content.len(), |rem| content.len().min(rem));
    let mut out = String::with_capacity(cap);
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
            if open_nowrap.take().is_some() { writer.push_str(&mut out, "</span>")?; }
            if open_link.is_some() { writer.push_str(&mut out, "</a>")?; }
            if let Some(k) = link && let Some(href) = &hrefs[k] {
                writer.push_str(&mut out, "<a href=\"")?;
                writer.push_escaped(&mut out, href)?;
                writer.push_str(&mut out, "\">")?;
            }
            open_link = link;
        }
        if nowrap != open_nowrap {
            if open_nowrap.is_some() { writer.push_str(&mut out, "</span>")?; }
            if nowrap.is_some() { writer.push_str(&mut out, "<span style=\"white-space:pre\">")?; }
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
            style.push_str("text-transform:"); style.push_str(tt); style.push(';');
        }
        let mut span_ul = None;
        if spec.spans.is_color_shared() {
            if let Some(c) = spec.spans.color_in_range(a, b) {
                style.push_str("color:"); write_color(&mut style, c); style.push(';');
            }
        } else if let Some(s) = spec.spans.iter().rev().find(|s| (s.start as usize) <= a && b <= s.end as usize) {
            if let Some(w) = s.weight { push_css_num(&mut style, "font-weight:", w); }
            if s.mono { style.push_str("font-family:var(--rune-mono);"); }
            if let Some(z) = s.size { push_css_px(&mut style, "font-size:", z); }
            if let Some(c) = s.color { style.push_str("color:"); write_color(&mut style, c); style.push(';'); }
            if let Some(c) = s.bg { style.push_str("background:"); write_color(&mut style, c); push_css_px(&mut style, ";border-radius:3px;padding:0 ", s.bg_pad); }
            if s.italic { style.push_str("font-style:italic;"); }
            span_ul = s.underline;
        }
        super::deco::write_text_decorations(&mut style, spec, a, b, span_ul);
        let (mut span_fam, mut span_baseline, mut span_expand_lh, mut span_lhm, mut span_letter_spacing) = (None, None, false, None, None);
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
                crate::text::LineHeightMode::Relative => push_css_num(&mut style, "line-height:", if spec.style.size > 0.0 { spec.style.line_px() / spec.style.size } else { 1.25 }),
                crate::text::LineHeightMode::Absolute => push_css_px(&mut style, "line-height:", spec.style.line_px()),
                crate::text::LineHeightMode::FontMetrics => style.push_str("line-height:normal;"),
                crate::text::LineHeightMode::TopAligned => { push_css_px(&mut style, "line-height:", spec.style.line_px()); style.push_str("vertical-align:top;"); }
            }
        } else if spec.cold.line_height_mode == crate::text::LineHeightMode::TopAligned && !style.is_empty() {
            style.push_str("vertical-align:top;");
        }
        match span_fam {
            Some(crate::text::SpanFamily::Sans) => style.push_str("font-family:var(--rune-sans);"),
            Some(crate::text::SpanFamily::Mono) => style.push_str("font-family:var(--rune-mono);"),
            Some(crate::text::SpanFamily::SystemMono) => style.push_str("font-family:ui-monospace,monospace;"),
            Some(crate::text::SpanFamily::Named(list)) => {
                let clean = sanitize_span_family(list);
                if !clean.is_empty() {
                    style.push_str("font-family:");
                    style.push_str(&clean);
                    style.push_str(",var(--rune-sans);");
                }
            }
            None => {}
        }
        if !span_feats.is_empty() {
            let mut wrote = false;
            for (tag, val) in &span_feats {
                if tag.iter().all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b' '))
                    && let Ok(t) = std::str::from_utf8(tag)
                {
                    if !wrote {
                        style.push_str("font-feature-settings:");
                        wrote = true;
                    } else {
                        style.push(',');
                    }
                    style.push('\''); style.push_str(t); style.push_str("' "); write_u64(&mut style, u64::from(*val));
                }
            }
            if wrote { style.push(';'); }
        }
        if let Some(ls) = span_letter_spacing { push_css_px(&mut style, "letter-spacing:", ls); }
        if let Some(off) = span_baseline && off != 0.0 {
            push_css_px(&mut style, "vertical-align:", off);
            if !span_expand_lh { style.push_str("line-height:0;"); }
        }
        if style.is_empty() {
            writer.push_escaped(&mut out, &text)?;
        } else {
            writer.push_str(&mut out, "<span style=\"")?;
            writer.push_escaped(&mut out, style.trim_end_matches(';'))?;
            writer.push_str(&mut out, "\">")?;
            writer.push_escaped(&mut out, &text)?;
            writer.push_str(&mut out, "</span>")?;
        }
    }
    if open_nowrap.is_some() { writer.push_str(&mut out, "</span>")?; }
    if open_link.is_some() { writer.push_str(&mut out, "</a>")?; }
    Ok(out)
}
