//! Zero-panic recursive-descent ICU MessageFormat validator and evaluator.
//!
//! Supports:
//! - Simple `{name}` placeholders and Rune's `{{name}}` placeholders
//! - `{count, plural, [offset:N] =0 {...} one {...} other {...}}`
//! - `{rank, selectordinal, [offset:N] =1 {...} one {...} two {...} few {...} other {...}}`
//! - `{gender, select, female {...} male {...} other {...}}`
//! - Full arbitrary nesting (bounded to 32 levels so malformed input cannot overflow the stack)
//! - Exact `=N` matching evaluated before `offset:N` subtraction
//! - Locale-formatted `#` substitution inherited across nested `select` blocks
//! - ICU `DOUBLE_OPTIONAL` apostrophe quoting (`''` -> `'`, `'{...}'` / `'#'` literals)

#![forbid(unsafe_code)]

use std::collections::HashSet;

#[cfg(feature = "runtime")]
mod decimal_offset;

#[cfg(feature = "runtime")]
use crate::Decimal;
#[cfg(feature = "runtime")]
use decimal_offset::subtract_decimal_offset;
#[cfg(feature = "runtime")]
use crate::format::{Formats, PluralCategory};

/// Maximum nesting depth for ICU `{...}` blocks.
pub(crate) const MAX_DEPTH: usize = 32;

/// A typed argument passed to [`crate::I18n::format_args`] or [`crate::LocaleFormats::format_icu`].
#[cfg(feature = "runtime")]
#[derive(Clone, Copy, Debug)]
pub enum Arg<'a> {
    /// Plain string value for `{name}` / `{{name}}`.
    Text(&'a str),
    /// Signed integer formatted with the locale's digits and grouping, also usable in `plural` and
    /// `selectordinal`.
    Int(i64),
    /// Unsigned count for `plural` and `selectordinal` (also formatted with locale grouping).
    Plural(u64),
    /// Signed count for `plural` and `selectordinal` (also formatted with locale grouping).
    PluralSigned(i64),
    /// Branch selector key for `select` (e.g. `"female"`, `"male"`, `"image"`).
    Select(&'a str),
    /// Exact-scale [`Decimal`] for `plural` (preserving CLDR `v`/`w`/`f`/`t` operands) and
    /// locale-aware decimal formatting.
    Decimal(&'a Decimal),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    Plural,
    SelectOrdinal,
    Select,
}

impl BlockKind {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "plural" => Some(Self::Plural),
            "selectordinal" => Some(Self::SelectOrdinal),
            "select" => Some(Self::Select),
            _ => None,
        }
    }

    const fn is_plural_like(self) -> bool {
        matches!(self, Self::Plural | Self::SelectOrdinal)
    }
}

/// Validates an ICU MessageFormat pattern at build time (`codegen::Options::with_icu(true)`) or
/// runtime. Accepts plain strings, Rune `{{name}}` placeholders, simple `{name}` placeholders,
/// and nested `plural`, `selectordinal`, and `select` blocks.
pub fn validate_icu(template: &str) -> Result<(), String> {
    validate_inner(template, false, 0)
}

fn validate_inner(src: &str, in_plural: bool, depth: usize) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!("ICU nesting depth exceeds {MAX_DEPTH}"));
    }
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' => {
                i = skip_apostrophe(src, i, in_plural);
            }
            b'}' => {
                return Err(format!("unmatched '}}' at byte {i}"));
            }
            b'{' => {
                if let Some((_, next)) = parse_double_brace(src, i) {
                    i = next;
                    continue;
                }
                i = validate_brace_block(src, i, in_plural, depth)?;
            }
            _ => {
                i = next_plain_byte(bytes, i + 1);
            }
        }
    }
    Ok(())
}

fn validate_brace_block(
    src: &str,
    open: usize,
    in_plural: bool,
    depth: usize,
) -> Result<usize, String> {
    let bytes = src.as_bytes();
    let mut pos = skip_ws(bytes, open + 1);
    let arg_start = pos;
    while pos < bytes.len()
        && !bytes[pos].is_ascii_whitespace()
        && !matches!(bytes[pos], b',' | b'{' | b'}')
    {
        pos += 1;
    }
    if pos == arg_start {
        return Err(format!("empty placeholder at byte {open}"));
    }
    pos = skip_ws(bytes, pos);
    if pos >= bytes.len() {
        return Err(format!("unclosed '{{' at byte {open}"));
    }
    if bytes[pos] == b'}' {
        return Ok(pos + 1);
    }
    if bytes[pos] != b',' {
        return Err(format!("expected ',' or '}}' at byte {pos}"));
    }
    pos = skip_ws(bytes, pos + 1);
    let kind_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_alphabetic() {
        pos += 1;
    }
    let kind_str = &src[kind_start..pos];
    let Some(kind) = BlockKind::parse(kind_str) else {
        return Err(format!("unsupported ICU format type '{kind_str}' at byte {kind_start}"));
    };
    pos = skip_ws(bytes, pos);
    if bytes.get(pos) != Some(&b',') {
        return Err(format!("expected ',' after '{kind_str}' at byte {pos}"));
    }
    pos = skip_ws(bytes, pos + 1);

    if kind.is_plural_like() && src[pos..].starts_with("offset:") {
        pos += "offset:".len();
        let num_start = pos;
        while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() && bytes[pos] != b'{' {
            pos += 1;
        }
        let num_str = &src[num_start..pos];
        if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("invalid plural offset '{num_str}' at byte {num_start}"));
        }
        if num_str.parse::<u64>().is_err() {
            return Err(format!("plural offset out of range '{num_str}' at byte {num_start}"));
        }
        pos = skip_ws(bytes, pos);
    }

    let child_in_plural = if kind.is_plural_like() { true } else { in_plural };
    let mut seen: HashSet<&str> = HashSet::new();
    let mut has_other = false;

    loop {
        pos = skip_ws(bytes, pos);
        if pos >= bytes.len() {
            return Err(format!("unclosed '{kind_str}' block starting at byte {open}"));
        }
        if bytes[pos] == b'}' {
            if !has_other {
                return Err(format!("missing required 'other' branch in '{kind_str}' at byte {open}"));
            }
            return Ok(pos + 1);
        }
        let sel_start = pos;
        while pos < bytes.len()
            && !bytes[pos].is_ascii_whitespace()
            && !matches!(bytes[pos], b'{' | b'}' | b',')
        {
            pos += 1;
        }
        let selector = &src[sel_start..pos];
        if selector.is_empty() {
            return Err(format!("expected branch selector at byte {pos}"));
        }
        if kind.is_plural_like() {
            validate_plural_selector(selector, sel_start)?;
        } else if selector.starts_with("offset:") {
            return Err(format!("'offset:' is not valid in 'select' at byte {sel_start}"));
        }
        if !seen.insert(selector) {
            return Err(format!("duplicate selector '{selector}' at byte {sel_start}"));
        }
        if selector == "other" {
            has_other = true;
        }
        pos = skip_ws(bytes, pos);
        if bytes.get(pos) != Some(&b'{') {
            return Err(format!("expected '{{' after selector '{selector}' at byte {pos}"));
        }
        let Some(close) = find_matching_branch_brace(src, pos, child_in_plural) else {
            return Err(format!("unclosed branch for selector '{selector}' at byte {pos}"));
        };
        validate_inner(&src[pos + 1..close], child_in_plural, depth + 1)?;
        pos = close + 1;
    }
}

fn validate_plural_selector(selector: &str, at: usize) -> Result<(), String> {
    if let Some(num) = selector.strip_prefix('=') {
        if num.parse::<i64>().is_err() && num.parse::<u64>().is_err() {
            return Err(format!("invalid exact plural selector '{selector}' at byte {at}"));
        }
        return Ok(());
    }
    if matches!(selector, "zero" | "one" | "two" | "few" | "many" | "other") {
        Ok(())
    } else {
        Err(format!("invalid plural category '{selector}' at byte {at}"))
    }
}

/// Evaluates an ICU MessageFormat pattern (with Rune `{{name}}` compatibility) against `args`
/// using `formats`. Never panics on malformed patterns, missing arguments, or extreme values.
#[cfg(feature = "runtime")]
pub(crate) fn render(template: &str, formats: &Formats, args: &[(&str, Arg<'_>)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    eval_into(template, formats, args, None, 0, &mut out);
    out
}

#[cfg(feature = "runtime")]
fn eval_into(
    src: &str,
    formats: &Formats,
    args: &[(&str, Arg<'_>)],
    plural_hash: Option<&str>,
    depth: usize,
    out: &mut String,
) {
    if depth > MAX_DEPTH {
        out.push_str(src);
        return;
    }
    let in_plural = plural_hash.is_some();
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' => {
                i = emit_apostrophe(src, i, in_plural, out);
            }
            b'#' if in_plural => {
                if let Some(hash_str) = plural_hash {
                    out.push_str(hash_str);
                }
                i += 1;
            }
            b'{' => {
                if let Some((name, next)) = parse_double_brace(src, i) {
                    emit_simple_arg(name, formats, args, out);
                    i = next;
                    continue;
                }
                if let Some(next) = eval_brace_block(src, i, formats, args, plural_hash, depth, out) {
                    i = next;
                } else {
                    out.push('{');
                    i += 1;
                }
            }
            _ => {
                let start = i;
                i += 1;
                while i < bytes.len()
                    && !matches!(bytes[i], b'\'' | b'{')
                    && !(in_plural && bytes[i] == b'#')
                {
                    i += 1;
                }
                out.push_str(&src[start..i]);
            }
        }
    }
}

#[cfg(feature = "runtime")]
fn eval_brace_block(
    src: &str,
    open: usize,
    formats: &Formats,
    args: &[(&str, Arg<'_>)],
    plural_hash: Option<&str>,
    depth: usize,
    out: &mut String,
) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut pos = skip_ws(bytes, open + 1);
    let arg_start = pos;
    while pos < bytes.len()
        && !bytes[pos].is_ascii_whitespace()
        && !matches!(bytes[pos], b',' | b'{' | b'}')
    {
        pos += 1;
    }
    if pos == arg_start {
        return None;
    }
    let arg_name = &src[arg_start..pos];
    pos = skip_ws(bytes, pos);
    if bytes.get(pos) == Some(&b'}') {
        emit_simple_arg(arg_name, formats, args, out);
        return Some(pos + 1);
    }
    if bytes.get(pos) != Some(&b',') {
        return None;
    }
    pos = skip_ws(bytes, pos + 1);
    let kind_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_alphabetic() {
        pos += 1;
    }
    let kind = BlockKind::parse(&src[kind_start..pos])?;
    pos = skip_ws(bytes, pos);
    if bytes.get(pos) != Some(&b',') {
        return None;
    }
    pos = skip_ws(bytes, pos + 1);

    let mut offset: u64 = 0;
    if kind.is_plural_like() && src[pos..].starts_with("offset:") {
        pos += "offset:".len();
        let num_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        offset = src[num_start..pos].parse::<u64>().ok()?;
        pos = skip_ws(bytes, pos);
    }

    let child_in_plural = if kind.is_plural_like() {
        true
    } else {
        plural_hash.is_some()
    };

    let arg = find_arg(args, arg_name);
    let mut key_buf = StackBuf([0; 40], 0);
    let key_owned: String;
    let (select_key, plural_plan) = match kind {
        BlockKind::Select => {
            let key = match arg {
                Some(Arg::Select(s) | Arg::Text(s)) => Some(s),
                Some(Arg::Int(n) | Arg::PluralSigned(n)) => Some(write_key(&mut key_buf, n)),
                Some(Arg::Plural(n)) => Some(write_key(&mut key_buf, n)),
                Some(Arg::Decimal(d)) => { key_owned = d.to_string(); Some(key_owned.as_str()) }
                None => None,
            };
            (key, None)
        }
        BlockKind::Plural | BlockKind::SelectOrdinal => (
            None,
            Some(resolve_plural(arg, offset, kind == BlockKind::SelectOrdinal, formats)),
        ),
    };

    // Scan to `}` before emitting so malformed trailing branches still return `None`.
    let (mut exact_body, mut cat_body, mut other_body) = (None, None, None);
    let end_pos = loop {
        pos = skip_ws(bytes, pos);
        if pos >= bytes.len() { return None; }
        if bytes[pos] == b'}' { break pos + 1; }
        let sel_start = pos;
        while pos < bytes.len()
            && !bytes[pos].is_ascii_whitespace()
            && !matches!(bytes[pos], b'{' | b'}' | b',')
        {
            pos += 1;
        }
        let selector = &src[sel_start..pos];
        if selector.is_empty() { return None; }
        pos = skip_ws(bytes, pos);
        if bytes.get(pos) != Some(&b'{') { return None; }
        let close = find_matching_branch_brace(src, pos, child_in_plural)?;
        let body = &src[pos + 1..close];
        if let Some((exact, category, _)) = &plural_plan {
            if exact_body.is_none() && matches_exact(*exact, selector) { exact_body = Some(body); }
            if cat_body.is_none() && selector == category.suffix() { cat_body = Some(body); }
        } else if exact_body.is_none() && select_key == Some(selector) {
            exact_body = Some(body);
        }
        if other_body.is_none() && selector == "other" { other_body = Some(body); }
        pos = close + 1;
    };

    if let Some(body) = exact_body.or(cat_body).or(other_body) {
        let hash_owned: String;
        let next_hash = match plural_plan {
            Some((_, _, hash_val)) => Some(if body.as_bytes().contains(&b'#') {
                match hash_val {
                    PluralHash::Str(s) => s,
                    PluralHash::Int(eff) => { hash_owned = format_i128(formats, eff); hash_owned.as_str() }
                    PluralHash::Decimal(d) => { hash_owned = formats.format_decimal(d); hash_owned.as_str() }
                    PluralHash::Adjusted(d) => { hash_owned = formats.format_decimal(&d); hash_owned.as_str() }
                }
            } else {
                // Keep `Some` so `in_plural` quoting stays active; `body` has no `#` byte.
                ""
            }),
            // Preserve enclosing `plural_hash` so `#` inside nested `select` still works.
            None => plural_hash,
        };
        eval_into(body, formats, args, next_hash, depth + 1, out);
    }

    Some(end_pos)
}

/// 40-byte stack buffer (fits `i128::MIN` / `u128::MAX`) for integer `select` keys.
#[cfg(feature = "runtime")]
struct StackBuf([u8; 40], usize);

#[cfg(feature = "runtime")]
impl core::fmt::Write for StackBuf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let end = self.1.checked_add(s.len()).filter(|&e| e <= self.0.len()).ok_or(core::fmt::Error)?;
        self.0[self.1..end].copy_from_slice(s.as_bytes());
        self.1 = end;
        Ok(())
    }
}

#[cfg(feature = "runtime")]
fn write_key(buf: &mut StackBuf, value: impl core::fmt::Display) -> &str {
    buf.1 = 0;
    core::fmt::Write::write_fmt(buf, format_args!("{value}")).ok();
    core::str::from_utf8(&buf.0[..buf.1]).unwrap_or("")
}

#[cfg(feature = "runtime")]
#[derive(Clone, Copy)]
enum ExactTarget { None, U64(u64), I64(i64) }

#[cfg(feature = "runtime")]
fn matches_exact(target: ExactTarget, sel: &str) -> bool {
    let Some(num) = sel.strip_prefix('=') else { return false };
    match target {
        ExactTarget::None => false,
        ExactTarget::U64(n) => {
            num.parse::<u64>().ok().or_else(|| (num.parse::<i64>() == Ok(0)).then_some(0)) == Some(n)
        }
        ExactTarget::I64(n) => num.parse::<i64>().ok() == Some(n),
    }
}

#[cfg(feature = "runtime")]
enum PluralHash<'a> { Int(i128), Decimal(&'a Decimal), Adjusted(Decimal), Str(&'a str) }

#[cfg(feature = "runtime")]
fn resolve_plural<'a>(
    arg: Option<Arg<'a>>,
    offset: u64,
    is_ordinal: bool,
    formats: &Formats,
) -> (ExactTarget, PluralCategory, PluralHash<'a>) {
    let int_plan = |exact, eff: i128| {
        let abs = reduce_u128_for_plural(eff.unsigned_abs());
        let cat = if is_ordinal { formats.ordinal(abs) } else { formats.plural(abs) };
        (exact, cat, PluralHash::Int(eff))
    };
    match arg {
        Some(Arg::Plural(n)) => int_plan(ExactTarget::U64(n), i128::from(n) - i128::from(offset)),
        Some(Arg::Int(n) | Arg::PluralSigned(n)) => {
            int_plan(ExactTarget::I64(n), i128::from(n) - i128::from(offset))
        }
        Some(Arg::Decimal(d)) => {
            let text = d.to_string();
            let exact = split_integral_decimal(&text)
                .and_then(|(neg, sig)| sig.parse::<u64>().ok().map(|m| (neg, m)))
                .map_or(ExactTarget::None, |(neg, m)| {
                    if !neg {
                        ExactTarget::U64(m)
                    } else if m > 0 && m <= i64::MIN.unsigned_abs() {
                        ExactTarget::I64((m as i64).wrapping_neg())
                    } else {
                        ExactTarget::None
                    }
                });
            let ord = |s: &str| {
                reduce_integral_decimal_for_ordinal(s)
                    .map_or(PluralCategory::Other, |n| formats.ordinal(n))
            };
            if offset == 0 {
                let cat = if is_ordinal { ord(&text) } else { formats.plural_decimal(d) };
                (exact, cat, PluralHash::Decimal(d))
            } else if let Some(adj) = subtract_decimal_offset(&text, offset) {
                let cat = if is_ordinal { ord(&adj.to_string()) } else { formats.plural_decimal(&adj) };
                (exact, cat, PluralHash::Adjusted(adj))
            } else {
                let cat = if is_ordinal { PluralCategory::Other } else { formats.plural_decimal(d) };
                (exact, cat, PluralHash::Decimal(d))
            }
        }
        Some(Arg::Text(s) | Arg::Select(s)) => (ExactTarget::None, PluralCategory::Other, PluralHash::Str(s)),
        None => (ExactTarget::None, PluralCategory::Other, PluralHash::Str("")),
    }
}

#[cfg(feature = "runtime")]
fn reduce_u128_for_plural(abs: u128) -> u64 {
    if abs <= u128::from(u64::MAX) {
        abs as u64
    } else {
        // Preserve non-zero, > 1000, and exact modulo up to 1_000_000 (largest CLDR modulus).
        (1_000_000 + (abs % 1_000_000)) as u64
    }
}

#[cfg(feature = "runtime")]
fn split_integral_decimal(s: &str) -> Option<(bool, &str)> {
    let trimmed = s.trim();
    let (neg, rest) = if let Some(r) = trimmed.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix('+') {
        (false, r)
    } else {
        (false, trimmed)
    };
    let (int_part, frac_part) = match rest.split_once('.') {
        Some((int_part, frac_part)) if !frac_part.is_empty() => (int_part, frac_part),
        Some(_) => return None,
        None => (rest, ""),
    };
    if int_part.is_empty()
        || !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b == b'0')
    {
        return None;
    }
    let sig = int_part.trim_start_matches('0');
    if sig.is_empty() { Some((false, "0")) } else { Some((neg, sig)) }
}

#[cfg(feature = "runtime")]
fn reduce_integral_decimal_for_ordinal(s: &str) -> Option<u64> {
    let (_, sig) = split_integral_decimal(s)?;
    if sig.len() <= 19 {
        sig.parse::<u64>().ok()
    } else {
        // Preserve non-zero, > 1000, and exact modulo up to 1_000_000 (largest CLDR modulus).
        let tail = sig[sig.len() - 6..].parse::<u64>().ok()?;
        Some(1_000_000 + tail)
    }
}

#[cfg(feature = "runtime")]
fn format_i128(formats: &Formats, value: i128) -> String {
    if let Ok(n) = i64::try_from(value) {
        formats.integer(n)
    } else if let Ok(n) = u64::try_from(value) {
        formats.format_decimal(&Decimal::from(n))
    } else {
        let text = value.to_string();
        text.parse::<Decimal>()
            .map_or(text, |d| formats.format_decimal(&d))
    }
}

#[cfg(feature = "runtime")]
fn find_arg<'a>(args: &[(&str, Arg<'a>)], name: &str) -> Option<Arg<'a>> {
    args.iter().find(|(k, _)| *k == name).map(|(_, v)| *v)
}

#[cfg(feature = "runtime")]
fn emit_simple_arg(name: &str, formats: &Formats, args: &[(&str, Arg<'_>)], out: &mut String) {
    match find_arg(args, name) {
        Some(Arg::Text(s) | Arg::Select(s)) => out.push_str(s),
        Some(Arg::Int(n) | Arg::PluralSigned(n)) => out.push_str(&formats.integer(n)),
        Some(Arg::Plural(n)) => out.push_str(&formats.format_decimal(&Decimal::from(n))),
        Some(Arg::Decimal(d)) => out.push_str(&formats.format_decimal(d)),
        None => {}
    }
}

/// Checks if `&src[open..]` is a Rune `{{name}}` placeholder (whitespace-trimmed identifier with no
/// nested braces or commas).
fn parse_double_brace(src: &str, open: usize) -> Option<(&str, usize)> {
    let rest = src.get(open..)?;
    if !rest.starts_with("{{") {
        return None;
    }
    let inner_start = open + 2;
    let rel_close = src[inner_start..].find('}')?;
    let close = inner_start + rel_close;
    if !src[close..].starts_with("}}") {
        return None;
    }
    let inner = &src[inner_start..close];
    if inner.contains('{') || inner.contains(',') {
        return None;
    }
    let name = inner.trim();
    (!name.is_empty()).then_some((name, close + 2))
}

fn is_syntax_char(byte: u8, in_plural: bool) -> bool {
    matches!(byte, b'{' | b'}') || (in_plural && byte == b'#')
}

/// Advances past an ICU `DOUBLE_OPTIONAL` apostrophe sequence starting at `i` (without emitting).
fn skip_apostrophe(src: &str, i: usize, in_plural: bool) -> usize {
    let bytes = src.as_bytes();
    match bytes.get(i + 1).copied() {
        Some(b'\'') => i + 2,
        Some(next) if is_syntax_char(next, in_plural) => {
            let mut j = i + 1;
            while j < bytes.len() {
                if bytes[j] == b'\'' {
                    if bytes.get(j + 1) == Some(&b'\'') {
                        j += 2;
                    } else {
                        return j + 1;
                    }
                } else {
                    j += 1;
                }
            }
            bytes.len()
        }
        _ => i + 1,
    }
}

/// Emits an ICU `DOUBLE_OPTIONAL` apostrophe sequence starting at `i` into `out` and returns the
/// next byte index.
#[cfg(feature = "runtime")]
fn emit_apostrophe(src: &str, i: usize, in_plural: bool, out: &mut String) -> usize {
    let bytes = src.as_bytes();
    match bytes.get(i + 1).copied() {
        Some(b'\'') => {
            out.push('\'');
            i + 2
        }
        Some(next) if is_syntax_char(next, in_plural) => {
            let mut j = i + 1;
            let mut seg_start = j;
            while j < bytes.len() {
                if bytes[j] == b'\'' {
                    out.push_str(&src[seg_start..j]);
                    if bytes.get(j + 1) == Some(&b'\'') {
                        out.push('\'');
                        j += 2;
                        seg_start = j;
                    } else {
                        return j + 1;
                    }
                } else {
                    j += 1;
                }
            }
            out.push_str(&src[seg_start..bytes.len()]);
            bytes.len()
        }
        _ => {
            out.push('\'');
            i + 1
        }
    }
}

#[derive(Clone, Copy)]
enum BraceKind {
    BranchBody { in_plural: bool },
    Arg { child_in_plural: Option<bool> },
}

fn parse_block_header(src: &str, open_brace: usize) -> Option<(BlockKind, usize)> {
    let bytes = src.as_bytes();
    if bytes.get(open_brace) != Some(&b'{') || bytes.get(open_brace + 1) == Some(&b'{') {
        return None;
    }
    let mut pos = skip_ws(bytes, open_brace + 1);
    let arg_start = pos;
    while pos < bytes.len()
        && !bytes[pos].is_ascii_whitespace()
        && !matches!(bytes[pos], b',' | b'{' | b'}')
    {
        pos += 1;
    }
    if pos == arg_start {
        return None;
    }
    pos = skip_ws(bytes, pos);
    if bytes.get(pos) != Some(&b',') {
        return None;
    }
    pos = skip_ws(bytes, pos + 1);
    let kind_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_alphabetic() {
        pos += 1;
    }
    let kind = BlockKind::parse(&src[kind_start..pos])?;
    pos = skip_ws(bytes, pos);
    (bytes.get(pos) == Some(&b',')).then_some((kind, pos + 1))
}

/// Finds the `}` matching an ICU block `{` at `open_brace`.
#[cfg(any(feature = "codegen", test))]
pub(crate) fn find_matching_brace(src: &str, open_brace: usize, in_plural: bool) -> Option<usize> {
    let (start, child_in_plural) = match parse_block_header(src, open_brace) {
        Some((kind, body_start)) => (body_start, Some(kind.is_plural_like() || in_plural)),
        None => (open_brace.checked_add(1)?, None),
    };
    find_matching_brace_from(src, open_brace, start, BraceKind::Arg { child_in_plural })
}

/// Finds the `}` matching a branch-body `{` at `open`.
pub(crate) fn find_matching_branch_brace(src: &str, open: usize, in_plural: bool) -> Option<usize> {
    let start = open.checked_add(1)?;
    find_matching_brace_from(src, open, start, BraceKind::BranchBody { in_plural })
}

fn find_matching_brace_from(
    src: &str,
    open_brace: usize,
    start: usize,
    initial: BraceKind,
) -> Option<usize> {
    let bytes = src.as_bytes();
    if bytes.get(open_brace) != Some(&b'{') {
        return None;
    }
    let mut stack = vec![initial];
    let mut i = start;
    while i < bytes.len() {
        match (bytes[i], *stack.last()?) {
            (b'\'', BraceKind::BranchBody { in_plural }) => i = skip_apostrophe(src, i, in_plural),
            (b'{', BraceKind::BranchBody { in_plural }) => {
                if let Some((_, next)) = parse_double_brace(src, i) {
                    i = next;
                } else if let Some((kind, body_start)) = parse_block_header(src, i) {
                    let child = Some(kind.is_plural_like() || in_plural);
                    stack.push(BraceKind::Arg { child_in_plural: child });
                    i = body_start;
                } else {
                    stack.push(BraceKind::Arg { child_in_plural: None });
                    i += 1;
                }
            }
            (b'{', BraceKind::Arg { child_in_plural }) => {
                stack.push(match child_in_plural {
                    Some(in_plural) => BraceKind::BranchBody { in_plural },
                    None => BraceKind::Arg { child_in_plural: None },
                });
                i += 1;
            }
            (b'}', _) => {
                stack.pop();
                if stack.is_empty() {
                    return Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn next_plain_byte(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && !matches!(bytes[i], b'\'' | b'{' | b'}') {
        i += 1;
    }
    i
}

#[cfg(all(test, feature = "runtime"))]
#[path = "icu_tests.rs"]
mod tests;