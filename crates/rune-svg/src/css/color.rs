//! CSS Color 4 & SVG color/paint parsing: all 148 CSS named colors, `#rgb`/`#rgba`/`#rrggbb`/
//! `#rrggbbaa`, `rgb()`/`rgba()`, `hsl()`/`hsla()`, `transparent`, `currentColor`, and
//! `color(srgb ...)` / `color(display-p3 ...)` with exact W3C linear Display-P3 -> sRGB conversion.

/// Parsed SVG `fill` / `stroke` paint attribute value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PaintValue {
    None,
    CurrentColor,
    Color([u8; 4]),
    /// `url(#id)` with optional fallback paint (`None` or solid color).
    Url(Box<str>, Option<[u8; 4]>),
}

/// Parses an SVG `fill` or `stroke` attribute value. Preserves symbolic `currentColor` when
/// `symbolic_current` is true so a compiled document can be re-tinted at render time.
pub(crate) fn parse_paint(raw: &str, current_color: [u8; 4], symbolic_current: bool) -> Option<PaintValue> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if t.eq_ignore_ascii_case("none") {
        return Some(PaintValue::None);
    }
    if symbolic_current && t.eq_ignore_ascii_case("currentColor") {
        return Some(PaintValue::CurrentColor);
    }
    if let Some((id, rest)) = parse_url_ref_with_tail(t) {
        let fallback = if rest.is_empty() || rest.eq_ignore_ascii_case("none") {
            None
        } else {
            parse_color(rest, current_color)
        };
        return Some(PaintValue::Url(id.into(), fallback));
    }
    parse_color(t, current_color).map(PaintValue::Color)
}

/// Parses a `url(#id)` reference, returning the `id` without `#`.
pub(crate) fn parse_url_ref(raw: &str) -> Option<&str> {
    let (id, _) = parse_url_ref_with_tail(raw.trim())?;
    Some(id)
}

/// Parses `url(#id)` at the start of `s`, returning `(id, trimmed_remainder)`.
pub(crate) fn parse_url_ref_with_tail(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    if bytes.len() < 6 || !bytes[..4].eq_ignore_ascii_case(b"url(") {
        return None;
    }
    let close = s[4..].find(')')?;
    let inner = s[4..4 + close].trim();
    let tail = s[4 + close + 1..].trim();
    let unquoted = inner
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .or_else(|| inner.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
        .unwrap_or(inner)
        .trim();
    let id = unquoted.strip_prefix('#')?;
    if id.is_empty() {
        return None;
    }
    Some((id, tail))
}

/// Parses a CSS Color 4 color string into straight sRGB RGBA8 `[r, g, b, a]`.
pub fn parse_color(raw: &str, current_color: [u8; 4]) -> Option<[u8; 4]> {
    let t = raw.trim();
    if t.is_empty() || t.len() > 128 {
        return None;
    }
    if t.eq_ignore_ascii_case("currentColor") {
        return Some(current_color);
    }
    if t.eq_ignore_ascii_case("transparent") {
        return Some([0, 0, 0, 0]);
    }
    if let Some(hex) = t.strip_prefix('#') {
        return parse_hex(hex);
    }
    if let Some(inner) = strip_fn(t, "rgb").or_else(|| strip_fn(t, "rgba")) {
        return parse_rgb_fn(inner);
    }
    if let Some(inner) = strip_fn(t, "hsl").or_else(|| strip_fn(t, "hsla")) {
        return parse_hsl_fn(inner);
    }
    if let Some(inner) = strip_fn(t, "color") {
        return parse_color_fn(inner);
    }
    parse_named_color(t).map(|[r, g, b]| [r, g, b, 255])
}

/// Converts gamma-encoded Display-P3 channels to 8-bit sRGB using W3C CSS Color 4 transfer
/// functions and the exact linear Display-P3 -> linear sRGB matrix (D65 gray-preserving form).
pub fn display_p3_to_srgb(r: f64, g: f64, b: f64) -> (u8, u8, u8) {
    let pr = srgb_to_linear(r);
    let pg = srgb_to_linear(g);
    let pb = srgb_to_linear(b);
    let sr = pr + 0.2249401762805596 * (pr - pg);
    let sg = pg + 0.0420569547096881 * (pg - pr);
    let sb = pb + 0.0196375545903344 * (pb - pr) + 0.0786360455506318 * (pb - pg);
    (encode_srgb_u8(sr), encode_srgb_u8(sg), encode_srgb_u8(sb))
}

fn srgb_to_linear(c: f64) -> f64 {
    if c.is_nan() {
        return 0.0;
    }
    let c = c.clamp(-1e6, 1e6);
    let sign = if c < 0.0 { -1.0 } else { 1.0 };
    let abs = c.abs();
    let lin = if abs <= 0.04045 {
        abs / 12.92
    } else {
        ((abs + 0.055) / 1.055).powf(2.4)
    };
    sign * lin
}

fn encode_srgb_u8(lin: f64) -> u8 {
    if lin.is_nan() {
        return 0;
    }
    let c = lin.clamp(0.0, 1.0);
    let gamma = if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (gamma.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn strip_fn<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let bytes = s.as_bytes();
    let nlen = name.len();
    if bytes.len() <= nlen + 1 {
        return None;
    }
    if !bytes[..nlen].eq_ignore_ascii_case(name.as_bytes())
        || bytes[nlen] != b'('
        || *bytes.last()? != b')'
    {
        return None;
    }
    Some(s[nlen + 1..s.len() - 1].trim())
}

fn parse_hex(hex: &str) -> Option<[u8; 4]> {
    let b = hex.as_bytes();
    let hex_val = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let pair = |hi: u8, lo: u8| Some((hex_val(hi)? << 4) | hex_val(lo)?);
    match b.len() {
        3 => Some([
            hex_val(b[0])? * 17,
            hex_val(b[1])? * 17,
            hex_val(b[2])? * 17,
            255,
        ]),
        4 => Some([
            hex_val(b[0])? * 17,
            hex_val(b[1])? * 17,
            hex_val(b[2])? * 17,
            hex_val(b[3])? * 17,
        ]),
        6 => Some([pair(b[0], b[1])?, pair(b[2], b[3])?, pair(b[4], b[5])?, 255]),
        8 => Some([
            pair(b[0], b[1])?,
            pair(b[2], b[3])?,
            pair(b[4], b[5])?,
            pair(b[6], b[7])?,
        ]),
        _ => None,
    }
}

fn parse_rgb_fn(inner: &str) -> Option<[u8; 4]> {
    let (channels_part, slash_alpha) = match inner.split_once('/') {
        Some((l, r)) => (l.trim(), Some(r.trim())),
        None => (inner, None),
    };
    let parts: Vec<&str> = if channels_part.contains(',') {
        channels_part.split(',').map(str::trim).collect()
    } else {
        channels_part.split_ascii_whitespace().collect()
    };
    if parts.len() < 3 || parts.len() > 4 {
        return None;
    }
    let ch = |s: &str| -> Option<u8> {
        if s.eq_ignore_ascii_case("none") {
            return Some(0);
        }
        if let Some(p) = s.strip_suffix('%') {
            let v: f64 = p.trim().parse().ok()?;
            return v
                .is_finite()
                .then_some(((v / 100.0).clamp(0.0, 1.0) * 255.0).round() as u8);
        }
        let v: f64 = s.parse().ok()?;
        v.is_finite().then_some(v.clamp(0.0, 255.0).round() as u8)
    };
    let r = ch(parts[0])?;
    let g = ch(parts[1])?;
    let b = ch(parts[2])?;
    let alpha_str = slash_alpha.or_else(|| parts.get(3).copied());
    let a = match alpha_str {
        Some(s) => parse_alpha_u8(s)?,
        None => 255,
    };
    Some([r, g, b, a])
}

fn parse_hsl_fn(inner: &str) -> Option<[u8; 4]> {
    let (channels_part, slash_alpha) = match inner.split_once('/') {
        Some((l, r)) => (l.trim(), Some(r.trim())),
        None => (inner, None),
    };
    let parts: Vec<&str> = if channels_part.contains(',') {
        channels_part.split(',').map(str::trim).collect()
    } else {
        channels_part.split_ascii_whitespace().collect()
    };
    if parts.len() < 3 || parts.len() > 4 {
        return None;
    }
    let h_deg = parse_hue_deg(parts[0])?;
    let s = parse_unit_pct(parts[1])?;
    let l = parse_unit_pct(parts[2])?;
    let a = match slash_alpha.or_else(|| parts.get(3).copied()) {
        Some(s) => parse_alpha_u8(s)?,
        None => 255,
    };
    let (r, g, b) = hsl_to_rgb(h_deg, s, l);
    Some([r, g, b, a])
}

fn parse_hue_deg(s: &str) -> Option<f64> {
    if s.eq_ignore_ascii_case("none") {
        return Some(0.0);
    }
    let (num, scale) = if let Some(n) = s.strip_suffix("deg") {
        (n, 1.0)
    } else if let Some(n) = s.strip_suffix("grad") {
        (n, 0.9)
    } else if let Some(n) = s.strip_suffix("rad") {
        (n, 180.0 / std::f64::consts::PI)
    } else if let Some(n) = s.strip_suffix("turn") {
        (n, 360.0)
    } else {
        (s, 1.0)
    };
    let v: f64 = num.trim().parse().ok()?;
    let deg = v * scale;
    deg.is_finite().then_some(deg.rem_euclid(360.0))
}

fn parse_unit_pct(s: &str) -> Option<f64> {
    if s.eq_ignore_ascii_case("none") {
        return Some(0.0);
    }
    let v: f64 = s.strip_suffix('%').unwrap_or(s).trim().parse().ok()?;
    v.is_finite().then_some((v / 100.0).clamp(0.0, 1.0))
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (u8, u8, u8) {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c * 0.5;
    let (r1, g1, b1) = match (h as i32) / 60 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to_u8 = |v: f64| ((v + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    (to_u8(r1), to_u8(g1), to_u8(b1))
}

fn parse_color_fn(inner: &str) -> Option<[u8; 4]> {
    let (head, alpha_part) = match inner.split_once('/') {
        Some((l, r)) => (l.trim(), Some(r.trim())),
        None => (inner, None),
    };
    let parts: Vec<&str> = head.split_ascii_whitespace().collect();
    if parts.len() != 4 {
        return None;
    }
    let space = parts[0];
    let is_p3 = space.eq_ignore_ascii_case("display-p3");
    if !is_p3 && !space.eq_ignore_ascii_case("srgb") {
        return None;
    }
    let comp = |s: &str| -> Option<f64> {
        if s.eq_ignore_ascii_case("none") {
            return Some(0.0);
        }
        if let Some(p) = s.strip_suffix('%') {
            let v: f64 = p.trim().parse().ok()?;
            return v.is_finite().then_some(v / 100.0);
        }
        let v: f64 = s.parse().ok()?;
        v.is_finite().then_some(v)
    };
    let r = comp(parts[1])?;
    let g = comp(parts[2])?;
    let b = comp(parts[3])?;
    let a = match alpha_part {
        Some(s) => parse_alpha_u8(s)?,
        None => 255,
    };
    let (sr, sg, sb) = if is_p3 {
        display_p3_to_srgb(r, g, b)
    } else {
        let byte = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        (byte(r), byte(g), byte(b))
    };
    Some([sr, sg, sb, a])
}

fn parse_alpha_u8(s: &str) -> Option<u8> {
    if s.eq_ignore_ascii_case("none") {
        return Some(0);
    }
    if let Some(p) = s.strip_suffix('%') {
        let v: f64 = p.trim().parse().ok()?;
        return v
            .is_finite()
            .then_some(((v / 100.0).clamp(0.0, 1.0) * 255.0).round() as u8);
    }
    let v: f64 = s.parse().ok()?;
    v.is_finite()
        .then_some((v.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn parse_named_color(s: &str) -> Option<[u8; 3]> {
    if s.len() > 24 || !s.is_ascii() {
        return None;
    }
    let mut lower = [0u8; 24];
    for (dst, &src) in lower.iter_mut().zip(s.as_bytes()) {
        *dst = src.to_ascii_lowercase();
    }
    let key = std::str::from_utf8(&lower[..s.len()]).ok()?;
    NAMED_COLORS
        .binary_search_by_key(&key, |&(name, _)| name)
        .ok()
        .map(|idx| NAMED_COLORS[idx].1)
}

const NAMED_COLORS: &[(&str, [u8; 3])] = &[    ("aliceblue", [240, 248, 255]),
    ("antiquewhite", [250, 235, 215]),
    ("aqua", [0, 255, 255]),
    ("aquamarine", [127, 255, 212]),
    ("azure", [240, 255, 255]),
    ("beige", [245, 245, 220]),
    ("bisque", [255, 228, 196]),
    ("black", [0, 0, 0]),
    ("blanchedalmond", [255, 235, 205]),
    ("blue", [0, 0, 255]),
    ("blueviolet", [138, 43, 226]),
    ("brown", [165, 42, 42]),
    ("burlywood", [222, 184, 135]),
    ("cadetblue", [95, 158, 160]),
    ("chartreuse", [127, 255, 0]),
    ("chocolate", [210, 105, 30]),
    ("coral", [255, 127, 80]),
    ("cornflowerblue", [100, 149, 237]),
    ("cornsilk", [255, 248, 220]),
    ("crimson", [220, 20, 60]),
    ("cyan", [0, 255, 255]),
    ("darkblue", [0, 0, 139]),
    ("darkcyan", [0, 139, 139]),
    ("darkgoldenrod", [184, 134, 11]),
    ("darkgray", [169, 169, 169]),
    ("darkgreen", [0, 100, 0]),
    ("darkgrey", [169, 169, 169]),
    ("darkkhaki", [189, 183, 107]),
    ("darkmagenta", [139, 0, 139]),
    ("darkolivegreen", [85, 107, 47]),
    ("darkorange", [255, 140, 0]),
    ("darkorchid", [153, 50, 204]),
    ("darkred", [139, 0, 0]),
    ("darksalmon", [233, 150, 122]),
    ("darkseagreen", [143, 188, 143]),
    ("darkslateblue", [72, 61, 139]),
    ("darkslategray", [47, 79, 79]),
    ("darkslategrey", [47, 79, 79]),
    ("darkturquoise", [0, 206, 209]),
    ("darkviolet", [148, 0, 211]),
    ("deeppink", [255, 20, 147]),
    ("deepskyblue", [0, 191, 255]),
    ("dimgray", [105, 105, 105]),
    ("dimgrey", [105, 105, 105]),
    ("dodgerblue", [30, 144, 255]),
    ("firebrick", [178, 34, 34]),
    ("floralwhite", [255, 250, 240]),
    ("forestgreen", [34, 139, 34]),
    ("fuchsia", [255, 0, 255]),
    ("gainsboro", [220, 220, 220]),
    ("ghostwhite", [248, 248, 255]),
    ("gold", [255, 215, 0]),
    ("goldenrod", [218, 165, 32]),
    ("gray", [128, 128, 128]),
    ("green", [0, 128, 0]),
    ("greenyellow", [173, 255, 47]),
    ("grey", [128, 128, 128]),
    ("honeydew", [240, 255, 240]),
    ("hotpink", [255, 105, 180]),
    ("indianred", [205, 92, 92]),
    ("indigo", [75, 0, 130]),
    ("ivory", [255, 255, 240]),
    ("khaki", [240, 230, 140]),
    ("lavender", [230, 230, 250]),
    ("lavenderblush", [255, 240, 245]),
    ("lawngreen", [124, 252, 0]),
    ("lemonchiffon", [255, 250, 205]),
    ("lightblue", [173, 216, 230]),
    ("lightcoral", [240, 128, 128]),
    ("lightcyan", [224, 255, 255]),
    ("lightgoldenrodyellow", [250, 250, 210]),
    ("lightgray", [211, 211, 211]),
    ("lightgreen", [144, 238, 144]),
    ("lightgrey", [211, 211, 211]),
    ("lightpink", [255, 182, 193]),
    ("lightsalmon", [255, 160, 122]),
    ("lightseagreen", [32, 178, 170]),
    ("lightskyblue", [135, 206, 250]),
    ("lightslategray", [119, 136, 153]),
    ("lightslategrey", [119, 136, 153]),
    ("lightsteelblue", [176, 196, 222]),
    ("lightyellow", [255, 255, 224]),
    ("lime", [0, 255, 0]),
    ("limegreen", [50, 205, 50]),
    ("linen", [250, 240, 230]),
    ("magenta", [255, 0, 255]),
    ("maroon", [128, 0, 0]),
    ("mediumaquamarine", [102, 205, 170]),
    ("mediumblue", [0, 0, 205]),
    ("mediumorchid", [186, 85, 211]),
    ("mediumpurple", [147, 112, 219]),
    ("mediumseagreen", [60, 179, 113]),
    ("mediumslateblue", [123, 104, 238]),
    ("mediumspringgreen", [0, 250, 154]),
    ("mediumturquoise", [72, 209, 204]),
    ("mediumvioletred", [199, 21, 133]),
    ("midnightblue", [25, 25, 112]),
    ("mintcream", [245, 255, 250]),
    ("mistyrose", [255, 228, 225]),
    ("moccasin", [255, 228, 181]),
    ("navajowhite", [255, 222, 173]),
    ("navy", [0, 0, 128]),
    ("oldlace", [253, 245, 230]),
    ("olive", [128, 128, 0]),
    ("olivedrab", [107, 142, 35]),
    ("orange", [255, 165, 0]),
    ("orangered", [255, 69, 0]),
    ("orchid", [218, 112, 214]),
    ("palegoldenrod", [238, 232, 170]),
    ("palegreen", [152, 251, 152]),
    ("paleturquoise", [175, 238, 238]),
    ("palevioletred", [219, 112, 147]),
    ("papayawhip", [255, 239, 213]),
    ("peachpuff", [255, 218, 185]),
    ("peru", [205, 133, 63]),
    ("pink", [255, 192, 203]),
    ("plum", [221, 160, 221]),
    ("powderblue", [176, 224, 230]),
    ("purple", [128, 0, 128]),
    ("rebeccapurple", [102, 51, 153]),
    ("red", [255, 0, 0]),
    ("rosybrown", [188, 143, 143]),
    ("royalblue", [65, 105, 225]),
    ("saddlebrown", [139, 69, 19]),
    ("salmon", [250, 128, 114]),
    ("sandybrown", [244, 164, 96]),
    ("seagreen", [46, 139, 87]),
    ("seashell", [255, 245, 238]),
    ("sienna", [160, 82, 45]),
    ("silver", [192, 192, 192]),
    ("skyblue", [135, 206, 235]),
    ("slateblue", [106, 90, 205]),
    ("slategray", [112, 128, 144]),
    ("slategrey", [112, 128, 144]),
    ("snow", [255, 250, 250]),
    ("springgreen", [0, 255, 127]),
    ("steelblue", [70, 130, 180]),
    ("tan", [210, 180, 140]),
    ("teal", [0, 128, 128]),
    ("thistle", [216, 191, 216]),
    ("tomato", [255, 99, 71]),
    ("turquoise", [64, 224, 208]),
    ("violet", [238, 130, 238]),
    ("wheat", [245, 222, 179]),
    ("white", [255, 255, 255]),
    ("whitesmoke", [245, 245, 245]),
    ("yellow", [255, 255, 0]),
    ("yellowgreen", [154, 205, 50]),
];
