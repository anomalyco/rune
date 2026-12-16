#![forbid(unsafe_code)]
//! Pure-Rust SVG and SVGZ header probe and root-tag normalization for browser-native SVG
//! rasterization on `wasm32` when `rune-image`'s `svg` (`rune-svg`) feature is disabled.
//!
//! Enforces the same 32 MiB byte ceiling, bounded SVGZ decompression, 4096 px raster cap,
//! intrinsic dimension resolution, and `ImageLimits` pixel budget checks as `rune-svg`, without
//! pulling `rune-svg` into the WebAssembly bundle.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::ops::Range;

use crate::{ImageError, ImageLimits};

/// Maximum raw or decompressed SVG byte length: 32 MiB (matches `svg::imp::MAX_SVG_BYTES`).
const MAX_SVG_BYTES: usize = 32 << 20;
/// Maximum output raster side for SVG images (matches `svg::imp::MAX_SVG_SIDE`).
pub(crate) const MAX_SVG_SIDE: u32 = 4096;
/// Maximum UTF-8 byte prefix scanned while locating and parsing the root `<svg ...>` tag.
const MAX_HEADER_SCAN_BYTES: usize = 64 * 1024;
/// Maximum attributes accepted on the root `<svg ...>` opening tag.
const MAX_ROOT_ATTRS: usize = 128;

/// Validated SVG bytes and resolved intrinsic/target dimensions ready for browser `<img>` decode.
pub(crate) struct PreparedBrowserSvg<'a> {
    pub(crate) svg_bytes: Cow<'a, [u8]>,
    pub(crate) intrinsic: [f32; 2],
    pub(crate) target_width: u32,
    pub(crate) target_height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum SvgLength {
    Absolute(f32),
    Percent(f32),
    Relative,
    Invalid,
}

struct ParsedRootSvg {
    intrinsic: [f32; 2],
    exact_root_dims: Option<(f32, f32)>,
    prefixed: bool,
    has_xmlns: bool,
    has_view_box: bool,
    width_span: Option<Range<usize>>,
    height_span: Option<Range<usize>>,
    close_start: usize,
}

/// Computes the target raster `(width, height)` for an SVG with intrinsic CSS-pixel size
/// `intrinsic`, requested longest side `px` (`0` = 2× intrinsic), and `limits`.
///
/// Mirrors `svg::imp::svg_rgba_with_size_and_limits` so `Image::size` and `Image::intrinsic_size`
/// match whether the `svg` feature is enabled or browser-native rasterization is active.
pub(crate) fn raster_target(
    intrinsic: [f32; 2],
    px: u32,
    limits: ImageLimits,
) -> Result<(u32, u32), ImageError> {
    let [iw, ih] = intrinsic;
    if !iw.is_finite() || !ih.is_finite() || iw <= 0.0 || ih <= 0.0 {
        return Err(ImageError("empty SVG".into()));
    }
    let longest = iw.max(ih);
    let px = if px == 0 {
        (longest * 2.0).ceil().clamp(1.0, MAX_SVG_SIDE as f32) as u32
    } else {
        px.min(MAX_SVG_SIDE)
    };
    let k = px as f32 / longest;
    let w = ((iw * k).round() as u32).clamp(1, px);
    let h = ((ih * k).round() as u32).clamp(1, px);
    if !limits.fits(w, h, 4) {
        return Err(ImageError("SVG exceeds decoded pixel budget".into()));
    }
    Ok((w, h))
}

/// Pre-flights an SVG or SVGZ document's default 2× rasterized dimensions `(w, h)` against
/// `limits` without allocating a pixmap or touching the browser DOM.
pub(crate) fn probe_dimensions(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32), ImageError> {
    let raw = prepare_svg_utf8(bytes)?;
    let text = std::str::from_utf8(&raw).map_err(|_| ImageError("SVG is not UTF-8".into()))?;
    let root = parse_root_svg(text)?;
    raster_target(root.intrinsic, 0, limits)
}

/// Decompresses SVGZ if needed, validates the root `<svg ...>` header and `limits`, and ensures
/// `xmlns` plus explicit numeric `width`/`height` attributes are present when browsers require
/// them for isolated `<img>` + Canvas 2D rasterization.
pub(crate) fn prepare_for_browser<'a>(
    bytes: &'a [u8],
    px: u32,
    limits: ImageLimits,
) -> Result<PreparedBrowserSvg<'a>, ImageError> {
    let raw = prepare_svg_utf8(bytes)?;
    let text = std::str::from_utf8(&raw).map_err(|_| ImageError("SVG is not UTF-8".into()))?;
    let root = parse_root_svg(text)?;
    let (target_width, target_height) = raster_target(root.intrinsic, px, limits)?;

    let needs_xmlns = !root.has_xmlns;
    let dims_match_target = root.exact_root_dims.is_some_and(|(w, h)| {
        (w - target_width as f32).abs() < 1e-3 && (h - target_height as f32).abs() < 1e-3
    });

    if !needs_xmlns && dims_match_target {
        return Ok(PreparedBrowserSvg {
            svg_bytes: raw,
            intrinsic: root.intrinsic,
            target_width,
            target_height,
        });
    }

    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let mut append = String::new();
    if needs_xmlns {
        append.push_str(if root.prefixed {
            r#" xmlns:svg="http://www.w3.org/2000/svg""#
        } else {
            r#" xmlns="http://www.w3.org/2000/svg""#
        });
    }
    if !dims_match_target {
        let mut w_attr = String::with_capacity(20);
        write!(w_attr, r#"width="{target_width}""#).ok();
        if let Some(span) = root.width_span {
            edits.push((span, w_attr));
        } else {
            append.push(' ');
            append.push_str(&w_attr);
        }
        let mut h_attr = String::with_capacity(21);
        write!(h_attr, r#"height="{target_height}""#).ok();
        if let Some(span) = root.height_span {
            edits.push((span, h_attr));
        } else {
            append.push(' ');
            append.push_str(&h_attr);
        }
        if !root.has_view_box {
            write!(
                append,
                r#" viewBox="0 0 {} {}""#,
                fmt_dim(root.intrinsic[0]),
                fmt_dim(root.intrinsic[1]),
            )
            .ok();
        }
    }

    // At most two disjoint root attributes (`width` and `height`), so `span.start` is unique.
    rune_core::sort::small_sort_unstable_by(&mut edits, |(a, _), (b, _)| a.start < b.start);
    let mut out = String::with_capacity(text.len() + append.len() + 32);
    let mut cursor = 0usize;
    for (span, replacement) in edits {
        out.push_str(&text[cursor..span.start]);
        out.push_str(&replacement);
        cursor = span.end;
    }
    out.push_str(&text[cursor..root.close_start]);
    out.push_str(&append);
    out.push_str(&text[root.close_start..]);

    Ok(PreparedBrowserSvg {
        svg_bytes: Cow::Owned(out.into_bytes()),
        intrinsic: root.intrinsic,
        target_width,
        target_height,
    })
}

fn prepare_svg_utf8<'a>(bytes: &'a [u8]) -> Result<Cow<'a, [u8]>, ImageError> {
    if bytes.len() > MAX_SVG_BYTES {
        return Err(ImageError("SVG is too large".into()));
    }
    let raw = if bytes.starts_with(&[0x1f, 0x8b]) {
        Cow::Owned(crate::gzip::decompress(bytes, MAX_SVG_BYTES)?)
    } else {
        Cow::Borrowed(bytes)
    };
    if std::str::from_utf8(&raw).is_err() {
        return Err(ImageError("SVG is not UTF-8".into()));
    }
    Ok(raw)
}

fn fmt_dim(v: f32) -> String {
    let mut s = String::new();
    write!(s, "{v}").ok();
    s
}

#[cold]
#[inline(never)]
fn malformed_svg(msg: &str) -> ImageError {
    ImageError(format!("SVG: {msg}"))
}

fn skip_quoted(bytes: &[u8], start: usize, limit: usize) -> Option<usize> {
    let quote = *bytes.get(start)?;
    let mut i = start + 1;
    while i < limit {
        if bytes[i] == quote {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

fn skip_markup_decl(bytes: &[u8], mut i: usize, limit: usize) -> Option<usize> {
    while i < limit {
        match bytes[i] {
            b'"' | b'\'' => i = skip_quoted(bytes, i, limit)?,
            b'>' => return Some(i + 1),
            b'<' => return None,
            _ => i += 1,
        }
    }
    None
}

fn skip_doctype(text: &str, start: usize, limit: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if !bytes.get(start..limit)?.starts_with(b"<!DOCTYPE") {
        return None;
    }
    let mut i = start + 9;
    if !bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
        return None;
    }
    while i < limit && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= limit || matches!(bytes[i], b'>' | b'[' | b']' | b'<' | b'"' | b'\'') {
        return None;
    }
    let mut in_subset = false;
    while i < limit {
        match bytes[i] {
            b'"' | b'\'' => i = skip_quoted(bytes, i, limit)?,
            b'[' => {
                in_subset = true;
                i += 1;
                break;
            }
            b'>' => return Some(i + 1),
            b'<' => return None,
            _ => i += 1,
        }
    }
    if !in_subset {
        return None;
    }
    while i < limit {
        match bytes[i] {
            b']' => {
                i += 1;
                while i < limit && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                return (i < limit && bytes[i] == b'>').then_some(i + 1);
            }
            b'<' => {
                let rem = &text[i..limit];
                if let Some(after) = rem.strip_prefix("<!--") {
                    let end = after.find("-->")?;
                    i += 4 + end + 3;
                } else if let Some(after) = rem.strip_prefix("<?") {
                    let end = after.find("?>")?;
                    i += 2 + end + 2;
                } else if rem.starts_with("<!") {
                    i = skip_markup_decl(bytes, i + 2, limit)?;
                } else {
                    return None;
                }
            }
            b'"' | b'\'' => i = skip_quoted(bytes, i, limit)?,
            _ => i += 1,
        }
    }
    None
}

fn parse_root_svg(text: &str) -> Result<ParsedRootSvg, ImageError> {
    let bytes = text.as_bytes();
    let mut limit = bytes.len().min(MAX_HEADER_SCAN_BYTES);
    while limit > 0 && !text.is_char_boundary(limit) {
        limit -= 1;
    }

    let mut pos = if text.starts_with('\u{FEFF}') {
        '\u{FEFF}'.len_utf8()
    } else {
        0
    };
    let mut seen_doctype = false;

    loop {
        while pos < limit && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= limit {
            return Err(malformed_svg("missing root <svg> element"));
        }
        let rem = &text[pos..limit];
        if let Some(after) = rem.strip_prefix("<!--") {
            let Some(end) = after.find("-->") else {
                return Err(malformed_svg("unclosed XML comment"));
            };
            pos += 4 + end + 3;
            continue;
        }
        if let Some(after) = rem.strip_prefix("<?") {
            let Some(end) = after.find("?>") else {
                return Err(malformed_svg("unclosed processing instruction"));
            };
            pos += 2 + end + 2;
            continue;
        }
        if !seen_doctype && rem.starts_with("<!DOCTYPE") {
            pos =
                skip_doctype(text, pos, limit).ok_or_else(|| malformed_svg("malformed DOCTYPE"))?;
            seen_doctype = true;
            continue;
        }
        if rem.starts_with("<!") {
            return Err(malformed_svg("unexpected markup declaration"));
        }
        break;
    }

    let rem = &text[pos..limit];
    let (tag_len, prefixed) = if rem.starts_with("<svg:svg") {
        (8usize, true)
    } else if rem.starts_with("<svg") {
        (4usize, false)
    } else {
        return Err(malformed_svg("missing root <svg> element"));
    };

    let mut i = pos + tag_len;
    let Some(&after_tag) = bytes.get(i).filter(|_| i < limit) else {
        return Err(malformed_svg("unclosed root <svg> tag"));
    };
    if !after_tag.is_ascii_whitespace() && after_tag != b'>' && after_tag != b'/' {
        return Err(malformed_svg("missing root <svg> element"));
    }

    let mut has_xmlns = false;
    let mut view_box_raw: Option<&str> = None;
    let mut width_raw: Option<(&str, Range<usize>)> = None;
    let mut height_raw: Option<(&str, Range<usize>)> = None;
    let mut attr_count = 0usize;

    let close_start = loop {
        while i < limit && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= limit {
            return Err(malformed_svg("unclosed root <svg> tag"));
        }
        if bytes[i] == b'>' {
            break i;
        }
        if bytes[i] == b'/' {
            if i + 1 < limit && bytes[i + 1] == b'>' {
                break i;
            }
            return Err(malformed_svg("malformed root <svg> tag"));
        }
        attr_count += 1;
        if attr_count > MAX_ROOT_ATTRS {
            return Err(malformed_svg("too many attributes on root <svg>"));
        }
        let attr_start = i;
        while i < limit
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'>' | b'/')
        {
            i += 1;
        }
        let name = &text[attr_start..i];
        if name.is_empty() {
            return Err(malformed_svg("malformed attribute on root <svg>"));
        }
        while i < limit && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= limit || bytes[i] != b'=' {
            return Err(malformed_svg("malformed attribute on root <svg>"));
        }
        i += 1;
        while i < limit && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= limit || !matches!(bytes[i], b'"' | b'\'') {
            return Err(malformed_svg("unquoted attribute on root <svg>"));
        }
        let val_start = i + 1;
        let after_q = skip_quoted(bytes, i, limit)
            .ok_or_else(|| malformed_svg("unclosed attribute quote"))?;
        let value = &text[val_start..after_q - 1];
        i = after_q;
        let span = attr_start..i;

        match name {
            "xmlns" if !prefixed => has_xmlns = true,
            "xmlns:svg" if prefixed => has_xmlns = true,
            "viewBox" => {
                if view_box_raw.is_some() {
                    return Err(malformed_svg("duplicate viewBox attribute"));
                }
                view_box_raw = Some(value);
            }
            "width" => {
                if width_raw.is_some() {
                    return Err(malformed_svg("duplicate width attribute"));
                }
                width_raw = Some((value, span));
            }
            "height" => {
                if height_raw.is_some() {
                    return Err(malformed_svg("duplicate height attribute"));
                }
                height_raw = Some((value, span));
            }
            _ => {}
        }
    };

    let view_box = match view_box_raw {
        Some(raw) => Some(parse_view_box(raw)?),
        None => None,
    };
    let (width_len, width_span) = match width_raw {
        Some((raw, span)) => {
            let parsed = parse_length(raw);
            if parsed == SvgLength::Invalid {
                return Err(malformed_svg("invalid width attribute"));
            }
            (Some(parsed), Some(span))
        }
        None => (None, None),
    };
    let (height_len, height_span) = match height_raw {
        Some((raw, span)) => {
            let parsed = parse_length(raw);
            if parsed == SvgLength::Invalid {
                return Err(malformed_svg("invalid height attribute"));
            }
            (Some(parsed), Some(span))
        }
        None => (None, None),
    };

    let eff_w = match width_len {
        Some(SvgLength::Absolute(w)) => Some(w),
        Some(SvgLength::Percent(f)) => Some(view_box.map_or(300.0 * f, |[_, _, vw, _]| vw * f)),
        _ => None,
    };
    let eff_h = match height_len {
        Some(SvgLength::Absolute(h)) => Some(h),
        Some(SvgLength::Percent(f)) => Some(view_box.map_or(150.0 * f, |[_, _, _, vh]| vh * f)),
        _ => None,
    };
    let intrinsic = match (eff_w, eff_h) {
        (Some(w), Some(h)) => [w, h],
        (Some(w), None) => {
            let h = view_box.map_or(150.0, |[_, _, vw, vh]| w * (vh / vw));
            [w, h]
        }
        (None, Some(h)) => {
            let w = view_box.map_or(300.0, |[_, _, vw, vh]| h * (vw / vh));
            [w, h]
        }
        (None, None) => view_box.map_or([300.0, 150.0], |[_, _, vw, vh]| [vw, vh]),
    };

    if !intrinsic[0].is_finite()
        || !intrinsic[1].is_finite()
        || intrinsic[0] <= 0.0
        || intrinsic[1] <= 0.0
    {
        return Err(malformed_svg("invalid resolved dimensions"));
    }

    let exact_root_dims = match (width_len, height_len) {
        (Some(SvgLength::Absolute(w)), Some(SvgLength::Absolute(h))) => Some((w, h)),
        _ => None,
    };

    Ok(ParsedRootSvg {
        intrinsic,
        exact_root_dims,
        prefixed,
        has_xmlns,
        has_view_box: view_box.is_some(),
        width_span,
        height_span,
        close_start,
    })
}

fn parse_view_box(raw: &str) -> Result<[f32; 4], ImageError> {
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    let mut nums = [0.0f32; 4];
    for (slot, out) in nums.iter_mut().enumerate() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if slot > 0 && i < bytes.len() && bytes[i] == b',' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b',' {
            i += 1;
        }
        if i == start {
            return Err(malformed_svg("invalid viewBox"));
        }
        let v: f32 = raw[start..i]
            .parse()
            .map_err(|_| malformed_svg("invalid viewBox"))?;
        if !v.is_finite() {
            return Err(malformed_svg("invalid viewBox"));
        }
        *out = v;
    }
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i != bytes.len() || nums[2] <= 0.0 || nums[3] <= 0.0 {
        return Err(malformed_svg("invalid viewBox"));
    }
    Ok(nums)
}

fn parse_length(raw: &str) -> SvgLength {
    let t = raw.trim();
    if t.is_empty() {
        return SvgLength::Invalid;
    }
    if t.eq_ignore_ascii_case("auto") {
        return SvgLength::Relative;
    }
    if let Some(pct) = t.strip_suffix('%') {
        return match pct.parse::<f32>() {
            Ok(v) if v.is_finite() && v > 0.0 => SvgLength::Percent(v / 100.0),
            _ => SvgLength::Invalid,
        };
    }
    let bytes = t.as_bytes();
    let mut unit_start = bytes.len();
    while unit_start > 0 && bytes[unit_start - 1].is_ascii_alphabetic() {
        unit_start -= 1;
    }
    let num_str = &t[..unit_start];
    let unit = &t[unit_start..];
    let Ok(val) = num_str.parse::<f32>() else {
        return SvgLength::Invalid;
    };
    if !val.is_finite() || val <= 0.0 {
        return SvgLength::Invalid;
    }
    let scale = if unit.is_empty() || unit.eq_ignore_ascii_case("px") {
        1.0
    } else if unit.eq_ignore_ascii_case("pt") {
        96.0 / 72.0
    } else if unit.eq_ignore_ascii_case("pc") {
        16.0
    } else if unit.eq_ignore_ascii_case("in") {
        96.0
    } else if unit.eq_ignore_ascii_case("cm") {
        96.0 / 2.54
    } else if unit.eq_ignore_ascii_case("mm") {
        96.0 / 25.4
    } else if unit.eq_ignore_ascii_case("q") {
        96.0 / 101.6
    } else if ["em", "ex", "ch", "rem", "vw", "vh", "vmin", "vmax"]
        .iter()
        .any(|u| unit.eq_ignore_ascii_case(u))
    {
        return SvgLength::Relative;
    } else {
        return SvgLength::Invalid;
    };
    let px = val * scale;
    if px.is_finite() && px > 0.0 {
        SvgLength::Absolute(px)
    } else {
        SvgLength::Invalid
    }
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser", not(feature = "svg")))]
#[wasm_bindgen::prelude::wasm_bindgen(module = "/src/from_url.js")]
extern "C" {
    /// Resolves to `[width, height, Uint8Array]`, straight sRGB RGBA rasterized natively by the
    /// browser through an isolated `<img>` + offscreen 2D canvas at `(target_width, target_height)`.
    #[wasm_bindgen(js_name = decodeSvg)]
    fn decode_svg(
        bytes: &[u8],
        target_width: u32,
        target_height: u32,
        max_side: u32,
    ) -> js_sys::Promise;
}

/// Validates and rasterizes SVG or SVGZ bytes natively in the browser through `decodeSvg`,
/// returning `(width, height, intrinsic, straight_rgba8)`.
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser", not(feature = "svg")))]
pub(crate) async fn rasterize_in_browser(
    label: &str,
    bytes: &[u8],
    px: u32,
    limits: ImageLimits,
) -> Result<(u32, u32, [f32; 2], Vec<u8>), ImageError> {
    use wasm_bindgen::JsCast;
    let prepared =
        prepare_for_browser(bytes, px, limits).map_err(|e| ImageError(format!("{label}: {e}")))?;
    let max_side = limits.max_side().min(MAX_SVG_SIDE);
    let reply: js_sys::Array = crate::from_url::js_await(
        label,
        decode_svg(
            prepared.svg_bytes.as_ref(),
            prepared.target_width,
            prepared.target_height,
            max_side,
        ),
    )
    .await?
    .unchecked_into();
    let w = reply.get(0).as_f64().unwrap_or(0.0) as u32;
    let h = reply.get(1).as_f64().unwrap_or(0.0) as u32;
    if !limits.fits(w, h, 4) {
        return Err(ImageError(format!("{label}: exceeds pixel budget")));
    }
    let rgba = reply.get(2).unchecked_into::<js_sys::Uint8Array>().to_vec();
    Ok((w, h, prepared.intrinsic, rgba))
}

#[cfg(test)]
#[path = "header_tests.rs"]
mod tests;
