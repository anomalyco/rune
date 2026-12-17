//! Icons: a subset of SVG (path, rect, circle, ellipse, line, polyline, polygon; fill/stroke, caps, joins, evenodd,
//! `opacity`, `fill-opacity`, `stroke-opacity`; groups, whose paint attributes their elements
//! inherit and whose `opacity` fades them as one; `transform` on groups and elements;
//! `<clipPath>` definitions and `clip-path="url(#...)"` on groups and shapes). What
//! `defs`, `clipPath`, `mask` and the like hold doesn't paint directly.

pub(crate) use rune_svg::aaa;
pub(crate) mod anim;
pub(crate) mod area;
mod clip;
pub(crate) mod color;
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser", not(feature = "svg")))]
#[path = "icon/color_canvas/web.rs"]
mod color_canvas;
#[cfg(all(test, feature = "svg"))]
#[path = "icon/color_canvas_tests.rs"]
mod color_canvas_tests;
mod convex;
mod dash;
pub(crate) mod dynamic;
pub(crate) mod stroke_scale;
mod view_box;

pub use dynamic::{
    DynamicIconCache, DynamicIconError, DynamicIconId, DynamicIconLimits, IconCacheKey,
    IconSource, OwnedIcon,
};
pub use rune_image::{
    SanitizedSvg, SvgDiagnostic, SvgDiagnosticKind, SvgLimits, admit_icon_svg, sanitize_svg,
};

use std::sync::atomic::{AtomicBool, Ordering};

use rune_svg::{Cap, Fill, Join, Point, Transform};

use super::{Atlas, Rasterized};

/// An SVG icon body as found in `@opencode/ui`'s catalog, drawn in its element's colour.
///
/// For square `0 0 view view` fragments, set `view` and pass the inner elements in `body`. For a
/// non-square or non-zero-origin viewBox, wrap `body` in a root `<svg viewBox="min-x min-y w h">`
/// (or use [`Icon::svg`]): Rune fits and centres it inside the icon's square box following SVG's
/// default `preserveAspectRatio="xMidYMid meet"`. A body that names its own colours (`fill="#…"`,
/// gradients), such as a file-type badge, draws in them instead, as full SVG (`use`, clips,
/// gradients).
#[derive(Debug)]
pub struct Icon {
    pub name: &'static str,
    pub view: f32,
    pub body: &'static str,
}

impl Icon {
    /// An SVG icon whose `body` is a root `<svg viewBox="...">...</svg>` (square, non-square, or
    /// with a non-zero origin). Equivalent to `Icon { name, view: 0.0, body }`.
    pub const fn svg(name: &'static str, body: &'static str) -> Self {
        Self { name, view: 0.0, body }
    }

    /// The resolved `[min_x, min_y, width, height]` viewBox used to map this icon into its square
    /// box: parsed from a root `<svg viewBox="...">` in `body` when present, otherwise
    /// `[0.0, 0.0, self.view, self.view]`. Returns `None` if the viewBox is missing, malformed,
    /// non-positive, or exceeds the viewBox dimension cap.
    pub fn view_box(&self) -> Option<[f32; 4]> {
        view_box::resolve(self.body, self.view)
    }

    /// Validates an untrusted restricted icon SVG through [`admit_icon_svg`] and returns an
    /// owned, refcounted [`OwnedIcon`] backed by `Arc<str>` (zero `Box::leak`).
    pub fn from_restricted_svg(
        name: impl Into<std::sync::Arc<str>>,
        raw_svg: &str,
    ) -> Result<OwnedIcon, SvgDiagnostic> {
        OwnedIcon::from_restricted_svg(name, raw_svg)
    }

    /// Like [`Self::from_restricted_svg`], enforcing caller-supplied [`SvgLimits`].
    pub fn from_restricted_svg_with_limits(
        name: impl Into<std::sync::Arc<str>>,
        raw_svg: &str,
        limits: &SvgLimits,
    ) -> Result<OwnedIcon, SvgDiagnostic> {
        OwnedIcon::from_restricted_svg_with_limits(name, raw_svg, limits)
    }
}

/// What draws in place of each icon: an app's alternative icon set (`set_icon_swap`).
type Swap = fn(&Icon) -> Option<&'static Icon>;

static SWAP: std::sync::RwLock<Option<Swap>> = std::sync::RwLock::new(None);
/// Fast-path flag: false when no swap is installed, avoiding `SWAP.read()` on every icon lookup.
static SWAP_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Draws each icon `swap` gives another for as that one, and every icon as itself with `None`:
/// an alternative icon set an app's setting turns on, such as Desktop's New icons. Every window
/// draws its next frame with it; an icon keeps its element's size unless [set_icon_swap_size]
/// gives swapped ones another.
pub fn set_icon_swap(swap: Option<Swap>) {
    *SWAP.write().unwrap_or_else(std::sync::PoisonError::into_inner) = swap;
    SWAP_ACTIVE.store(swap.is_some(), Ordering::Release);
}

/// The size a swapped icon's element takes for the size it's asked for (`set_icon_swap_size`).
type SwapSize = fn(f32) -> f32;

static SWAP_SIZE: std::sync::RwLock<Option<SwapSize>> = std::sync::RwLock::new(None);

/// Sizes the elements of the icons the swap draws others for: `size` takes the points asked for
/// and gives the element's, such as Desktop's New icons, drawn on a 16 pt grid, which stay 16 pt
/// where the icons they replace shrink to 14. Elements made after the call take it, and views
/// build again (every `memo` included) once it or the swap changes. Icons the swap leaves alone
/// keep their size.
pub fn set_icon_swap_size(size: Option<SwapSize>) {
    *SWAP_SIZE.write().unwrap_or_else(std::sync::PoisonError::into_inner) = size;
}

/// `icon`, or what the icon swap draws in its place.
#[inline]
pub(crate) fn swapped(icon: &'static Icon) -> &'static Icon {
    if !SWAP_ACTIVE.load(Ordering::Acquire) {
        return icon;
    }
    let swap = *SWAP.read().unwrap_or_else(std::sync::PoisonError::into_inner);
    swap.and_then(|f| f(icon)).unwrap_or(icon)
}

/// The points an element for `icon` takes when asked for `size` (`set_icon_swap_size`).
#[doc(hidden)]
pub fn swapped_size(icon: &'static Icon, size: f32) -> f32 {
    let Some(grow) = *SWAP_SIZE.read().unwrap_or_else(std::sync::PoisonError::into_inner) else { return size };
    if std::ptr::eq(swapped(icon), icon) { size } else { grow(size) }
}

/// Which icon swap and swap size are on, for memos to build again when either changes.
#[doc(hidden)]
pub fn swap_state() -> (usize, usize) {
    (swap_id(), SWAP_SIZE.read().unwrap_or_else(std::sync::PoisonError::into_inner).map_or(0, |f| f as usize))
}

/// Which icon swap is on, for a cached layer's paint state.
#[doc(hidden)]
pub fn swap_id() -> usize {
    if !SWAP_ACTIVE.load(Ordering::Acquire) {
        return 0;
    }
    SWAP.read().unwrap_or_else(std::sync::PoisonError::into_inner).map_or(0, |f| f as usize)
}

fn attr<'a>(el: &'a str, name: &str) -> Option<&'a str> {
    let bytes = el.as_bytes();
    let mut i = usize::from(bytes.first() == Some(&b'<'));
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'>' | b'/') {
        i += 1;
    }
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'>' || (bytes[i] == b'/' && bytes.get(i + 1).is_none_or(|&b| b == b'>')) {
            return None;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'>' | b'/' | b'"' | b'\'')
        {
            i += 1;
        }
        let key = &el[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'=') {
            if matches!(bytes.get(i), Some(b'"' | b'\'')) {
                i = view_box::skip_quoted(bytes, i)?;
            } else if name_start == i {
                i += 1;
            }
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if !matches!(bytes.get(i), Some(b'"' | b'\'')) {
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'>' | b'/') {
                i += 1;
            }
            continue;
        }
        let val_start = i + 1;
        let after_q = view_box::skip_quoted(bytes, i)?;
        if !key.is_empty() && key == name {
            return Some(&el[val_start..after_q - 1]);
        }
        i = after_q;
    }
    None
}

fn num(el: &str, name: &str) -> f32 {
    attr(el, name)
        .and_then(|v| v.trim_end_matches("px").parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
}

/// SVG path data for one icon element, in viewBox units.
fn element_path(el: &str) -> Option<String> {
    let tag = el.trim_start_matches('<').split_whitespace().next()?;
    Some(match tag {
        "path" => attr(el, "d")?.to_owned(),
        "rect" => {
            let (x, y, w, h) = (num(el, "x"), num(el, "y"), num(el, "width"), num(el, "height"));
            let r = num(el, "rx").min(w / 2.0).min(h / 2.0);
            if r <= 0.0 {
                format!("M{x} {y}h{w}v{h}h{}Z", -w)
            } else {
                format!(
                    "M{} {y}h{}a{r} {r} 0 0 1 {r} {r}v{}a{r} {r} 0 0 1 {} {r}h{}a{r} {r} 0 0 1 {} {}v{}a{r} {r} 0 0 1 {r} {}Z",
                    x + r,
                    w - 2.0 * r,
                    h - 2.0 * r,
                    -r,
                    -(w - 2.0 * r),
                    -r,
                    -r,
                    -(h - 2.0 * r),
                    -r
                )
            }
        }
        "circle" | "ellipse" => {
            let (cx, cy) = (num(el, "cx"), num(el, "cy"));
            let (rx, ry) = if tag == "circle" { (num(el, "r"), num(el, "r")) } else { (num(el, "rx"), num(el, "ry")) };
            format!("M{} {cy}a{rx} {ry} 0 1 0 {} 0a{rx} {ry} 0 1 0 {} 0Z", cx - rx, 2.0 * rx, -2.0 * rx)
        }
        "line" => format!("M{} {}L{} {}", num(el, "x1"), num(el, "y1"), num(el, "x2"), num(el, "y2")),
        "polyline" | "polygon" => {
            let p = numbers(attr(el, "points")?);
            let mut d: String =
                p.as_chunks::<2>().0.iter().enumerate().map(|(i, [x, y])| format!("{}{x} {y}", if i == 0 { 'M' } else { 'L' })).collect();
            if tag == "polygon" {
                d.push('Z');
            }
            d
        }
        _ => return None,
    })
}

/// An element Blink draws as the shape it is rather than as a path: a circle or ellipse
/// (`drawOval`), or a rect (`drawRect`, or `addRRect` with round corners), in viewBox units.
fn element_shape(el: &str) -> Option<area::Shape<'static>> {
    let tag = el.trim_start_matches('<').split_whitespace().next()?;
    match tag {
        "circle" => {
            let r = num(el, "r");
            (r > 0.0).then(|| area::Shape::Oval { center: Point::new(num(el, "cx"), num(el, "cy")), radii: Point::new(r, r) })
        }
        "ellipse" => {
            let (rx, ry) = (num(el, "rx"), num(el, "ry"));
            (rx > 0.0 && ry > 0.0).then(|| area::Shape::Oval { center: Point::new(num(el, "cx"), num(el, "cy")), radii: Point::new(rx, ry) })
        }
        "rect" => {
            let (x, y, w, h) = (num(el, "x"), num(el, "y"), num(el, "width"), num(el, "height"));
            let r = num(el, "rx").min(w / 2.0).min(h / 2.0);
            let ry = attr(el, "ry").map_or(r, |_| num(el, "ry").min(h / 2.0));
            (r == 0.0 || ry == r).then(|| area::Shape::Rounded { lo: Point::new(x, y), hi: Point::new(x + w, y + h), r: r.max(0.0) })
        }
        _ => None,
    }
}

/// Which way an icon's drawing faces.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Facing {
    /// As drawn.
    Upright,
    /// Mirrored left to right: a directional icon in a right-to-left element (`El::mirror_in_rtl`).
    Mirrored,
}

/// `icon` drawn `size` device pixels across (its viewBox's scale) on a `px` × `px` canvas,
/// `px` the size rounded up, so an icon at a fractional size keeps its exact scale and its canvas
/// lands 1:1 on the device grid, as Chromium paints an SVG at its scale from a snapped origin.
pub(super) fn rasterize_icon(icon: dynamic::IconData<'_>, (px, size): (u32, f32), facing: Facing, stroke_scale: f32, atlas: &mut Atlas) -> Rasterized {
    if px == 0 {
        return Rasterized::Empty;
    }
    if px.saturating_add(4) > super::ATLAS_SIZE {
        return Rasterized::Unplaced;
    }
    let mut cov = icon_coverage_at(icon, px, size, Point::new(0.0, 0.0), stroke_scale);
    if facing == Facing::Mirrored {
        cov.chunks_exact_mut(px as usize).for_each(<[u8]>::reverse);
    }
    if !cov.iter().any(|&c| c != 0) {
        return Rasterized::Empty;
    }
    match atlas.put_bordered(px, &cov) {
        Some((g, _)) => Rasterized::Placed(g),
        None => Rasterized::Unplaced,
    }
}

/// What an open element hands the ones inside it: its transform to device pixels, whether they
/// paint at all, and the group whose paint attributes they inherit.
struct Scope<'a> {
    ctm: Transform,
    paints: bool,
    group: Option<&'a str>,
    /// It fades what it holds as one (`opacity` on a group): drawn into its own layer.
    layer: bool,
}

/// Paint attributes SVG passes from a group to the elements inside it.
const INHERITED: [&str; 11] = [
    "fill", "stroke", "stroke-width", "stroke-linecap", "stroke-linejoin", "stroke-miterlimit", "fill-rule", "fill-opacity", "stroke-opacity", "stroke-dasharray", "stroke-dashoffset",
];

/// The largest canvas `icon_coverage` draws, in device pixels: an icon is placed on an atlas
/// page or not at all, and a hostile size must not ask for gigabytes.
const MAX_ICON_PX: u32 = 8192;

/// `icon`'s coverage at `px` × `px` device pixels, row-major, as the glyph atlas stores it.
pub fn icon_coverage(icon: &Icon, px: u32) -> Vec<u8> {
    icon_coverage_at(dynamic::IconData::from_icon(icon), px, px as f32, Point::new(0.0, 0.0), 1.0)
}

/// `icon`'s coverage at `px` × `px` device pixels for either a static or dynamic [`IconSource`].
pub fn icon_coverage_source(icon: &IconSource, px: u32) -> Vec<u8> {
    let (data, _) = icon.resolved();
    icon_coverage_at(data, px, px as f32, Point::new(0.0, 0.0), 1.0)
}

pub(crate) fn icon_coverage_data(icon: dynamic::IconData<'_>, px: u32, stroke_scale: f32) -> Vec<u8> {
    icon_coverage_at(icon, px, px as f32, Point::new(0.0, 0.0), stroke_scale)
}

/// [`icon_coverage`] with every stroked element's `stroke-width` multiplied by `stroke_scale`
/// (sanitized and quantized identically to `El::icon_stroke_scale`).
pub fn icon_coverage_scaled(icon: &Icon, px: u32, stroke_scale: f32) -> Vec<u8> {
    let (_, scale) = stroke_scale::quantize(stroke_scale);
    icon_coverage_at(dynamic::IconData::from_icon(icon), px, px as f32, Point::new(0.0, 0.0), scale)
}

/// [`icon_coverage`] as Chromium covers it drawn with its top-left at `origin` device pixels:
/// where a path lands changes how its float steps round (`super::area::render_aaa`). For probes
/// that compare with Chromium's pixels; Rune draws every icon at 0.
#[doc(hidden)]
pub fn icon_coverage_placed(icon: &Icon, px: u32, origin: [f32; 2]) -> Vec<u8> {
    icon_coverage_at(dynamic::IconData::from_icon(icon), px, px as f32, Point::new(origin[0], origin[1]), 1.0)
}

/// Hard finiteness and magnitude bound on a composed device-space transform so nested scales or
/// translations can never overflow fixed-point rasterization or `PathStroker`.
pub(super) fn ctm_is_safe(ctm: Transform) -> bool {
    let vals = [ctm.xx, ctm.xy, ctm.yx, ctm.yy, ctm.x, ctm.y];
    vals.iter().all(|v| v.is_finite())
        && ctm.xx.abs().max(ctm.xy.abs()).max(ctm.yx.abs()).max(ctm.yy.abs()) <= 4096.0
        && ctm.x.abs().max(ctm.y.abs()) <= 65_536.0
}

/// Paints one monochrome shape into `into` (via scratch `buf`) with Chromium's Ganesh/AAA op
/// selection. Shared by both static icons and compiled animated icons.
#[allow(clippy::too_many_arguments)]
fn paint_shape(
    shape: &area::Shape<'_>,
    ctm: Transform,
    origin: Point,
    px: u32,
    pen: Option<&area::Pen>,
    fill: Fill,
    alpha: f32,
    buf: &mut [u8],
    into: &mut [u8],
) {
    paint_shape_clipped(shape, ctm, origin, px, pen, fill, alpha, None, buf, into);
}

#[allow(clippy::too_many_arguments)]
fn paint_shape_clipped(
    shape: &area::Shape<'_>,
    ctm: Transform,
    origin: Point,
    px: u32,
    pen: Option<&area::Pen>,
    fill: Fill,
    alpha: f32,
    clip_mask: Option<&[u8]>,
    buf: &mut [u8],
    into: &mut [u8],
) {
    if alpha <= 0.0 || !ctm_is_safe(ctm) {
        return;
    }
    let dirty = match area::op(shape, ctm, pen) {
        area::Op::Hairline(width) => {
            let placed = Transform { x: ctm.x + origin.x, y: ctm.y + origin.y, ..ctm };
            area::render_hairline(shape, placed, width, [origin.x, origin.y], px, buf)
        }
        area::Op::Path => area::render_aaa_dirty(shape, pen, fill, ctm, origin, px, buf),
        area::Op::ConvexStroke => match pen {
            Some(p) => area::render_convex_stroke(shape, p, fill, ctm, origin, px, buf),
            None => area::render_aaa_dirty(shape, pen, fill, ctm, origin, px, buf),
        },
        op => op.render(px, buf),
    };
    let Some(rect) = dirty else {
        return;
    };
    if let Some(mask) = clip_mask {
        clip::mul_mask_rect(buf, mask, px as usize, rect);
    }
    union_rect(into, buf, px as usize, rect, alpha);
}

/// An isolated group layer for group `opacity` and/or `clip-path`.
struct Layer {
    buf: Vec<u8>,
    alpha: f32,
    clip: Option<Vec<u8>>,
}

fn pop_layer(layers: &mut Vec<Layer>, acc: &mut [u8]) {
    if let Some(mut top) = layers.pop() {
        if let Some(mask) = &top.clip {
            clip::mul_mask(&mut top.buf, mask);
        }
        union(layers.last_mut().map_or(acc, |l| &mut l.buf), &top.buf, top.alpha);
    }
}

/// `icon`'s coverage drawn `size` device pixels across, from the top-left of a `px` × `px`
/// canvas placed at `origin`. For animated monochrome icons (e.g. under reduced motion), renders
/// the exact `t = 0` resting frame via [`anim::AnimatedIcons::render_rest_coverage`]; if an
/// animated icon fails hostile-input compilation it returns empty coverage rather than falling
/// back to the static parser.
fn icon_coverage_at(icon: dynamic::IconData<'_>, px: u32, size: f32, origin: Point, stroke_scale: f32) -> Vec<u8> {
    if px == 0 || px > MAX_ICON_PX || icon.body.len() > 256 * 1024 {
        return Vec::new();
    }
    let mut acc = vec![0u8; px as usize * px as usize];
    let Some(vb) = icon.view_box() else {
        return acc;
    };
    if icon.body.contains("<animate") || icon.body.contains("<set") {
        match anim::AnimatedIcons::render_rest_coverage(icon, px, size, origin, stroke_scale) {
            anim::RestCoverage::Rendered(cov) => return cov,
            anim::RestCoverage::Rejected => return acc,
            anim::RestCoverage::StaticFallback => {}
        }
    }
    let clip_defs = clip::ClipDefs::parse(icon.body);
    let canvas_len = (px as usize).saturating_mul(px as usize);
    // Each open group with an `opacity` and/or `clip-path`: what it holds so far, opacity, clip mask.
    let mut layers: Vec<Layer> = Vec::new();
    let mut buf = vec![0u8; canvas_len];
    let vb_diag = dash::view_box_diagonal(vb);
    let root = Scope { ctm: view_box::transform(vb, size), paints: true, group: None, layer: false };
    let mut scopes: Vec<Scope> = Vec::new();
    let mut elements = 0usize;
    let mut rest = icon.body;
    while let Some(el) = clip::next_tag(&mut rest) {
        if el.starts_with("</") {
            if scopes.pop().is_some_and(|sc| sc.layer) {
                pop_layer(&mut layers, &mut acc);
            }
            continue;
        }
        elements += 1;
        if elements > 1024 || scopes.len() >= 64 {
            break;
        }
        let tag = el.trim_start_matches('<').split_whitespace().next().unwrap_or("").trim_end_matches('/');
        let open = !el.ends_with('/');
        let up = scopes.last().unwrap_or(&root);
        let ctm = attr(el, "transform").map_or(up.ctm, |t| then(transform(t), up.ctm));
        let mut paints = up.paints && ctm_is_safe(ctm) && attr(el, "display") != Some("none") && !NON_RENDERING.contains(&tag);
        if tag == "g" || tag == "a" || tag == "svg" {
            if open {
                let alpha = opacity(attr(el, "opacity"));
                let clip_mask = if paints && !clip_defs.is_empty() {
                    clip::clip_path_ref(el).and_then(|id| clip_defs.resolve_group_mask(id, ctm, origin, px, rest))
                } else {
                    None
                };
                if clip_mask.as_deref().is_some_and(clip::is_empty_mask) {
                    paints = false;
                }
                let needs_layer = paints && (alpha < 1.0 || clip_mask.is_some());
                let layer = if needs_layer && layers.len() < clip::MAX_LAYERS {
                    layers.push(Layer { buf: vec![0u8; canvas_len], alpha, clip: clip_mask });
                    true
                } else {
                    if clip_mask.is_some() {
                        // Never leak unclipped pixels if nesting exceeds MAX_LAYERS.
                        paints = false;
                    }
                    false
                };
                scopes.push(Scope { ctm, paints, group: Some(el), layer });
            }
            continue;
        }
        if open {
            scopes.push(Scope { ctm, paints: false, group: None, layer: false });
        }
        if !paints {
            continue;
        }
        let Some(d) = element_path(el) else { continue };
        if d.len() > 128 * 1024 {
            continue;
        }
        // Skia's elements: an arc stays the conics Blink's `SkPath::arcTo` makes.
        let d = convex::parse(&d);
        let clip_mask = if !clip_defs.is_empty() {
            clip::clip_path_ref(el)
                .and_then(|id| clip_defs.resolve_shape_mask(id, ctm, origin, px, || clip::shape_bbox(el, &d)))
        } else {
            None
        };
        if clip_mask.as_deref().is_some_and(clip::is_empty_mask) {
            continue;
        }
        // The element's own attribute, else the innermost group's that sets it.
        let get = |name: &str| {
            attr(el, name).or_else(|| {
                scopes.iter().rev().filter_map(|sc| sc.group).find_map(|g| attr(g, name)).filter(|_| INHERITED.contains(&name))
            })
        };
        let stroke = get("stroke").is_some_and(|v| v != "none");
        let fill = get("fill").map_or(!stroke, |v| v != "none");
        let whole = opacity(attr(el, "opacity"));
        let into = layers.last_mut().map_or(&mut acc, |l| &mut l.buf);
        let shape = element_shape(el).unwrap_or(area::Shape::Path(d.as_slice()));
        let mut combined_buf = (clip_mask.is_some() && fill && stroke).then(|| vec![0u8; canvas_len]);
        let direct_clip = if combined_buf.is_some() { None } else { clip_mask.as_deref() };
        let target: &mut [u8] = combined_buf.as_deref_mut().unwrap_or(into);
        if fill {
            let rule = if get("fill-rule") == Some("evenodd") { Fill::EvenOdd } else { Fill::NonZero };
            paint_shape_clipped(&shape, ctm, origin, px, None, rule, whole * opacity(get("fill-opacity")), direct_clip, &mut buf, target);
        }
        if stroke {
            let raw_w = get("stroke-width")
                .and_then(|v| v.trim_end_matches("px").parse::<f32>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(1.0f32);
            let non_scaling = attr(el, "vector-effect").is_some_and(|v| v.trim() == "non-scaling-stroke");
            let w = if non_scaling { raw_w } else { raw_w * stroke_scale };
            if w.is_finite() && w > 0.0 {
                let cap = match get("stroke-linecap") {
                    Some("round") => Cap::Round,
                    Some("square") => Cap::Square,
                    _ => Cap::Butt,
                };
                let join = match get("stroke-linejoin") {
                    Some("round") => Join::Round,
                    Some("bevel") => Join::Bevel,
                    _ => Join::Miter,
                };
                let miter_limit = get("stroke-miterlimit")
                    .and_then(|v| v.parse::<f32>().ok())
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(4.0);
                let dash_array = attr(el, "stroke-dasharray")
                    .and_then(|v| dash::parse_dash_array(v, vb_diag, false))
                    .or_else(|| {
                        scopes.iter().rev().filter_map(|sc| sc.group).find_map(|g| {
                            attr(g, "stroke-dasharray").and_then(|v| dash::parse_dash_array(v, vb_diag, false))
                        })
                    });
                let dash = dash_array.filter(|arr| !arr.is_none()).map(|array| {
                    let offset = attr(el, "stroke-dashoffset")
                        .and_then(|v| dash::parse_dash_len(v, vb_diag, true))
                        .or_else(|| {
                            scopes.iter().rev().filter_map(|sc| sc.group).find_map(|g| {
                                attr(g, "stroke-dashoffset").and_then(|v| dash::parse_dash_len(v, vb_diag, true))
                            })
                        })
                        .unwrap_or(0.0);
                    let path_length = attr(el, "pathLength").and_then(dash::parse_path_length);
                    dash::StrokeDashSpec { array, offset, path_length }
                });
                // The transform scales the width with the geometry.
                let pen = area::Pen { width: w, cap, join, miter_limit, dash };
                paint_shape_clipped(&shape, ctm, origin, px, Some(&pen), Fill::NonZero, whole * opacity(get("stroke-opacity")), direct_clip, &mut buf, target);
            }
        }
        if let (Some(mut shape_acc), Some(mask)) = (combined_buf, clip_mask.as_deref()) {
            clip::mul_mask(&mut shape_acc, mask);
            union(into, &shape_acc, 1.0);
        }
    }
    // A group left open still ends at the body's end.
    while !layers.is_empty() {
        pop_layer(&mut layers, &mut acc);
    }
    acc
}

/// Elements whose contents are referenced, not drawn where they stand.
const NON_RENDERING: [&str; 15] = [
    "defs", "clipPath", "mask", "symbol", "linearGradient", "radialGradient", "pattern", "marker", "filter", "title",
    "desc", "metadata", "style", "script", "foreignObject",
];

/// Coverage `top` at `alpha` over `acc`, as overlapping ink adds up.
pub(super) fn union(acc: &mut [u8], top: &[u8], alpha: f32) {
    for (a, &b) in acc.iter_mut().zip(top) {
        let (fa, fb) = (*a as u32, (b as f32 * alpha).round() as u32);
        *a = (fa + fb - fa * fb / 255).min(255) as u8;
    }
}

/// Coverage `top` at `alpha` over `acc` over the half-open rectangle `[x0, y0, x1, y1]`
/// within a row-major buffer of width `stride`, skipping transparent source pixels.
pub(super) fn union_rect(acc: &mut [u8], top: &[u8], stride: usize, rect: [u32; 4], alpha: f32) {
    let [x0, y0, x1, y1] = rect.map(|v| v as usize);
    for y in y0..y1 {
        let start = y * stride + x0;
        let end = y * stride + x1;
        for (a, &b) in acc[start..end].iter_mut().zip(&top[start..end]) {
            if b == 0 {
                continue;
            }
            let (fa, fb) = (*a as u32, (b as f32 * alpha).round() as u32);
            *a = (fa + fb - fa * fb / 255).min(255) as u8;
        }
    }
}

/// An opacity attribute (`0.5` or `50%`), clamped; 1 when absent or unreadable.
fn opacity(v: Option<&str>) -> f32 {
    let Some(v) = v.map(str::trim) else { return 1.0 };
    let n = match v.strip_suffix('%') {
        Some(p) => p.trim().parse::<f32>().map(|p| p / 100.0),
        None => v.parse::<f32>(),
    };
    n.ok().filter(|n| n.is_finite()).map_or(1.0, |n| n.clamp(0.0, 1.0))
}

/// An SVG `transform` list as one transform from the element's units to its parent's: the
/// rightmost function applies first, as SVG composes them.
fn transform(list: &str) -> Transform {
    let mut m = Transform::IDENTITY;
    for item in list.split(')') {
        let Some((name, args)) = item.split_once('(') else { continue };
        let a = numbers(args);
        let at = |i: usize| a.get(i).copied().unwrap_or(0.0);
        let t = match name.trim().trim_start_matches(',').trim() {
            "matrix" if a.len() == 6 => Transform::new(a[0], a[1], a[2], a[3], a[4], a[5]),
            "translate" => Transform::translation(at(0), at(1)),
            "scale" => Transform::scale(at(0), a.get(1).copied().unwrap_or(at(0))),
            "rotate" => {
                // In double, as Blink's `AffineTransform` is: a quarter turn's cosine is then 6e-17,
                // not f32's -4e-8, which is enough to tip a flat edge onto the next quarter pixel.
                let (sin, cos) = (at(0) as f64).to_radians().sin_cos();
                let (cx, cy) = (at(1) as f64, at(2) as f64);
                // translate(cx cy) rotate(a) translate(-cx -cy)
                let (tx, ty) = (cx - cos * cx + sin * cy, cy - sin * cx - cos * cy);
                Transform::new(cos as f32, sin as f32, -sin as f32, cos as f32, tx as f32, ty as f32)
            }
            "skewX" => Transform::new(1.0, 0.0, at(0).to_radians().tan(), 1.0, 0.0, 0.0),
            "skewY" => Transform::new(1.0, at(0).to_radians().tan(), 0.0, 1.0, 0.0, 0.0),
            _ => continue,
        };
        m = then(t, m);
    }
    m
}

/// Composes `a`, then `b` (`p -> b(a(p))`), matching `Transform::transform_point`.
pub(super) fn then(a: Transform, b: Transform) -> Transform {
    Transform::new(
        a.xx * b.xx + a.xy * b.yx,
        a.xx * b.xy + a.xy * b.yy,
        a.yx * b.xx + a.yy * b.yx,
        a.yx * b.xy + a.yy * b.yy,
        a.x * b.xx + a.y * b.yx + b.x,
        a.x * b.xy + a.y * b.yy + b.y,
    )
}

/// The numbers in a transform's arguments or a `points` list, which commas, spaces or a sign
/// separate.
///
/// Each number is a contiguous slice of `s` (separators never join one), so it parses in place
/// without an owned scratch `String`.
fn numbers(s: &str) -> Vec<f32> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut prev = ' ';
    for (i, c) in s.char_indices() {
        let sep = c == ',' || c.is_whitespace();
        let starts = (c == '-' || c == '+') && !matches!(prev, 'e' | 'E');
        if sep || (starts && start < i) {
            out.extend(s[start..i].parse::<f32>().ok().filter(|v| v.is_finite()));
            start = if sep { i + c.len_utf8() } else { i };
        }
        prev = c;
    }
    out.extend(s[start..].parse::<f32>().ok().filter(|v| v.is_finite()));
    out
}

#[cfg(test)]
mod clip_tests;
#[cfg(test)]
mod dash_tests;
#[cfg(test)]
mod stroke_scale_tests;
#[cfg(test)]
mod tests;
