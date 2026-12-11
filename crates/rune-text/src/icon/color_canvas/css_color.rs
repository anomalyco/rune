#![forbid(unsafe_code)]
//! CSS colour parsing (`#hex`, `rgb`/`rgba`, named colours), `stop-opacity` composition,
//! `currentColor` substitution, and `url(#id)` parsing for [`super::compile_color_icon`].

use std::fmt::Write as _;

pub(super) fn apply_stop_opacity(color: String, stop_alpha: f32) -> String {
    if !stop_alpha.is_finite() || stop_alpha >= 1.0 {
        return color;
    }
    let stop_alpha = stop_alpha.clamp(0.0, 1.0);
    if let Some((r, g, b, base_a)) = parse_css_rgba(&color) {
        let a = (base_a * stop_alpha).clamp(0.0, 1.0);
        let mut out = String::with_capacity(28);
        write!(out, "rgba({r},{g},{b},{a:.4})").ok();
        return out;
    }
    if stop_alpha == 0.0 {
        return "rgba(0,0,0,0)".to_owned();
    }
    color
}

pub(super) fn parse_css_rgba(s: &str) -> Option<(u8, u8, u8, f32)> {
    let t = s.trim();
    if t.starts_with('#') {
        return parse_hex_rgba(t);
    }
    if let Some(inner) = strip_func(t, "rgb").or_else(|| strip_func(t, "rgba")) {
        return parse_rgb_func(inner);
    }
    parse_named_color(t)
}

pub(super) fn resolve_color(raw: &str, current: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty()
        || t.len() > 64
        || t.eq_ignore_ascii_case("none")
        || t.eq_ignore_ascii_case("transparent")
    {
        return None;
    }
    if t.eq_ignore_ascii_case("currentColor") {
        return Some(if current.is_empty() {
            "#000000".to_owned()
        } else {
            current.to_owned()
        });
    }
    if t.bytes()
        .any(|b| b.is_ascii_control() || matches!(b, b';' | b'{' | b'}' | b'<' | b'>'))
    {
        return None;
    }
    Some(t.to_owned())
}

pub(super) fn parse_url_ref(raw: &str) -> Option<&str> {
    let t = raw.trim();
    let prefix = t.get(..4)?;
    if !prefix.eq_ignore_ascii_case("url(") {
        return None;
    }
    let inner = t[4..].strip_suffix(')')?.trim();
    let inner = inner
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| inner.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(inner)
        .trim();
    inner.strip_prefix('#').filter(|id| !id.is_empty())
}

fn strip_func<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let prefix = s.get(..name.len())?;
    if !prefix.eq_ignore_ascii_case(name) {
        return None;
    }
    s[name.len()..].strip_prefix('(')?.strip_suffix(')')
}

fn parse_rgb_channel(tok: &str) -> Option<u8> {
    let t = tok.trim();
    if let Some(p) = t.strip_suffix('%') {
        let v: f32 = p.trim().parse().ok()?;
        v.is_finite()
            .then(|| (v.clamp(0.0, 100.0) * 2.55).round() as u8)
    } else {
        let v: f32 = t.parse().ok()?;
        v.is_finite().then(|| v.clamp(0.0, 255.0).round() as u8)
    }
}

fn parse_rgb_alpha(tok: &str) -> Option<f32> {
    let t = tok.trim();
    let v = if let Some(p) = t.strip_suffix('%') {
        p.trim().parse::<f32>().ok()? / 100.0
    } else {
        t.parse::<f32>().ok()?
    };
    v.is_finite().then(|| v.clamp(0.0, 1.0))
}

fn parse_rgb_func(inner: &str) -> Option<(u8, u8, u8, f32)> {
    let (rgb_part, slash_alpha) = match inner.split_once('/') {
        Some((rgb, a)) => (rgb, Some(parse_rgb_alpha(a)?)),
        None => (inner, None),
    };
    let mut parts = rgb_part
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|s| !s.is_empty());
    let r = parse_rgb_channel(parts.next()?)?;
    let g = parse_rgb_channel(parts.next()?)?;
    let b = parse_rgb_channel(parts.next()?)?;
    let a = match (slash_alpha, parts.next()) {
        (Some(a), None) => a,
        (None, Some(tok)) => parse_rgb_alpha(tok)?,
        (None, None) => 1.0,
        (Some(_), Some(_)) => return None,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((r, g, b, a))
}

fn parse_named_color(s: &str) -> Option<(u8, u8, u8, f32)> {
    // Sorted ASCII-lowercase CSS named colours commonly used in SVG icons.
    const NAMED: &[(&str, [u8; 3])] = &[
        ("aqua", [0, 255, 255]),
        ("beige", [245, 245, 220]),
        ("black", [0, 0, 0]),
        ("blue", [0, 0, 255]),
        ("blueviolet", [138, 43, 226]),
        ("brown", [165, 42, 42]),
        ("coral", [255, 127, 80]),
        ("crimson", [220, 20, 60]),
        ("cyan", [0, 255, 255]),
        ("darkblue", [0, 0, 139]),
        ("darkcyan", [0, 139, 139]),
        ("darkgray", [169, 169, 169]),
        ("darkgreen", [0, 100, 0]),
        ("darkgrey", [169, 169, 169]),
        ("darkorange", [255, 140, 0]),
        ("darkred", [139, 0, 0]),
        ("darkslategray", [47, 79, 79]),
        ("darkslategrey", [47, 79, 79]),
        ("darkviolet", [148, 0, 211]),
        ("deeppink", [255, 20, 147]),
        ("deepskyblue", [0, 191, 255]),
        ("dimgray", [105, 105, 105]),
        ("dimgrey", [105, 105, 105]),
        ("dodgerblue", [30, 144, 255]),
        ("firebrick", [178, 34, 34]),
        ("forestgreen", [34, 139, 34]),
        ("fuchsia", [255, 0, 255]),
        ("gainsboro", [220, 220, 220]),
        ("ghostwhite", [248, 248, 255]),
        ("gold", [255, 215, 0]),
        ("gray", [128, 128, 128]),
        ("green", [0, 128, 0]),
        ("grey", [128, 128, 128]),
        ("hotpink", [255, 105, 180]),
        ("indigo", [75, 0, 130]),
        ("ivory", [255, 255, 240]),
        ("khaki", [240, 230, 140]),
        ("lavender", [230, 230, 250]),
        ("lightgray", [211, 211, 211]),
        ("lightgrey", [211, 211, 211]),
        ("lightslategray", [119, 136, 153]),
        ("lightslategrey", [119, 136, 153]),
        ("lime", [0, 255, 0]),
        ("magenta", [255, 0, 255]),
        ("maroon", [128, 0, 0]),
        ("midnightblue", [25, 25, 112]),
        ("navy", [0, 0, 128]),
        ("olive", [128, 128, 0]),
        ("orange", [255, 165, 0]),
        ("orangered", [255, 69, 0]),
        ("orchid", [218, 112, 214]),
        ("pink", [255, 192, 203]),
        ("plum", [221, 160, 221]),
        ("purple", [128, 0, 128]),
        ("rebeccapurple", [102, 51, 153]),
        ("red", [255, 0, 0]),
        ("royalblue", [65, 105, 225]),
        ("salmon", [250, 128, 114]),
        ("seagreen", [46, 139, 87]),
        ("sienna", [160, 82, 45]),
        ("silver", [192, 192, 192]),
        ("skyblue", [135, 206, 235]),
        ("slategray", [112, 128, 144]),
        ("slategrey", [112, 128, 144]),
        ("snow", [255, 250, 250]),
        ("steelblue", [70, 130, 180]),
        ("tan", [210, 180, 140]),
        ("teal", [0, 128, 128]),
        ("tomato", [255, 99, 71]),
        ("turquoise", [64, 224, 208]),
        ("violet", [238, 130, 238]),
        ("wheat", [245, 222, 179]),
        ("white", [255, 255, 255]),
        ("whitesmoke", [245, 245, 245]),
        ("yellow", [255, 255, 0]),
        ("yellowgreen", [154, 205, 50]),
    ];
    if s.eq_ignore_ascii_case("transparent") {
        return Some((0, 0, 0, 0.0));
    }
    if s.len() > 20 || !s.is_ascii() {
        return None;
    }
    let mut buf = [0u8; 20];
    for (dst, &b) in buf.iter_mut().zip(s.as_bytes()) {
        *dst = b.to_ascii_lowercase();
    }
    let key = std::str::from_utf8(&buf[..s.len()]).ok()?;
    let idx = NAMED.binary_search_by_key(&key, |&(name, _)| name).ok()?;
    let [r, g, b] = NAMED[idx].1;
    Some((r, g, b, 1.0))
}

fn parse_hex_rgba(s: &str) -> Option<(u8, u8, u8, f32)> {
    let hex = s.strip_prefix('#')?;
    let nibble = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    let byte2 = |hi: u8, lo: u8| Some((nibble(hi)? << 4) | nibble(lo)?);
    let b = hex.as_bytes();
    match b.len() {
        3 => Some((
            nibble(b[0])? * 17,
            nibble(b[1])? * 17,
            nibble(b[2])? * 17,
            1.0,
        )),
        4 => Some((
            nibble(b[0])? * 17,
            nibble(b[1])? * 17,
            nibble(b[2])? * 17,
            f32::from(nibble(b[3])? * 17) / 255.0,
        )),
        6 => Some((
            byte2(b[0], b[1])?,
            byte2(b[2], b[3])?,
            byte2(b[4], b[5])?,
            1.0,
        )),
        8 => Some((
            byte2(b[0], b[1])?,
            byte2(b[2], b[3])?,
            byte2(b[4], b[5])?,
            f32::from(byte2(b[6], b[7])?) / 255.0,
        )),
        _ => None,
    }
}
