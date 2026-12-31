//! Bounded CSS `<style>` stylesheet and inline `style="..."` declaration parser.

use std::borrow::Cow;

use crate::limits::{
    MAX_CSS_DECLARATIONS, MAX_CSS_DECL_TERMS, MAX_CSS_EXPANDED_DECLARATIONS, MAX_CSS_RULES,
    MAX_CSS_STYLE_BYTES, MAX_INLINE_STYLE_BYTES, MAX_INLINE_STYLE_DECLARATIONS,
    MAX_INLINE_STYLE_TERMS, SvgError,
};
use crate::xml::entity::find_bytes;

use super::PropId;
use super::selector::Selector;

const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;

/// Sets bit 7 of each byte lane iff that lane equals `b` (strictly carry-free).
#[inline]
const fn eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ ((b as u64) * SWAR_LO);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

/// Returns the offset of the first byte in `bytes` matching any entry of `needles` (or
/// `bytes.len()` when absent), scanning 8 bytes per word via carry-free `SWAR_LO7`.
#[inline]
fn find_any<const N: usize>(bytes: &[u8], needles: [u8; N]) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(*chunk);
        let mut mask = 0u64;
        for b in needles {
            mask |= eq_byte(w, b);
        }
        if mask != 0 {
            return idx * 8 + (mask.trailing_zeros() >> 3) as usize;
        }
    }
    let base = chunks.len() * 8;
    tail.iter()
        .position(|b| needles.contains(b))
        .map_or(bytes.len(), |off| base + off)
}

/// Advances `i` (immediately after an opening `quote` byte) past the matching unescaped `quote`,
/// or to `bytes.len()` when unterminated.
#[inline]
fn skip_quoted(bytes: &[u8], mut i: usize, quote: u8) -> usize {
    while i < bytes.len() {
        i += find_any(&bytes[i..], [quote, b'\\']);
        if i >= bytes.len() {
            return bytes.len();
        }
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
        } else {
            return i + 1;
        }
    }
    bytes.len()
}

/// A single CSS `property: value [!important]` declaration.
#[derive(Clone, Debug)]
pub(crate) struct Declaration {
    #[cfg(test)]
    pub(crate) property: Box<str>,
    pub(crate) prop: Option<PropId>,
    pub(crate) value: Box<str>,
    pub(crate) important: bool,
}

/// A single CSS rule with one parsed selector and its declarations.
#[derive(Clone, Debug)]
pub(crate) struct StyleRule {
    pub(crate) selector: Selector,
    pub(crate) declarations: Vec<Declaration>,
    pub(crate) source_order: u32,
}

/// Cumulative counters across all `<style>` blocks in one document.
#[derive(Default)]
pub(crate) struct SheetBudget {
    pub(crate) bytes: usize,
    pub(crate) rules: usize,
    pub(crate) decls: usize,
    pub(crate) expanded_decls: usize,
    pub(crate) terms: usize,
}

/// Parses a CSS `<style>` block and appends rules to `out`, enforcing all CSS DoS budgets.
#[cfg_attr(feature = "animated", allow(dead_code))]
pub(crate) fn parse_stylesheet(
    css: &str,
    out: &mut Vec<StyleRule>,
    budget: &mut SheetBudget,
) -> Result<(), SvgError> {
    #[cfg(feature = "animated")]
    {
        parse_stylesheet_inner(css, out, None, budget)
    }
    #[cfg(not(feature = "animated"))]
    {
        parse_stylesheet_inner(css, out, budget)
    }
}

/// Parses a CSS `<style>` block, also capturing `@keyframes` / `@-webkit-keyframes` rules.
#[cfg(feature = "animated")]
pub(crate) fn parse_stylesheet_with_keyframes(
    css: &str,
    out: &mut Vec<StyleRule>,
    keyframes: &mut std::collections::HashMap<Box<str>, crate::anim::css::KeyframesRule>,
    budget: &mut SheetBudget,
) -> Result<(), SvgError> {
    parse_stylesheet_inner(css, out, Some(keyframes), budget)
}

fn parse_stylesheet_inner(
    css: &str,
    out: &mut Vec<StyleRule>,
    #[cfg(feature = "animated")] mut keyframes: Option<
        &mut std::collections::HashMap<Box<str>, crate::anim::css::KeyframesRule>,
    >,
    budget: &mut SheetBudget,
) -> Result<(), SvgError> {
    budget.bytes = budget.bytes.saturating_add(css.len());
    if budget.bytes > MAX_CSS_STYLE_BYTES {
        return Err(SvgError::new(format!(
            "SVG CSS <style> exceeds maximum size of {MAX_CSS_STYLE_BYTES} bytes"
        )));
    }
    let clean_buf = strip_css_comments(css);
    let clean: &str = &clean_buf;
    let bytes = clean.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        i = skip_ws(bytes, i);
        if i >= bytes.len() {
            break;
        }
        // Skip @-rules (`@charset`, `@import`, `@media`, `@keyframes`, etc.) while budgeting them.
        if bytes[i] == b'@' {
            budget.rules = budget.rules.saturating_add(1);
            if budget.rules > MAX_CSS_RULES {
                return Err(SvgError::new(format!(
                    "SVG CSS exceeds maximum rule count of {MAX_CSS_RULES}"
                )));
            }
            let at_start = i;
            i = skip_at_rule(bytes, i);
            #[cfg(feature = "animated")]
            if let Some(ref mut kf) = keyframes {
                crate::anim::css::try_parse_keyframes_at_rule(&clean[at_start..i], kf, budget)?;
            }
            #[cfg(not(feature = "animated"))]
            let _ = at_start;
            continue;
        }
        let sel_start = i;
        i += find_any(&bytes[i..], [b'{', b'}']);
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'}' {
            i += 1;
            continue;
        }
        let sel_list = &clean[sel_start..i];
        i += 1; // skip '{'
        let body_start = i;
        let mut depth = 1usize;
        while i < bytes.len() && depth > 0 {
            i += find_any(&bytes[i..], [b'{', b'}', b'"', b'\'']);
            if i >= bytes.len() {
                break;
            }
            let c = bytes[i];
            match c {
                b'"' | b'\'' => i = skip_quoted(bytes, i + 1, c),
                b'{' => {
                    depth += 1;
                    i += 1;
                }
                _ => {
                    depth -= 1;
                    i += 1;
                }
            }
        }
        let body_end = if depth == 0 { i - 1 } else { i };
        let body = &clean[body_start..body_end];
        if sel_list.trim().is_empty() {
            budget.rules = budget.rules.saturating_add(1);
            if budget.rules > MAX_CSS_RULES {
                return Err(SvgError::new(format!(
                    "SVG CSS exceeds maximum rule count of {MAX_CSS_RULES}"
                )));
            }
        }

        let decls = parse_declarations(body, false, budget)?;
        let decl_len = decls.len();
        let mut pending: Option<Selector> = None;
        for raw_sel in SplitTopLevel::new(sel_list, b',') {
            let Some(sel) = Selector::parse(raw_sel)? else {
                continue;
            };
            budget.rules = budget.rules.saturating_add(1);
            if budget.rules > MAX_CSS_RULES {
                return Err(SvgError::new(format!(
                    "SVG CSS exceeds maximum rule count of {MAX_CSS_RULES}"
                )));
            }
            budget.expanded_decls = budget.expanded_decls.saturating_add(decl_len);
            if budget.expanded_decls > MAX_CSS_EXPANDED_DECLARATIONS {
                return Err(SvgError::new(format!(
                    "SVG CSS exceeds maximum expanded declaration count of {MAX_CSS_EXPANDED_DECLARATIONS}"
                )));
            }
            if decl_len != 0
                && let Some(prev) = pending.replace(sel)
            {
                let order = out.len() as u32;
                out.push(StyleRule {
                    selector: prev,
                    declarations: decls.clone(),
                    source_order: order,
                });
            }
        }
        if let Some(last) = pending {
            let order = out.len() as u32;
            out.push(StyleRule {
                selector: last,
                declarations: decls,
                source_order: order,
            });
        }
    }
    Ok(())
}

/// Validates one inline `style="..."` attribute length against `MAX_INLINE_STYLE_BYTES`.
#[inline]
pub(crate) fn check_inline_style_len(raw: &str) -> Result<(), SvgError> {
    if raw.len() > MAX_INLINE_STYLE_BYTES {
        return Err(SvgError::new(format!(
            "SVG inline style exceeds maximum size of {MAX_INLINE_STYLE_BYTES} bytes"
        )));
    }
    Ok(())
}

/// Validates one inline `style="..."` attribute against per-attribute byte, declaration, and
/// value-term budgets without allocating declarations, returning the emitted declaration count
/// (including unknown properties). Comment-free attributes never touch `comment_buf`.
pub(crate) fn validate_inline_style_budget(
    raw: &str,
    budget: &mut SheetBudget,
    comment_buf: &mut String,
) -> Result<usize, SvgError> {
    check_inline_style_len(raw)?;
    *budget = SheetBudget::default();
    if let Some(first) = find_unquoted_comment(raw.as_bytes()) {
        comment_buf.clear();
        comment_buf.reserve(raw.len());
        strip_css_comments_from(raw, first, comment_buf);
        visit_declarations(comment_buf.as_str(), true, budget, |_, _, _| {})
    } else {
        visit_declarations(raw, true, budget, |_, _, _| {})
    }
}

/// Parses an inline `style="..."` attribute value with strict per-attribute caps.
#[cfg(test)]
pub(crate) fn parse_inline_style(raw: &str) -> Result<Vec<Declaration>, SvgError> {
    check_inline_style_len(raw)?;
    let mut local = SheetBudget::default();
    let clean = strip_css_comments(raw);
    parse_declarations(&clean, true, &mut local)
}

fn parse_declarations(
    body: &str,
    inline: bool,
    budget: &mut SheetBudget,
) -> Result<Vec<Declaration>, SvgError> {
    let mut out = Vec::new();
    visit_declarations(body, inline, budget, |prop, val, important| {
        out.push(Declaration {
            #[cfg(test)]
            property: prop.to_ascii_lowercase().into_boxed_str(),
            prop: PropId::from_name_ascii_case_insensitive(prop),
            value: val.into(),
            important,
        });
    })?;
    Ok(out)
}

/// Visits every valid declaration in a comment-free CSS declaration `body`, enforcing
/// declaration and value-term budgets without heap allocation.
///
/// `prop` keeps its original ASCII casing (after trimming whitespace and one optional leading
/// `*`). Returns the number of emitted declarations passed to `on_decl`.
pub(crate) fn visit_declarations<'a>(
    body: &'a str,
    inline: bool,
    budget: &mut SheetBudget,
    mut on_decl: impl FnMut(&'a str, &'a str, bool),
) -> Result<usize, SvgError> {
    let decl_cap = if inline {
        MAX_INLINE_STYLE_DECLARATIONS
    } else {
        MAX_CSS_DECLARATIONS
    };
    let term_cap = if inline {
        MAX_INLINE_STYLE_TERMS
    } else {
        MAX_CSS_DECL_TERMS
    };
    let mut emitted = 0usize;
    for item in SplitTopLevel::new(body, b';') {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((prop_raw, val_raw)) = trimmed.split_once(':') else {
            continue;
        };
        let prop = prop_raw.trim();
        let prop = prop.strip_prefix('*').unwrap_or(prop);
        let mut val = val_raw.trim();
        if prop.is_empty() || val.is_empty() {
            continue;
        }
        budget.decls = budget.decls.saturating_add(1);
        if budget.decls > decl_cap {
            return Err(SvgError::new(format!(
                "SVG CSS exceeds maximum declaration count of {decl_cap}"
            )));
        }

        let mut important = false;
        if let Some(idx) = val.rfind('!') {
            if val[idx + 1..].trim().eq_ignore_ascii_case("important") {
                important = true;
                val = val[..idx].trim();
            }
        }
        if val.is_empty() {
            continue;
        }
        let terms = count_value_terms(val);
        budget.terms = budget.terms.saturating_add(terms);
        if budget.terms > term_cap {
            return Err(SvgError::new(format!(
                "SVG CSS exceeds maximum value term budget of {term_cap}"
            )));
        }

        on_decl(prop, val, important);
        emitted += 1;
    }
    Ok(emitted)
}

fn count_value_terms(val: &str) -> usize {
    let mut count = 0usize;
    let mut in_tok = false;
    for &b in val.as_bytes() {
        let sep = b.is_ascii_whitespace() || b == b',' || b == b'/';
        if sep {
            in_tok = false;
        } else if !in_tok {
            in_tok = true;
            count += 1;
        }
    }
    count.max(1)
}

/// Returns the byte offset of the first unquoted `/*` in `bytes`, or `None` when absent.
fn find_unquoted_comment(bytes: &[u8]) -> Option<usize> {
    let first = find_bytes(bytes, b"/*")?;
    let quote_pos = find_any(&bytes[..first], [b'"', b'\'']);
    if quote_pos == first {
        return Some(first);
    }
    let mut i = skip_quoted(bytes, quote_pos + 1, bytes[quote_pos]);
    while i < bytes.len() {
        i += find_any(&bytes[i..], [b'/', b'"', b'\'']);
        if i >= bytes.len() {
            return None;
        }
        let c = bytes[i];
        if c == b'/' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                return Some(i);
            }
            i += 1;
        } else {
            i = skip_quoted(bytes, i + 1, c);
        }
    }
    None
}

/// Appends `css` with unquoted `/* ... */` comments replaced by single ASCII spaces into `out`,
/// starting from a known unquoted `/*` at `comment`.
fn strip_css_comments_from(css: &str, mut comment: usize, out: &mut String) {
    let bytes = css.as_bytes();
    let mut last = 0usize;
    loop {
        out.push_str(&css[last..comment]);
        out.push(' ');
        last = find_bytes(&bytes[comment + 2..], b"*/")
            .map_or(bytes.len(), |rel| comment + 4 + rel);
        let Some(rel) = find_unquoted_comment(&bytes[last..]) else {
            out.push_str(&css[last..]);
            return;
        };
        comment = last + rel;
    }
}

/// Returns `css` with unquoted `/* ... */` comments replaced by single ASCII spaces, borrowing
/// `css` without allocating when no unquoted `/*` is present.
fn strip_css_comments(css: &str) -> Cow<'_, str> {
    let Some(first) = find_unquoted_comment(css.as_bytes()) else {
        return Cow::Borrowed(css);
    };
    let mut out = String::with_capacity(css.len());
    strip_css_comments_from(css, first, &mut out);
    Cow::Owned(out)
}

/// Writes `css` with unquoted `/* ... */` comments replaced by single ASCII spaces into `out`,
/// preserving quoted UTF-8 text and reusing `out`'s allocation.
pub(crate) fn strip_css_comments_into(css: &str, out: &mut String) {
    out.clear();
    let Some(first) = find_unquoted_comment(css.as_bytes()) else {
        out.push_str(css);
        return;
    };
    out.reserve(css.len());
    strip_css_comments_from(css, first, out);
}

fn skip_at_rule(bytes: &[u8], mut i: usize) -> usize {
    let start = i;
    let mut depth = 0usize;
    while i < bytes.len() {
        i += find_any(&bytes[i..], [b'@', b';', b'{', b'}', b'"', b'\'']);
        if i >= bytes.len() {
            break;
        }
        let c = bytes[i];
        if depth == 0 && c == b'@' && i > start {
            break;
        }
        i += 1;
        match c {
            b'"' | b'\'' => i = skip_quoted(bytes, i, c),
            b';' if depth == 0 => break,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
    }
    i
}

struct SplitTopLevel<'a> {
    s: &'a str,
    delim: u8,
    pos: usize,
    done: bool,
}

impl<'a> SplitTopLevel<'a> {
    #[inline]
    fn new(s: &'a str, delim: u8) -> Self {
        Self {
            s,
            delim,
            pos: 0,
            done: false,
        }
    }
}

impl<'a> Iterator for SplitTopLevel<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        if self.done {
            return None;
        }
        let bytes = self.s.as_bytes();
        let start = self.pos;
        let mut i = start;
        let mut paren = 0usize;
        let mut bracket = 0usize;
        while i < bytes.len() {
            i += find_any(
                &bytes[i..],
                [self.delim, b'"', b'\'', b'(', b')', b'[', b']'],
            );
            if i >= bytes.len() {
                break;
            }
            let c = bytes[i];
            match c {
                b'"' | b'\'' => {
                    i = skip_quoted(bytes, i + 1, c);
                    continue;
                }
                b'(' => paren += 1,
                b')' => paren = paren.saturating_sub(1),
                b'[' => bracket += 1,
                b']' => bracket = bracket.saturating_sub(1),
                c if c == self.delim && paren == 0 && bracket == 0 => {
                    self.pos = i + 1;
                    return Some(&self.s[start..i]);
                }
                _ => {}
            }
            i += 1;
        }
        self.done = true;
        Some(&self.s[start..])
    }
}

#[inline]
fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

#[cfg(test)]
#[path = "parse_fast_tests.rs"]
mod fast_tests;
