use std::cmp::Ordering;

/// Strips one pair of surrounding `"…"` quotes (unescaping `\"`), then runs [`clean`].
pub(crate) fn clean_quoted(s: &str) -> String {
    let t = s.trim();
    let (inner, unescape) = t.strip_prefix('"').and_then(|r| r.strip_suffix('"')).map_or((t, false), |r| (r, true));
    clean_inner(inner, unescape)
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

/// Sets bit 7 of each byte lane iff that lane equals `b` (strictly carry-free across lanes).
#[inline]
const fn eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ ((b as u64) * 0x0101_0101_0101_0101);
    !((x & 0x7f7f_7f7f_7f7f_7f7f).wrapping_add(0x7f7f_7f7f_7f7f_7f7f) | x) & 0x8080_8080_8080_8080
}

#[inline]
fn find_clean_trigger(bytes: &[u8]) -> Option<usize> {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(*chunk);
        let m = eq_byte(w, b'<') | eq_byte(w, b'#') | eq_byte(w, b'&') | eq_byte(w, b'\\') | eq_byte(w, b'\n');
        if m != 0 { return Some(idx * 8 + (m.trailing_zeros() >> 3) as usize); }
    }
    tail.iter().position(|&b| matches!(b, b'<' | b'#' | b'&' | b'\\' | b'\n')).map(|i| chunks.len() * 8 + i)
}

/// Mermaid label markup to plain text: `<br>` and `\n` breaks, entity codes, markdown-string backticks.
pub(crate) fn clean(s: &str) -> String { clean_inner(s, false) }

fn clean_inner(s: &str, unescape_quote: bool) -> String {
    let s = s.trim();
    // A markdown string's wrapping pair; backticks inside it mark code ([`crate::canvas::code`]).
    let mut rest = s.strip_prefix('`').and_then(|s| s.strip_suffix('`')).filter(|s| !s.contains('`')).unwrap_or(s);
    let Some(mut i) = find_clean_trigger(rest.as_bytes()) else { return rest.trim().to_owned(); };
    let mut out = String::with_capacity(rest.len());
    let (mut line_start, mut ended_nl) = (0usize, false);
    loop {
        let seg = &rest[..i];
        if !seg.is_empty() {
            let piece = if out.len() == line_start { seg.trim_start() } else { seg };
            out.push_str(piece);
            ended_nl = false;
        }
        rest = &rest[i..];
        if rest.is_empty() { break; }
        let b = rest.as_bytes();
        let (rep, len) = match b[0] {
            b'\n' => ("\n", 1),
            b'<' if b.get(..4).is_some_and(|p| p.eq_ignore_ascii_case(b"<br>")) => ("\n", 4),
            b'<' if b.get(..5).is_some_and(|p| p.eq_ignore_ascii_case(b"<br/>")) => ("\n", 5),
            b'<' if b.get(..6).is_some_and(|p| p.eq_ignore_ascii_case(b"<br />")) => ("\n", 6),
            b'\\' if matches!(b.get(1), Some(b'n')) => ("\n", 2),
            b'\\' if unescape_quote && matches!(b.get(1), Some(b'"')) => ("\"", 2),
            b'#' | b'&' if rest[1..].starts_with("quot;") => ("\"", 6),
            b'#' | b'&' if rest[1..].starts_with("apos;") => ("'", 6),
            b'#' if rest.starts_with("#59;") => (";", 4),
            b'#' if rest.starts_with("#35;") => ("#", 4),
            b'&' if rest.starts_with("&amp;") => ("&", 5),
            b'&' if rest.starts_with("&lt;") => ("<", 4),
            b'&' if rest.starts_with("&gt;") => (">", 4),
            _ => (&rest[..1], 1),
        };
        if rep == "\n" {
            let end = line_start + out[line_start..].trim_end().len();
            out.truncate(end);
            out.push('\n');
            (line_start, ended_nl) = (out.len(), true);
        } else {
            out.push_str(rep);
            ended_nl = false;
        }
        rest = &rest[len..];
        i = find_clean_trigger(rest.as_bytes()).unwrap_or(rest.len());
    }
    let end = if ended_nl { out.len().saturating_sub(1) } else { line_start + out[line_start..].trim_end().len() };
    out.truncate(end);
    out
}

/// What follows keyword `w` and a space, trimmed.
pub(crate) fn word<'a>(l: &'a str, w: &str) -> Option<&'a str> {
    l.strip_prefix(w).filter(|r| r.is_empty() || r.starts_with(char::is_whitespace)).map(str::trim)
}

/// A line split at `;` outside quotes and brackets (and never at an HTML entity's `;`).
pub(crate) fn statements(line: &str) -> Vec<&str> {
    let bytes = line.as_bytes();
    if !bytes.contains(&b';') {
        let t = line.trim();
        return if t.is_empty() || t.starts_with("%%") { Vec::new() } else { vec![t] };
    }
    let mut out = Vec::new();
    let (mut start, mut quoted, mut escaped, mut brackets) = (0usize, false, false, 0usize);
    for (i, &b) in bytes.iter().enumerate() {
        if escaped { escaped = false; continue; }
        if quoted {
            if b == b'\\' { escaped = true; } else if b == b'"' { quoted = false; }
            continue;
        }
        match b {
            b'"' => quoted = true,
            b'[' | b'(' | b'{' => brackets += 1,
            b']' | b')' | b'}' => brackets = brackets.saturating_sub(1),
            b';' if brackets == 0 && !ends_with_entity(&line[start..i]) => {
                push_stmt(&mut out, &line[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    push_stmt(&mut out, &line[start..]);
    out
}

#[inline]
fn push_stmt<'a>(out: &mut Vec<&'a str>, frag: &'a str) {
    let t = frag.trim();
    if !t.is_empty() && !t.starts_with("%%") { out.push(t); }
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

const U64_DEC_SAFE: u64 = (u64::MAX - 9) / 10;
const BIG_LIMBS: usize = 96;
const MAX_SIG_DIGITS: usize = 768;

#[derive(Clone, Copy)]
struct FloatFmt {
    prec: u32,
    e_min: i32,
    e_max: i32,
    bias: i32,
    exp_bits: u32,
}

const F64_FMT: FloatFmt = FloatFmt { prec: 53, e_min: -1022, e_max: 1023, bias: 1023, exp_bits: 11 };
const F32_FMT: FloatFmt = FloatFmt { prec: 24, e_min: -126, e_max: 127, bias: 127, exp_bits: 8 };

struct BigUint {
    limbs: [u32; BIG_LIMBS],
    len: usize,
}

impl BigUint {
    fn from_u64(v: u64) -> Self {
        let mut out = Self { limbs: [0; BIG_LIMBS], len: 0 };
        if v != 0 {
            out.limbs[0] = v as u32;
            out.limbs[1] = (v >> 32) as u32;
            out.len = if out.limbs[1] != 0 { 2 } else { 1 };
        }
        out
    }

    fn bit_len(&self) -> usize {
        if self.len == 0 {
            return 0;
        }
        (self.len - 1) * 32 + (32 - self.limbs[self.len - 1].leading_zeros() as usize)
    }

    fn mul_add(&mut self, mul: u32, add: u32) {
        let mut carry = u64::from(add);
        let m = u64::from(mul);
        for limb in &mut self.limbs[..self.len] {
            let v = u64::from(*limb) * m + carry;
            *limb = v as u32;
            carry = v >> 32;
        }
        if carry != 0 && self.len < BIG_LIMBS {
            self.limbs[self.len] = carry as u32;
            self.len += 1;
        }
    }

    fn mul_pow5(&mut self, mut exp: usize) {
        const FIVE_13: u32 = 1_220_703_125;
        while exp >= 13 {
            self.mul_add(FIVE_13, 0);
            exp -= 13;
        }
        if exp > 0 {
            self.mul_add(5u32.pow(exp as u32), 0);
        }
    }

    fn shl(&mut self, shift: usize) {
        if self.len == 0 || shift == 0 {
            return;
        }
        let (words, bits) = (shift / 32, shift % 32);
        if words >= BIG_LIMBS {
            self.len = 0;
            return;
        }
        if words > 0 {
            let new_len = (self.len + words).min(BIG_LIMBS);
            self.limbs.copy_within(..new_len - words, words);
            self.limbs[..words].fill(0);
            self.len = new_len;
        }
        if bits > 0 {
            let mut carry = 0u32;
            for limb in &mut self.limbs[words..self.len] {
                let cur = *limb;
                *limb = (cur << bits) | carry;
                carry = cur >> (32 - bits);
            }
            if carry != 0 && self.len < BIG_LIMBS {
                self.limbs[self.len] = carry;
                self.len += 1;
            }
        }
    }

    fn shifted_limb(&self, idx: usize, words: usize, bits: usize) -> u32 {
        if idx < words {
            return 0;
        }
        let src = idx - words;
        let lo = if src < self.len { self.limbs[src] << bits } else { 0 };
        let hi = if bits > 0 && src > 0 && src - 1 < self.len { self.limbs[src - 1] >> (32 - bits) } else { 0 };
        lo | hi
    }

    fn cmp_shifted(&self, other: &Self, shift: usize) -> Ordering {
        if other.len == 0 {
            return self.len.cmp(&0);
        }
        let (sb, ob) = (self.bit_len(), other.bit_len().saturating_add(shift));
        if sb != ob {
            return sb.cmp(&ob);
        }
        let (words, bits) = (shift / 32, shift % 32);
        for i in (0..self.len).rev() {
            let ord = self.limbs[i].cmp(&other.shifted_limb(i, words, bits));
            if ord != Ordering::Equal {
                return ord;
            }
        }
        Ordering::Equal
    }

    fn sub_shifted(&mut self, other: &Self, shift: usize) {
        let (words, bits) = (shift / 32, shift % 32);
        let mut borrow = 0u64;
        for i in words..self.len {
            let a = u64::from(self.limbs[i]);
            let b = u64::from(other.shifted_limb(i, words, bits)) + borrow;
            self.limbs[i] = a.wrapping_sub(b) as u32;
            borrow = u64::from(a < b);
        }
        while self.len > 0 && self.limbs[self.len - 1] == 0 {
            self.len -= 1;
        }
    }
}

/// Rounds `(-1)^neg * num * 10^dec_exp` directly to the IEEE-754 bit pattern described by `fmt`
/// using round-to-nearest ties-to-even, returning `None` on overflow to infinity.
fn round_dec_bigint(mut num: BigUint, dec_exp: i32, neg: bool, fmt: FloatFmt) -> Option<u64> {
    let prec_m1 = fmt.prec - 1;
    let sign_bit = u64::from(neg) << (prec_m1 + fmt.exp_bits);
    if num.len == 0 {
        return Some(sign_bit);
    }
    let mut den = BigUint::from_u64(1);
    if dec_exp > 0 {
        num.mul_pow5(dec_exp as usize);
    } else if dec_exp < 0 {
        den.mul_pow5(dec_exp.unsigned_abs() as usize);
    }
    let delta = num.bit_len() as i32 - den.bit_len() as i32;
    let less = if delta >= 0 {
        num.cmp_shifted(&den, delta as usize) == Ordering::Less
    } else {
        den.cmp_shifted(&num, delta.unsigned_abs() as usize) == Ordering::Greater
    };
    let b_exp = delta + dec_exp - i32::from(less);
    let sub_exp = fmt.e_min - prec_m1 as i32;
    if b_exp > fmt.e_max {
        return None;
    }
    if b_exp < sub_exp - 1 {
        return Some(sign_bit);
    }
    let mut shift_exp = (b_exp - prec_m1 as i32).max(sub_exp);
    let s = dec_exp - shift_exp;
    if s > 0 {
        num.shl(s as usize);
    } else if s < 0 {
        den.shl(s.unsigned_abs() as usize);
    }
    let mut quot = 0u64;
    if num.len > 0 && num.bit_len() >= den.bit_len() {
        let mut bit = (num.bit_len() - den.bit_len()).min(prec_m1 as usize);
        loop {
            if num.cmp_shifted(&den, bit) != Ordering::Less {
                num.sub_shifted(&den, bit);
                quot |= 1u64 << bit;
            }
            if bit == 0 {
                break;
            }
            bit -= 1;
        }
    }
    num.shl(1);
    let round_up = match num.cmp_shifted(&den, 0) {
        Ordering::Greater => true,
        Ordering::Equal => (quot & 1) != 0,
        Ordering::Less => false,
    };
    quot += u64::from(round_up);
    if quot == (1u64 << fmt.prec) {
        quot >>= 1;
        shift_exp += 1;
    }
    if quot < (1u64 << prec_m1) {
        return Some(sign_bit | quot);
    }
    let biased = shift_exp + prec_m1 as i32 + fmt.bias;
    if biased >= (1i32 << fmt.exp_bits) - 1 {
        return None;
    }
    Some(sign_bit | ((biased as u64) << prec_m1) | (quot & ((1u64 << prec_m1) - 1)))
}

struct ScannedDec<'a> {
    bytes: &'a [u8],
    neg: bool,
    mantissa: u64,
    exp_adj: i32,
    truncated: bool,
    exp: i32,
}

fn take_sign(bytes: &[u8], i: &mut usize) -> bool {
    if let Some(&b @ (b'+' | b'-')) = bytes.get(*i) {
        *i += 1;
        return b == b'-';
    }
    false
}

fn scan_decimal(s: &str) -> Option<ScannedDec<'_>> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let neg = take_sign(bytes, &mut i);
    let (mut mantissa, mut exp_adj) = (0u64, 0i32);
    let (mut digits, mut in_frac, mut truncated) = (false, false, false);
    while let Some(&b) = bytes.get(i) {
        if b == b'.' && !in_frac {
            in_frac = true;
            i += 1;
            continue;
        }
        if !b.is_ascii_digit() {
            break;
        }
        digits = true;
        let d = b - b'0';
        if mantissa <= U64_DEC_SAFE {
            mantissa = mantissa * 10 + u64::from(d);
            if in_frac {
                exp_adj = exp_adj.saturating_sub(1);
            }
        } else {
            if !in_frac {
                exp_adj = exp_adj.saturating_add(1);
            }
            truncated |= d != 0;
        }
        i += 1;
    }
    if !digits {
        return None;
    }
    let mut exp = 0i32;
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        i += 1;
        let exp_neg = take_sign(bytes, &mut i);
        let (mut raw_exp, mut exp_digits) = (0i32, false);
        while let Some(&b) = bytes.get(i) {
            if !b.is_ascii_digit() {
                break;
            }
            exp_digits = true;
            raw_exp = raw_exp.saturating_mul(10).saturating_add(i32::from(b - b'0')).min(1_000_000_000);
            i += 1;
        }
        if !exp_digits {
            return None;
        }
        exp = if exp_neg { -raw_exp } else { raw_exp };
    }
    if i != bytes.len() {
        return None;
    }
    Some(ScannedDec { bytes, neg, mantissa, exp_adj, truncated, exp })
}

#[cold]
#[inline(never)]
fn parse_decimal_slow(sc: &ScannedDec<'_>, fmt: FloatFmt) -> Option<u64> {
    let sign_bit = u64::from(sc.neg) << (fmt.prec - 1 + fmt.exp_bits);
    let mut num = BigUint::from_u64(0);
    let (mut sig, mut exp_adj, mut sticky) = (0usize, 0i32, false);
    let (mut chunk, mut chunk_mul) = (0u32, 1u32);
    let mut i = usize::from(matches!(sc.bytes.first(), Some(b'+' | b'-')));
    let mut in_frac = false;
    while let Some(&c) = sc.bytes.get(i) {
        if c == b'.' {
            in_frac = true;
            i += 1;
            continue;
        }
        if !c.is_ascii_digit() {
            break;
        }
        let d = c - b'0';
        if sig == 0 && d == 0 {
            if in_frac {
                exp_adj = exp_adj.saturating_sub(1);
            }
        } else if sig < MAX_SIG_DIGITS {
            chunk = chunk * 10 + u32::from(d);
            chunk_mul *= 10;
            if chunk_mul == 1_000_000_000 {
                num.mul_add(chunk_mul, chunk);
                (chunk, chunk_mul) = (0, 1);
            }
            sig += 1;
            if in_frac {
                exp_adj = exp_adj.saturating_sub(1);
            }
        } else {
            if !in_frac {
                exp_adj = exp_adj.saturating_add(1);
            }
            sticky |= d != 0;
        }
        i += 1;
    }
    if chunk_mul > 1 {
        num.mul_add(chunk_mul, chunk);
    }
    if num.len == 0 {
        return Some(sign_bit);
    }
    let mut dec_exp = exp_adj.saturating_add(sc.exp);
    let sci_exp = (sig as i32).saturating_add(dec_exp);
    if sci_exp > 310 {
        return None;
    }
    if sci_exp < -325 {
        return Some(sign_bit);
    }
    if sticky {
        num.mul_add(10, 1);
        dec_exp -= 1;
    }
    round_dec_bigint(num, dec_exp, sc.neg, fmt)
}

/// Parses a finite ASCII decimal floating-point literal into `f64` with exact IEEE-754
/// round-to-nearest ties-to-even semantics, returning `None` on malformed input, `NaN`, or
/// overflow. Kept self-contained so `mermaid.wasm` does not link `core::num::dec2flt` or its
/// 10.4 KiB `POWER_OF_FIVE_128` table.
pub(crate) fn parse_f64(s: &str) -> Option<f64> {
    let sc = scan_decimal(s)?;
    if sc.mantissa == 0 && !sc.truncated {
        return Some(if sc.neg { -0.0 } else { 0.0 });
    }
    let total = sc.exp_adj.saturating_add(sc.exp);
    if !sc.truncated && sc.mantissa < (1u64 << 53) && (-22..=22).contains(&total) {
        let p = POW10_EXACT[total.unsigned_abs() as usize];
        let v = if total >= 0 { sc.mantissa as f64 * p } else { sc.mantissa as f64 / p };
        return Some(if sc.neg { -v } else { v });
    }
    parse_decimal_slow(&sc, F64_FMT).map(f64::from_bits)
}

/// Parses a finite ASCII decimal floating-point literal directly into `f32` with exact IEEE-754
/// round-to-nearest ties-to-even semantics (no `f64` double rounding), returning `None` on
/// malformed input, `NaN`, or overflow.
pub(crate) fn parse_f32(s: &str) -> Option<f32> {
    let sc = scan_decimal(s)?;
    if sc.mantissa == 0 && !sc.truncated {
        return Some(if sc.neg { -0.0 } else { 0.0 });
    }
    let total = sc.exp_adj.saturating_add(sc.exp);
    if !sc.truncated && sc.mantissa < (1u64 << 24) && (-10..=10).contains(&total) {
        let p = POW10_EXACT[total.unsigned_abs() as usize] as f32;
        let v = if total >= 0 { sc.mantissa as f32 * p } else { sc.mantissa as f32 / p };
        return Some(if sc.neg { -v } else { v });
    }
    parse_decimal_slow(&sc, F32_FMT).map(|bits| f32::from_bits(bits as u32))
}

fn exact_pow10_f64(k: i32) -> f64 {
    if (0..=22).contains(&k) {
        return POW10_EXACT[k as usize];
    }
    if (-22..0).contains(&k) {
        return 1.0 / POW10_EXACT[k.unsigned_abs() as usize];
    }
    f64::from_bits(round_dec_bigint(BigUint::from_u64(1), k, false, F64_FMT).unwrap_or(0))
}

/// Returns the largest IEEE-754 `f64` power of ten not exceeding `x` (clamped to `1e-323..=1e308`),
/// avoiding `f64::log10` and `f64::powf` in `mermaid.wasm`.
pub(crate) fn floor_pow10(x: f64) -> f64 {
    if x.is_nan() || x <= 1e-323 {
        return 1e-323;
    }
    if x >= 1e308 {
        return 1e308;
    }
    let bits = x.to_bits();
    let raw_exp = ((bits >> 52) & 0x7ff) as i32;
    let e2 = if raw_exp == 0 {
        -1074 + (63 - (bits & ((1u64 << 52) - 1)).leading_zeros() as i32)
    } else {
        raw_exp - 1023
    };
    let k = ((e2 * 1233) >> 12).clamp(-323, 308);
    let p = exact_pow10_f64(k);
    if p > x && k > -323 {
        return exact_pow10_f64(k - 1);
    }
    if k < 308 {
        let next = exact_pow10_f64(k + 1);
        if next <= x {
            return next;
        }
    }
    p
}

/// Appends `b` as two lowercase hexadecimal ASCII digits without pulling in `core::fmt::LowerHex`.
#[cfg(test)]
pub(crate) fn push_hex_byte(out: &mut String, b: u8) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(char::from(HEX[usize::from(b >> 4)]));
    out.push(char::from(HEX[usize::from(b & 0x0f)]));
}

/// Appends `v` as base-10 ASCII padded to `width` using d3 padding rules (`'0'` zero-pads after a
/// leading `'-'`, `'_'` space-pads on the left, anything else disables padding).
pub(crate) fn push_i64_padded(out: &mut String, v: i64, width: usize, pad: char) {
    let mut buf = [0u8; 20];
    let (mut i, mut n) = (buf.len(), v.unsigned_abs());
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let neg = v < 0;
    let fill = if pad == '0' || pad == '_' { width.saturating_sub((buf.len() - i) + usize::from(neg)) } else { 0 };
    if neg && pad == '0' {
        out.push('-');
    }
    let ch = if pad == '0' { '0' } else { ' ' };
    for _ in 0..fill {
        out.push(ch);
    }
    if neg && pad != '0' {
        out.push('-');
    }
    if let Ok(digits) = std::str::from_utf8(&buf[i..]) {
        out.push_str(digits);
    }
}

/// Appends the exact decimal expansion of a finite IEEE-754 `f64` integer (`abs >= 2^52`).
fn push_f64_int(out: &mut String, abs: f64) {
    const BASE: u64 = 1_000_000_000;
    let bits = abs.to_bits();
    let mantissa = (bits & ((1u64 << 52) - 1)) | (1u64 << 52);
    let mut shift = (((bits >> 52) & 0x7ff) as i32 - 1075) as u32;
    let mut limbs = [0u32; 35];
    limbs[0] = (mantissa % BASE) as u32;
    limbs[1] = (mantissa / BASE) as u32;
    let mut len = if limbs[1] > 0 { 2 } else { 1 };
    while shift > 0 {
        let (step, mut carry) = (shift.min(29), 0u64);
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

/// Appends the exact IEEE-754 value of `v` rounded with ties-to-even to at most `decimals`
/// fractional digits (`0..=9`, clamped to `9`), dropping trailing fractional zeros and any bare
/// decimal point, without pulling in `core::fmt::float` (`flt2dec`). Normalizes `-0.0` (and
/// negative values rounding to zero) to `"0"`.
pub(crate) fn push_trimmed_fixed(out: &mut String, v: f64, decimals: u8) {
    if v.is_nan() {
        out.push_str("NaN");
        return;
    }
    let (neg, abs) = (v.is_sign_negative(), v.abs());
    if abs.is_infinite() || abs >= 4_503_599_627_370_496.0 {
        if neg {
            out.push('-');
        }
        if abs.is_infinite() { out.push_str("inf") } else { push_f64_int(out, abs) }
        return;
    }
    if abs == 0.0 {
        out.push('0');
        return;
    }
    let (prec, bits) = (u32::from(decimals.min(9)), abs.to_bits());
    let raw_exp = ((bits >> 52) & 0x7ff) as i32;
    let frac_bits = bits & ((1u64 << 52) - 1);
    let (mant, exp) = if raw_exp == 0 { (frac_bits, -1074) } else { (frac_bits | (1u64 << 52), raw_exp - 1075) };
    let num = u128::from(mant) * 5u128.pow(prec);
    let e2 = exp + prec as i32;
    let scaled = if e2 >= 0 {
        num << (e2 as u32)
    } else if e2.unsigned_abs() > 74 {
        0
    } else {
        let shift = e2.unsigned_abs();
        let (q, half) = (num >> shift, 1u128 << (shift - 1));
        let rem = num & ((half << 1) - 1);
        q + u128::from(rem > half || (rem == half && (q & 1) != 0))
    };
    let scale10 = 10u128.pow(prec);
    let (whole, mut frac) = ((scaled / scale10) as i64, (scaled % scale10) as i64);
    if neg && (whole > 0 || frac > 0) {
        out.push('-');
    }
    push_i64_padded(out, whole, 0, '-');
    if frac == 0 {
        return;
    }
    let mut width = prec as usize;
    while frac % 10 == 0 {
        frac /= 10;
        width -= 1;
    }
    out.push('.');
    push_i64_padded(out, frac, width, '0');
}

#[cfg(test)]
#[path = "syntax_fast_tests.rs"]
mod syntax_fast_tests;
