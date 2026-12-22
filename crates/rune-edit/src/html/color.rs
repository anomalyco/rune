//! CSS Color Module Level 4 parsing and `#rrggbb` hex normalization for [`Mark::Color`](crate::Mark::Color).

/// Normalize a `#rgb` or `#rrggbb` hex colour (trimmed, ASCII case-insensitive) to lowercase
/// `#rrggbb`. Returns `None` for any other input.
pub(crate) fn normalize_hex(raw: &str) -> Option<String> {
    normalize_hex_digits(raw.trim().strip_prefix('#')?)
}

fn normalize_hex_digits(hex: &str) -> Option<String> {
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let repeat = match hex.len() {
        3 => 2,
        6 => 1,
        _ => return None,
    };
    let mut out = String::with_capacity(7);
    out.push('#');
    for &ch in hex.as_bytes() {
        out.extend(std::iter::repeat_n(ch.to_ascii_lowercase() as char, repeat));
    }
    Some(out)
}

#[inline]
fn format_hex_rgb(r: u8, g: u8, b: u8) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(7);
    out.push('#');
    for byte in [r, g, b] {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Parse a CSS `color` value into normalized lowercase `#rrggbb`.
///
/// Accepts CSS Color Module Level 4 hex (`#rgb`, `#rrggbb`, opaque/translucent `#rgba` and
/// `#rrggbbaa`), `rgb()`/`rgba()` (comma or space syntax, numbers or percentages),
/// `hsl()`/`hsla()`, and all 148 standard CSS named colours, with optional trailing `!important`.
/// Returns `None` for `currentColor`, `transparent`, `var(...)`, fully transparent alpha (`0`),
/// keywords like `inherit`/`initial`/`unset`, and invalid syntax.
pub(crate) fn parse_css_color(raw: &str) -> Option<String> {
    let s = strip_important(raw.trim());
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        // `#rgba` / `#rrggbbaa` drop their alpha digits; a fully transparent alpha is rejected.
        let rgb = match (hex.len(), hex.as_bytes()) {
            (4, [.., b'0']) | (8, [.., b'0', b'0']) => return None,
            (4 | 8, _) => &hex[..hex.len() / 4 * 3],
            _ => hex,
        };
        return normalize_hex_digits(rgb);
    }

    if let Some(open) = s.find('(') {
        let func = s[..open].trim();
        let inner = s[open + 1..].strip_suffix(')')?.trim();
        if inner.is_empty() || inner.contains(['(', ')']) {
            return None;
        }
        let is = |name: &str| func.eq_ignore_ascii_case(name);
        return if is("rgb") || is("rgba") {
            parse_rgb_fn(inner)
        } else if is("hsl") || is("hsla") {
            parse_hsl_fn(inner)
        } else {
            None
        };
    }

    lookup_named_color(s).map(|[r, g, b]| format_hex_rgb(r, g, b))
}

/// Parse a legacy HTML `<font color="...">` attribute value into lowercase `#rrggbb`.
/// Accepts CSS colours plus bare 3- or 6-digit hex strings without a leading `#`.
pub(crate) fn parse_font_color(raw: &str) -> Option<String> {
    let s = raw.trim();
    parse_css_color(s).or_else(|| normalize_hex_digits(s))
}

fn strip_important(s: &str) -> &str {
    let Some(bang) = s.rfind('!') else { return s };
    if s[bang + 1..].trim().eq_ignore_ascii_case("important") {
        s[..bang].trim_end()
    } else {
        s
    }
}

/// Split a CSS functional colour argument list into its three channel tokens, supporting both
/// legacy comma-separated (`a, b, c[, alpha]`) and CSS Color 4 space-separated
/// (`a b c [/ alpha]`) forms without mixing them. Returns `None` for a fully transparent alpha.
fn split_color_args(inner: &str) -> Option<[&str; 3]> {
    let (args, alpha) = if inner.contains(',') {
        if inner.contains('/') {
            return None;
        }
        let mut parts = inner.split(',').map(str::trim);
        let mut next = || parts.next().filter(|p| !p.is_empty());
        let args = [next()?, next()?, next()?];
        let alpha = match parts.next() {
            None => None,
            Some(p) if !p.is_empty() && parts.next().is_none() => Some(p),
            _ => return None,
        };
        (args, alpha)
    } else {
        let (rgb_part, alpha) = match inner.split_once('/') {
            Some((_, right)) if right.contains('/') || right.trim().is_empty() => return None,
            Some((left, right)) => (left.trim(), Some(right.trim())),
            None => (inner, None),
        };
        let mut parts = rgb_part.split_whitespace();
        let args = [parts.next()?, parts.next()?, parts.next()?];
        if parts.next().is_some() {
            return None;
        }
        (args, alpha)
    };
    if let Some(a) = alpha
        && parse_alpha(a)? <= 0.0
    {
        return None;
    }
    Some(args)
}

/// Parses a finite CSS number, returning it with whether it carried a `%` suffix.
fn parse_number(tok: &str) -> Option<(f32, bool)> {
    let (num, pct) = tok.strip_suffix('%').map_or((tok, false), |n| (n, true));
    let n: f32 = num.parse().ok()?;
    n.is_finite().then_some((n, pct))
}

fn parse_alpha(tok: &str) -> Option<f32> {
    let (n, pct) = parse_number(tok)?;
    let v = if pct { n / 100.0 } else { n };
    Some(v.clamp(0.0, 1.0))
}

fn parse_rgb_channel(tok: &str) -> Option<u8> {
    let (n, pct) = parse_number(tok)?;
    let v = if pct { n * 2.55 } else { n };
    Some(v.clamp(0.0, 255.0).round() as u8)
}

fn parse_rgb_fn(inner: &str) -> Option<String> {
    // Parse in order so a bad channel skips the remaining float parses, as `parse_hsl_fn` does.
    let [r, g, b] = split_color_args(inner)?;
    Some(format_hex_rgb(parse_rgb_channel(r)?, parse_rgb_channel(g)?, parse_rgb_channel(b)?))
}

fn strip_suffix_ascii_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let start = s.len().checked_sub(suffix.len())?;
    if s.is_char_boundary(start) && s[start..].eq_ignore_ascii_case(suffix) {
        Some(&s[..start])
    } else {
        None
    }
}

fn parse_hue_deg(tok: &str) -> Option<f32> {
    type ToDeg = fn(f32) -> f32;
    const UNITS: [(&str, ToDeg); 4] = [
        ("deg", |v| v),
        ("grad", |v| v * 0.9),
        ("rad", f32::to_degrees),
        ("turn", |v| v * 360.0),
    ];
    let (num, to_deg) = UNITS
        .iter()
        .find_map(|&(unit, f)| Some((strip_suffix_ascii_ci(tok, unit)?, f)))
        .unwrap_or((tok, UNITS[0].1));
    let deg = to_deg(num.parse::<f32>().ok()?);
    deg.is_finite().then(|| deg.rem_euclid(360.0))
}

fn parse_percent_unit(tok: &str) -> Option<f32> {
    tok.ends_with('%').then(|| parse_alpha(tok)).flatten()
}

fn parse_hsl_fn(inner: &str) -> Option<String> {
    let [hs, ss, ls] = split_color_args(inner)?;
    let h = parse_hue_deg(hs)?;
    let s = parse_percent_unit(ss)?;
    let l = parse_percent_unit(ls)?;
    // CSS Color Module Level 4 hslToRgb. `h / 30` and `a` do not depend on `n`: compute them once.
    let (h30, a) = (h / 30.0, s * l.min(1.0 - l));
    let f = |n: f32| -> u8 {
        let k = (n + h30) % 12.0;
        let c = l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0);
        (c * 255.0).clamp(0.0, 255.0).round() as u8
    };
    Some(format_hex_rgb(f(0.0), f(8.0), f(4.0)))
}

/// Decodes `(shared_prefix, suffix_len, suffix_start)` for entry `idx` at byte offset `pos`
/// inside `NAMED_COLOR_SUFFIXES`.
#[inline]
fn decode_suffix_span(idx: usize, pos: usize) -> (usize, usize, usize) {
    let hdr = usize::from(NAMED_COLOR_HEADERS[idx]);
    let shared = hdr >> 4;
    let low = hdr & NAMED_COLOR_SUFFIX_ESCAPE;
    if low == NAMED_COLOR_SUFFIX_ESCAPE {
        (shared, usize::from(NAMED_COLOR_SUFFIXES[pos]), pos + 1)
    } else {
        (shared, low + 1, pos)
    }
}

/// Returns the uncompressed first color name of restart `block` directly from
/// `NAMED_COLOR_SUFFIXES`.
#[inline]
fn block_first_name(block: usize) -> &'static [u8] {
    let idx = block * NAMED_COLOR_BLOCK_SIZE;
    let pos = usize::from(NAMED_COLOR_BLOCK_OFFS[block]);
    let (_shared, len, start) = decode_suffix_span(idx, pos);
    &NAMED_COLOR_SUFFIXES[start..start + len]
}

/// Looks up a CSS named colour (ASCII case-insensitive) via binary search over 32-entry
/// front-coded restart blocks followed by a stack-buffered block scan.
fn lookup_named_color(name: &str) -> Option<[u8; 3]> {
    if name.is_empty() || name.len() > MAX_NAMED_COLOR_LEN || !name.is_ascii() {
        return None;
    }
    let mut lower = [0u8; MAX_NAMED_COLOR_LEN];
    for (dst, &src) in lower.iter_mut().zip(name.as_bytes()) {
        *dst = src.to_ascii_lowercase();
    }
    let key = &lower[..name.len()];
    let (mut lo, mut hi) = (0usize, NAMED_COLOR_BLOCK_COUNT);
    while lo < hi {
        let mid = lo.midpoint(hi);
        match block_first_name(mid).cmp(key) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => return Some(NAMED_COLOR_RGB[mid * NAMED_COLOR_BLOCK_SIZE]),
        }
    }
    if lo == 0 {
        return None;
    }
    let block = lo - 1;
    let start_idx = block * NAMED_COLOR_BLOCK_SIZE;
    let end_idx = (start_idx + NAMED_COLOR_BLOCK_SIZE).min(COUNT);
    let mut pos = usize::from(NAMED_COLOR_BLOCK_OFFS[block]);
    let mut buf = [0u8; MAX_NAMED_COLOR_LEN];
    let (_, first_len, first_start) = decode_suffix_span(start_idx, pos);
    let first_end = first_start + first_len;
    buf[..first_len].copy_from_slice(&NAMED_COLOR_SUFFIXES[first_start..first_end]);
    pos = first_end;
    for idx in start_idx + 1..end_idx {
        let (shared, suffix_len, suffix_start) = decode_suffix_span(idx, pos);
        let suffix_end = suffix_start + suffix_len;
        let len = shared + suffix_len;
        buf[shared..len].copy_from_slice(&NAMED_COLOR_SUFFIXES[suffix_start..suffix_end]);
        pos = suffix_end;
        match buf[..len].cmp(key) {
            std::cmp::Ordering::Less => {}
            std::cmp::Ordering::Greater => return None,
            std::cmp::Ordering::Equal => return Some(NAMED_COLOR_RGB[idx]),
        }
    }
    None
}

const COUNT: usize = 148;
const MAX_NAMED_COLOR_LEN: usize = 20;
const NAMED_COLOR_BLOCK_SIZE: usize = 32;
const NAMED_COLOR_BLOCK_COUNT: usize = COUNT.div_ceil(NAMED_COLOR_BLOCK_SIZE);
const NAMED_COLOR_MAX_SHARED: usize = 15;
const NAMED_COLOR_SUFFIX_ESCAPE: usize = 0x0F;

#[cfg(test)]
pub(crate) const NAMED_COLOR_COUNT: usize = COUNT;

#[cfg(test)]
pub(crate) fn named_color_at(i: usize) -> (&'static str, [u8; 3]) {
    (RAW[i].0, NAMED_COLOR_RGB[i])
}

/// All 148 standard CSS Color Module Level 4 named colours, sorted by ASCII lowercase name.
/// Compile-time source only; packed into `NAMED_COLOR_*` statics with zero runtime relocations.
#[rustfmt::skip]
const RAW: [(&str, [u8; 3]); COUNT] = [
    ("aliceblue", [0xf0, 0xf8, 0xff]), ("antiquewhite", [0xfa, 0xeb, 0xd7]),
    ("aqua", [0x00, 0xff, 0xff]), ("aquamarine", [0x7f, 0xff, 0xd4]),
    ("azure", [0xf0, 0xff, 0xff]), ("beige", [0xf5, 0xf5, 0xdc]),
    ("bisque", [0xff, 0xe4, 0xc4]), ("black", [0x00, 0x00, 0x00]),
    ("blanchedalmond", [0xff, 0xeb, 0xcd]), ("blue", [0x00, 0x00, 0xff]),
    ("blueviolet", [0x8a, 0x2b, 0xe2]), ("brown", [0xa5, 0x2a, 0x2a]),
    ("burlywood", [0xde, 0xb8, 0x87]), ("cadetblue", [0x5f, 0x9e, 0xa0]),
    ("chartreuse", [0x7f, 0xff, 0x00]), ("chocolate", [0xd2, 0x69, 0x1e]),
    ("coral", [0xff, 0x7f, 0x50]), ("cornflowerblue", [0x64, 0x95, 0xed]),
    ("cornsilk", [0xff, 0xf8, 0xdc]), ("crimson", [0xdc, 0x14, 0x3c]),
    ("cyan", [0x00, 0xff, 0xff]), ("darkblue", [0x00, 0x00, 0x8b]),
    ("darkcyan", [0x00, 0x8b, 0x8b]), ("darkgoldenrod", [0xb8, 0x86, 0x0b]),
    ("darkgray", [0xa9, 0xa9, 0xa9]), ("darkgreen", [0x00, 0x64, 0x00]),
    ("darkgrey", [0xa9, 0xa9, 0xa9]), ("darkkhaki", [0xbd, 0xb7, 0x6b]),
    ("darkmagenta", [0x8b, 0x00, 0x8b]), ("darkolivegreen", [0x55, 0x6b, 0x2f]),
    ("darkorange", [0xff, 0x8c, 0x00]), ("darkorchid", [0x99, 0x32, 0xcc]),
    ("darkred", [0x8b, 0x00, 0x00]), ("darksalmon", [0xe9, 0x96, 0x7a]),
    ("darkseagreen", [0x8f, 0xbc, 0x8f]), ("darkslateblue", [0x48, 0x3d, 0x8b]),
    ("darkslategray", [0x2f, 0x4f, 0x4f]), ("darkslategrey", [0x2f, 0x4f, 0x4f]),
    ("darkturquoise", [0x00, 0xce, 0xd1]), ("darkviolet", [0x94, 0x00, 0xd3]),
    ("deeppink", [0xff, 0x14, 0x93]), ("deepskyblue", [0x00, 0xbf, 0xff]),
    ("dimgray", [0x69, 0x69, 0x69]), ("dimgrey", [0x69, 0x69, 0x69]),
    ("dodgerblue", [0x1e, 0x90, 0xff]), ("firebrick", [0xb2, 0x22, 0x22]),
    ("floralwhite", [0xff, 0xfa, 0xf0]), ("forestgreen", [0x22, 0x8b, 0x22]),
    ("fuchsia", [0xff, 0x00, 0xff]), ("gainsboro", [0xdc, 0xdc, 0xdc]),
    ("ghostwhite", [0xf8, 0xf8, 0xff]), ("gold", [0xff, 0xd7, 0x00]),
    ("goldenrod", [0xda, 0xa5, 0x20]), ("gray", [0x80, 0x80, 0x80]),
    ("green", [0x00, 0x80, 0x00]), ("greenyellow", [0xad, 0xff, 0x2f]),
    ("grey", [0x80, 0x80, 0x80]), ("honeydew", [0xf0, 0xff, 0xf0]),
    ("hotpink", [0xff, 0x69, 0xb4]), ("indianred", [0xcd, 0x5c, 0x5c]),
    ("indigo", [0x4b, 0x00, 0x82]), ("ivory", [0xff, 0xff, 0xf0]),
    ("khaki", [0xf0, 0xe6, 0x8c]), ("lavender", [0xe6, 0xe6, 0xfa]),
    ("lavenderblush", [0xff, 0xf0, 0xf5]), ("lawngreen", [0x7c, 0xfc, 0x00]),
    ("lemonchiffon", [0xff, 0xfa, 0xcd]), ("lightblue", [0xad, 0xd8, 0xe6]),
    ("lightcoral", [0xf0, 0x80, 0x80]), ("lightcyan", [0xe0, 0xff, 0xff]),
    ("lightgoldenrodyellow", [0xfa, 0xfa, 0xd2]), ("lightgray", [0xd3, 0xd3, 0xd3]),
    ("lightgreen", [0x90, 0xee, 0x90]), ("lightgrey", [0xd3, 0xd3, 0xd3]),
    ("lightpink", [0xff, 0xb6, 0xc1]), ("lightsalmon", [0xff, 0xa0, 0x7a]),
    ("lightseagreen", [0x20, 0xb2, 0xaa]), ("lightskyblue", [0x87, 0xce, 0xfa]),
    ("lightslategray", [0x77, 0x88, 0x99]), ("lightslategrey", [0x77, 0x88, 0x99]),
    ("lightsteelblue", [0xb0, 0xc4, 0xde]), ("lightyellow", [0xff, 0xff, 0xe0]),
    ("lime", [0x00, 0xff, 0x00]), ("limegreen", [0x32, 0xcd, 0x32]),
    ("linen", [0xfa, 0xf0, 0xe6]), ("magenta", [0xff, 0x00, 0xff]),
    ("maroon", [0x80, 0x00, 0x00]), ("mediumaquamarine", [0x66, 0xcd, 0xaa]),
    ("mediumblue", [0x00, 0x00, 0xcd]), ("mediumorchid", [0xba, 0x55, 0xd3]),
    ("mediumpurple", [0x93, 0x70, 0xdb]), ("mediumseagreen", [0x3c, 0xb3, 0x71]),
    ("mediumslateblue", [0x7b, 0x68, 0xee]), ("mediumspringgreen", [0x00, 0xfa, 0x9a]),
    ("mediumturquoise", [0x48, 0xd1, 0xcc]), ("mediumvioletred", [0xc7, 0x15, 0x85]),
    ("midnightblue", [0x19, 0x19, 0x70]), ("mintcream", [0xf5, 0xff, 0xfa]),
    ("mistyrose", [0xff, 0xe4, 0xe1]), ("moccasin", [0xff, 0xe4, 0xb5]),
    ("navajowhite", [0xff, 0xde, 0xad]), ("navy", [0x00, 0x00, 0x80]),
    ("oldlace", [0xfd, 0xf5, 0xe6]), ("olive", [0x80, 0x80, 0x00]),
    ("olivedrab", [0x6b, 0x8e, 0x23]), ("orange", [0xff, 0xa5, 0x00]),
    ("orangered", [0xff, 0x45, 0x00]), ("orchid", [0xda, 0x70, 0xd6]),
    ("palegoldenrod", [0xee, 0xe8, 0xaa]), ("palegreen", [0x98, 0xfb, 0x98]),
    ("paleturquoise", [0xaf, 0xee, 0xee]), ("palevioletred", [0xdb, 0x70, 0x93]),
    ("papayawhip", [0xff, 0xef, 0xd5]), ("peachpuff", [0xff, 0xda, 0xb9]),
    ("peru", [0xcd, 0x85, 0x3f]), ("pink", [0xff, 0xc0, 0xcb]),
    ("plum", [0xdd, 0xa0, 0xdd]), ("powderblue", [0xb0, 0xe0, 0xe6]),
    ("purple", [0x80, 0x00, 0x80]), ("rebeccapurple", [0x66, 0x33, 0x99]),
    ("red", [0xff, 0x00, 0x00]), ("rosybrown", [0xbc, 0x8f, 0x8f]),
    ("royalblue", [0x41, 0x69, 0xe1]), ("saddlebrown", [0x8b, 0x45, 0x13]),
    ("salmon", [0xfa, 0x80, 0x72]), ("sandybrown", [0xf4, 0xa4, 0x60]),
    ("seagreen", [0x2e, 0x8b, 0x57]), ("seashell", [0xff, 0xf5, 0xee]),
    ("sienna", [0xa0, 0x52, 0x2d]), ("silver", [0xc0, 0xc0, 0xc0]),
    ("skyblue", [0x87, 0xce, 0xeb]), ("slateblue", [0x6a, 0x5a, 0xcd]),
    ("slategray", [0x70, 0x80, 0x90]), ("slategrey", [0x70, 0x80, 0x90]),
    ("snow", [0xff, 0xfa, 0xfa]), ("springgreen", [0x00, 0xff, 0x7f]),
    ("steelblue", [0x46, 0x82, 0xb4]), ("tan", [0xd2, 0xb4, 0x8c]),
    ("teal", [0x00, 0x80, 0x80]), ("thistle", [0xd8, 0xbf, 0xd8]),
    ("tomato", [0xff, 0x63, 0x47]), ("turquoise", [0x40, 0xe0, 0xd0]),
    ("violet", [0xee, 0x82, 0xee]), ("wheat", [0xf5, 0xde, 0xb3]),
    ("white", [0xff, 0xff, 0xff]), ("whitesmoke", [0xf5, 0xf5, 0xf5]),
    ("yellow", [0xff, 0xff, 0x00]), ("yellowgreen", [0x9a, 0xcd, 0x32]),
];

const fn shared_prefix_len(prev: &[u8], cur: &[u8]) -> usize {
    let mut shared = 0;
    while shared < prev.len() && shared < cur.len() && prev[shared] == cur[shared] {
        shared += 1;
    }
    if shared > NAMED_COLOR_MAX_SHARED { NAMED_COLOR_MAX_SHARED } else { shared }
}

const fn suffix_stream_len(items: &[(&str, [u8; 3])]) -> usize {
    let (mut sum, mut i) = (0, 0);
    while i < items.len() {
        let cur = items[i].0.as_bytes();
        let shared = if i % NAMED_COLOR_BLOCK_SIZE == 0 {
            0
        } else {
            shared_prefix_len(items[i - 1].0.as_bytes(), cur)
        };
        let suffix_len = cur.len() - shared;
        sum += if suffix_len > NAMED_COLOR_SUFFIX_ESCAPE { 1 + suffix_len } else { suffix_len };
        i += 1;
    }
    sum
}

const fn bytes_lt(a: &[u8], b: &[u8]) -> bool {
    let mut i = 0;
    while i < a.len() && i < b.len() {
        if a[i] != b[i] {
            return a[i] < b[i];
        }
        i += 1;
    }
    a.len() < b.len()
}

/// Packs `items` into block-32 split-stream front-coding:
/// - `NAMED_COLOR_HEADERS[i]` stores `(shared << 4) | (suffix_len - 1)` (`shared <= 15`),
///   or `(shared << 4) | 0x0F` with a leading `suffix_len` byte when `suffix_len >= 16`.
/// - `NAMED_COLOR_SUFFIXES` stores concatenated suffixes (plus any escape length bytes).
/// - `NAMED_COLOR_BLOCK_OFFS[b]` stores the byte offset of restart entry `b * 32`.
const fn pack_names<const S: usize>(
    items: &[(&str, [u8; 3])],
) -> ([u16; NAMED_COLOR_BLOCK_COUNT], [u8; COUNT], [u8; S]) {
    assert!(items.len() == COUNT, "named color count mismatch");
    let mut block_offs = [0u16; NAMED_COLOR_BLOCK_COUNT];
    let mut headers = [0u8; COUNT];
    let mut suffixes = [0u8; S];
    let (mut pos, mut i) = (0usize, 0usize);
    while i < COUNT {
        let cur = items[i].0.as_bytes();
        assert!(!cur.is_empty(), "named color must be non-empty");
        assert!(cur.len() <= MAX_NAMED_COLOR_LEN, "named color exceeds max length");
        let mut j = 0;
        while j < cur.len() {
            assert!(cur[j].is_ascii_lowercase(), "named color must be ASCII lowercase");
            j += 1;
        }
        if i > 0 {
            assert!(bytes_lt(items[i - 1].0.as_bytes(), cur), "named colors must be strictly sorted");
        }
        let shared = if i % NAMED_COLOR_BLOCK_SIZE == 0 {
            assert!(pos <= u16::MAX as usize, "named color suffix offset exceeds u16::MAX");
            block_offs[i / NAMED_COLOR_BLOCK_SIZE] = pos as u16;
            0
        } else {
            shared_prefix_len(items[i - 1].0.as_bytes(), cur)
        };
        let suffix_len = cur.len() - shared;
        assert!(suffix_len >= 1 && suffix_len <= u8::MAX as usize, "named color suffix length out of range");
        if suffix_len > NAMED_COLOR_SUFFIX_ESCAPE {
            headers[i] = ((shared as u8) << 4) | (NAMED_COLOR_SUFFIX_ESCAPE as u8);
            suffixes[pos] = suffix_len as u8;
            pos += 1;
        } else {
            headers[i] = ((shared as u8) << 4) | ((suffix_len - 1) as u8);
        }
        let mut k = shared;
        while k < cur.len() {
            suffixes[pos] = cur[k];
            pos += 1;
            k += 1;
        }
        i += 1;
    }
    assert!(pos == S, "named color suffix pool length mismatch");
    (block_offs, headers, suffixes)
}

const fn pack_rgb<const N: usize>(items: &[(&str, [u8; 3])]) -> [[u8; 3]; N] {
    assert!(items.len() == N, "named color rgb count mismatch");
    let (mut out, mut i) = ([[0u8; 3]; N], 0);
    while i < items.len() {
        out[i] = items[i].1;
        i += 1;
    }
    out
}

const SUFFIX_LEN: usize = suffix_stream_len(&RAW);
const PACKED: ([u16; NAMED_COLOR_BLOCK_COUNT], [u8; COUNT], [u8; SUFFIX_LEN]) = pack_names(&RAW);
static NAMED_COLOR_BLOCK_OFFS: [u16; NAMED_COLOR_BLOCK_COUNT] = PACKED.0;
static NAMED_COLOR_HEADERS: [u8; COUNT] = PACKED.1;
static NAMED_COLOR_SUFFIXES: [u8; SUFFIX_LEN] = PACKED.2;
static NAMED_COLOR_RGB: [[u8; 3]; COUNT] = pack_rgb(&RAW);

#[cfg(test)]
#[path = "color_fast_tests.rs"]
mod color_fast_tests;
