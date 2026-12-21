/// Strips one pair of surrounding `"…"` quotes (unescaping `\"`), then runs [`clean`].
pub(crate) fn clean_quoted(s: &str) -> String {
    let t = s.trim();
    if let Some(inner) = t.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        return clean(&inner.replace("\\\"", "\""));
    }
    clean(t)
}

/// The first word of a statement, split at whitespace or `:` (`subgraph` in
/// `subgraph one[One]`).
pub(crate) fn keyword(s: &str) -> &str {
    s.split(|c: char| c.is_whitespace() || c == ':').next().unwrap_or("")
}

/// A `title` statement's text, cleaned; `None` when it says nothing.
pub(crate) fn parse_title_rest(s: &str) -> Option<String> {
    let t = clean_quoted(s["title".len()..].trim());
    (!t.is_empty()).then_some(t)
}

/// Mermaid label markup to plain text: `<br>` and `\n` breaks, entity codes, markdown-string backticks.
pub(crate) fn clean(s: &str) -> String {
    let s = s.trim();
    // A markdown string's wrapping pair; backticks inside it mark code ([`crate::canvas::code`]).
    let s = s.strip_prefix('`').and_then(|s| s.strip_suffix('`')).filter(|s| !s.contains('`')).unwrap_or(s);
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(['<', '#', '&', '\\']) {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let bytes = rest.as_bytes();
        let (rep, len) = if bytes.get(..4).is_some_and(|b| b.eq_ignore_ascii_case(b"<br>")) {
            ("\n", 4)
        } else if bytes.get(..5).is_some_and(|b| b.eq_ignore_ascii_case(b"<br/>")) {
            ("\n", 5)
        } else if bytes.get(..6).is_some_and(|b| b.eq_ignore_ascii_case(b"<br />")) {
            ("\n", 6)
        } else if rest.starts_with("\\n") {
            ("\n", 2)
        } else if rest.starts_with("#quot;") {
            ("\"", 6)
        } else if rest.starts_with("#59;") {
            (";", 4)
        } else if rest.starts_with("#35;") {
            ("#", 4)
        } else if rest.starts_with("&amp;") {
            ("&", 5)
        } else if rest.starts_with("&lt;") {
            ("<", 4)
        } else if rest.starts_with("&gt;") {
            (">", 4)
        } else if rest.starts_with("&quot;") {
            ("\"", 6)
        } else if rest.starts_with("&apos;") || rest.starts_with("#apos;") {
            ("'", 6)
        } else {
            (&rest[..1], 1)
        };
        out.push_str(rep);
        rest = &rest[len..];
    }
    out.push_str(rest);
    let mut trimmed = String::with_capacity(out.len());
    for (i, line) in out.lines().enumerate() {
        if i > 0 {
            trimmed.push('\n');
        }
        trimmed.push_str(line.trim());
    }
    trimmed
}

/// What follows keyword `w` and a space, trimmed.
pub(crate) fn word<'a>(l: &'a str, w: &str) -> Option<&'a str> {
    l.strip_prefix(w).filter(|r| r.is_empty() || r.starts_with(char::is_whitespace)).map(str::trim)
}

/// A line split at `;` outside quotes and brackets (and never at an HTML entity's `;`).
pub(crate) fn statements(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut quoted, mut escaped, mut brackets) = (0usize, false, false, 0usize);
    for (i, c) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if quoted {
            match c {
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => quoted = true,
            '[' | '(' | '{' => brackets += 1,
            ']' | ')' | '}' => brackets = brackets.saturating_sub(1),
            ';' if brackets == 0 && !ends_with_entity(&line[start..i]) => {
                out.push(&line[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&line[start..]);
    out.into_iter().map(str::trim).filter(|s| !s.is_empty() && !s.starts_with("%%")).collect()
}

/// Whether `before_semi` ends with a Mermaid or HTML entity head (the part before `;`), such as
/// `&amp`, `#quot`, or a 1–6 digit `#59` numeric reference.
///
/// Numeric `#digits` tails are excluded inside `style`, `classDef`, and `linkStyle` directives and
/// after CSS colour properties (for 3-, 4-, or 6-digit hex values) so `fill:#333;` still ends its
/// statement.
fn ends_with_entity(before_semi: &str) -> bool {
    const NAMED: &[&[u8]] = &[b"&amp", b"&lt", b"&gt", b"&quot", b"&apos", b"#quot", b"#apos"];
    let bytes = before_semi.as_bytes();
    if NAMED.iter().any(|ent| {
        bytes
            .len()
            .checked_sub(ent.len())
            .and_then(|at| bytes.get(at..))
            .is_some_and(|tail| tail.eq_ignore_ascii_case(ent))
    }) {
        return true;
    }
    if is_style_directive(before_semi) {
        return false;
    }
    let digits = bytes.iter().rev().take_while(|b| b.is_ascii_digit()).count();
    if !(1..=6).contains(&digits) {
        return false;
    }
    let Some(hash) = bytes.len().checked_sub(digits + 1) else {
        return false;
    };
    if bytes[hash] != b'#' {
        return false;
    }
    !(matches!(digits, 3 | 4 | 6) && after_css_color_prop(&before_semi[..hash]))
}

/// Whether `frag` starts with a Mermaid CSS directive (`style`, `classDef`, or `linkStyle`)
/// followed by whitespace (ASCII case-insensitive).
fn is_style_directive(frag: &str) -> bool {
    const DIRECTIVES: &[&[u8]] = &[b"style", b"classdef", b"linkstyle"];
    let trimmed = frag.trim_start();
    let bytes = trimmed.as_bytes();
    DIRECTIVES.iter().any(|kw| {
        bytes.get(..kw.len()).is_some_and(|head| head.eq_ignore_ascii_case(kw))
            && trimmed[kw.len()..].starts_with(char::is_whitespace)
    })
}

/// Whether `before_hash` immediately follows a CSS colour property (`fill:`, `stroke:`, `color:`,
/// `background:`, or `background-color:`), allowing whitespace around `:`.
fn after_css_color_prop(before_hash: &str) -> bool {
    const PROPS: &[&[u8]] = &[b"fill", b"stroke", b"color", b"background", b"background-color"];
    let Some(before_colon) = before_hash.trim_end().strip_suffix(':') else {
        return false;
    };
    let name = before_colon.trim_end();
    let bytes = name.as_bytes();
    PROPS.iter().any(|prop| {
        let Some(at) = bytes.len().checked_sub(prop.len()) else {
            return false;
        };
        bytes[at..].eq_ignore_ascii_case(prop)
            && name[..at].chars().next_back().is_none_or(|c| !c.is_alphanumeric() && c != '_' && c != '-')
    })
}

/// A byte cursor over one statement.
pub(crate) struct Cur<'a> {
    pub s: &'a str,
    pub i: usize,
}

impl<'a> Cur<'a> {
    pub fn new(s: &'a str) -> Self {
        Cur { s, i: 0 }
    }
    pub fn rest(&self) -> &'a str {
        &self.s[self.i..]
    }
    pub fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }
    pub fn peek2(&self) -> Option<char> {
        self.rest().chars().nth(1)
    }
    pub fn bump(&mut self) {
        if let Some(c) = self.peek() {
            self.i += c.len_utf8();
        }
    }
    pub fn eat(&mut self, t: &str) -> bool {
        let hit = self.rest().starts_with(t);
        if hit {
            self.i += t.len();
        }
        hit
    }
    pub fn skip_ws(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.bump();
        }
    }
    pub fn done(&self) -> bool {
        self.i >= self.s.len()
    }
}

static POW10_EXACT: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
    1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
];

static POW10_STEP: [f64; 15] = [
    1e0, 1e22, 1e44, 1e66, 1e88, 1e110, 1e132, 1e154, 1e176, 1e198, 1e220, 1e242, 1e264, 1e286,
    1e308,
];

const U64_DEC_SAFE: u64 = (u64::MAX - 9) / 10;

fn scale_pow10(mut val: f64, exp: i32) -> f64 {
    if exp == 0 {
        return val;
    }
    const STEP: usize = 22;
    let last = POW10_STEP.len() - 1;
    if exp > 0 {
        let e = exp as usize;
        if e < POW10_EXACT.len() {
            return val * POW10_EXACT[e];
        }
        let (mut q, r) = (e / STEP, e % STEP);
        if r > 0 {
            val *= POW10_EXACT[r];
        }
        while q > last {
            val *= POW10_STEP[last];
            q -= last;
        }
        return val * POW10_STEP[q];
    }
    let e = exp.unsigned_abs() as usize;
    if e < POW10_EXACT.len() {
        return val / POW10_EXACT[e];
    }
    let (mut q, r) = (e / STEP, e % STEP);
    if r > 0 {
        val /= POW10_EXACT[r];
    }
    while q > last {
        val /= POW10_STEP[last];
        q -= last;
    }
    val / POW10_STEP[q]
}

/// Parses a finite ASCII decimal floating-point literal (optional sign, digits with optional
/// fraction, optional `e`/`E` exponent), returning `None` on malformed input, `NaN`, or overflow.
///
/// Kept self-contained so `mermaid.wasm` does not link `core::num::dec2flt` or its
/// `POWER_OF_FIVE_128` lookup table.
pub(crate) fn parse_f64(s: &str) -> Option<f64> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut neg = false;
    if let Some(&b @ (b'+' | b'-')) = bytes.get(i) {
        neg = b == b'-';
        i += 1;
    }
    let mut mantissa = 0u64;
    let mut exp_adj = 0i32;
    let mut digits = false;
    while let Some(&b) = bytes.get(i) {
        if !b.is_ascii_digit() {
            break;
        }
        digits = true;
        if mantissa <= U64_DEC_SAFE {
            mantissa = mantissa * 10 + u64::from(b - b'0');
        } else {
            exp_adj = exp_adj.saturating_add(1);
        }
        i += 1;
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        while let Some(&b) = bytes.get(i) {
            if !b.is_ascii_digit() {
                break;
            }
            digits = true;
            if mantissa <= U64_DEC_SAFE {
                mantissa = mantissa * 10 + u64::from(b - b'0');
                exp_adj = exp_adj.saturating_sub(1);
            }
            i += 1;
        }
    }
    if !digits {
        return None;
    }
    let mut raw_exp = 0i32;
    let mut exp_neg = false;
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        i += 1;
        if let Some(&b @ (b'+' | b'-')) = bytes.get(i) {
            exp_neg = b == b'-';
            i += 1;
        }
        let mut exp_digits = false;
        while let Some(&b) = bytes.get(i) {
            if !b.is_ascii_digit() {
                break;
            }
            exp_digits = true;
            raw_exp = raw_exp
                .saturating_mul(10)
                .saturating_add(i32::from(b - b'0'))
                .min(1_000_000_000);
            i += 1;
        }
        if !exp_digits {
            return None;
        }
    }
    if i != bytes.len() {
        return None;
    }
    let zero = if neg { -0.0 } else { 0.0 };
    if mantissa == 0 {
        return Some(zero);
    }
    let total = exp_adj.saturating_add(if exp_neg { -raw_exp } else { raw_exp });
    if total > 309 {
        return None;
    }
    if total < -344 {
        return Some(zero);
    }
    let mut val = scale_pow10(mantissa as f64, total);
    if neg {
        val = -val;
    }
    if val.is_finite() { Some(val) } else { None }
}

/// Parses a finite ASCII decimal floating-point literal into `f32` via [`parse_f64`].
pub(crate) fn parse_f32(s: &str) -> Option<f32> {
    let val = parse_f64(s)? as f32;
    if val.is_finite() { Some(val) } else { None }
}

/// Returns the largest integer power of ten not exceeding `x.max(1e-9)` (capped at `1e308`),
/// avoiding `f64::log10` and `f64::powf` in `mermaid.wasm`.
pub(crate) fn floor_pow10(x: f64) -> f64 {
    if x.is_nan() || x <= 1e-9 {
        return 1e-9;
    }
    if x >= 1e308 {
        return 1e308;
    }
    if x < 1.0 {
        let mut k = 1usize;
        while k < 9 && 1.0 / POW10_EXACT[k] > x {
            k += 1;
        }
        return 1.0 / POW10_EXACT[k];
    }
    let (mut lo, mut hi) = (0usize, 308usize);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if scale_pow10(1.0, mid as i32) <= x {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    scale_pow10(1.0, lo as i32)
}

/// Appends `b` as two lowercase hexadecimal ASCII digits without pulling in `core::fmt::LowerHex`.
pub(crate) fn push_hex_byte(out: &mut String, b: u8) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(char::from(HEX[usize::from(b >> 4)]));
    out.push(char::from(HEX[usize::from(b & 0x0f)]));
}

/// Appends `v` as base-10 ASCII padded to `width` using d3 padding rules (`'0'` zero-pads after a
/// leading `'-'`, `'_'` space-pads on the left, anything else disables padding).
pub(crate) fn push_i64_padded(out: &mut String, v: i64, width: usize, pad: char) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    let mut n = v.unsigned_abs();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let neg = v < 0;
    let fill = width.saturating_sub((buf.len() - i) + usize::from(neg));
    if pad == '0' {
        if neg {
            out.push('-');
        }
        for _ in 0..fill {
            out.push('0');
        }
    } else {
        if pad == '_' {
            for _ in 0..fill {
                out.push(' ');
            }
        }
        if neg {
            out.push('-');
        }
    }
    if let Ok(digits) = std::str::from_utf8(&buf[i..]) {
        out.push_str(digits);
    }
}

/// Appends the exact decimal expansion of a finite IEEE-754 `f64` integer (`abs >= 2^52`).
fn push_f64_int(out: &mut String, abs: f64) {
    const BASE: u64 = 1_000_000_000;
    let bits = abs.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32 - 1023;
    let mantissa = (bits & ((1u64 << 52) - 1)) | (1u64 << 52);
    let mut shift = (exp - 52) as u32;
    let mut limbs = [0u32; 35];
    limbs[0] = (mantissa % BASE) as u32;
    let hi = mantissa / BASE;
    let mut len = if hi > 0 {
        limbs[1] = hi as u32;
        2
    } else {
        1
    };
    while shift > 0 {
        let step = shift.min(29);
        let mut carry = 0u64;
        for limb in &mut limbs[..len] {
            let v = (u64::from(*limb) << step) + carry;
            *limb = (v % BASE) as u32;
            carry = v / BASE;
        }
        while carry > 0 && len < limbs.len() {
            limbs[len] = (carry % BASE) as u32;
            carry /= BASE;
            len += 1;
        }
        shift -= step;
    }
    push_i64_padded(out, i64::from(limbs[len - 1]), 0, '-');
    for &limb in limbs[..len - 1].iter().rev() {
        push_i64_padded(out, i64::from(limb), 9, '0');
    }
}

/// Appends `v` as a fixed-point decimal with at most `decimals` fractional digits (`0`, `2`, or
/// `3`), dropping trailing fractional zeros and any bare decimal point, without pulling in
/// `core::fmt::float` (`flt2dec`).
pub(crate) fn push_trimmed_fixed(out: &mut String, v: f64, decimals: u8) {
    if v.is_nan() {
        out.push_str("NaN");
        return;
    }
    let neg = v.is_sign_negative();
    let abs = v.abs();
    if abs.is_infinite() {
        if neg {
            out.push('-');
        }
        out.push_str("inf");
        return;
    }
    if abs >= 4_503_599_627_370_496.0 {
        if neg {
            out.push('-');
        }
        push_f64_int(out, abs);
        return;
    }
    if decimals == 0 {
        let whole = abs.round_ties_even() as i64;
        if neg && whole > 0 {
            out.push('-');
        }
        push_i64_padded(out, whole, 0, '-');
        return;
    }
    let (scale, mut width) = if decimals == 3 {
        (1_000u64, 3usize)
    } else {
        (100u64, 2usize)
    };
    let trunc = abs.trunc();
    let mut whole = trunc as i64;
    let mut frac = ((abs - trunc) * scale as f64).round_ties_even() as u64;
    if frac == scale {
        whole += 1;
        frac = 0;
    }
    if neg && (whole > 0 || frac > 0) {
        out.push('-');
    }
    push_i64_padded(out, whole, 0, '-');
    if frac == 0 {
        return;
    }
    while frac % 10 == 0 {
        frac /= 10;
        width -= 1;
    }
    out.push('.');
    push_i64_padded(out, frac as i64, width, '0');
}
