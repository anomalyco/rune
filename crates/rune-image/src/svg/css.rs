//! Linear-time CSS pre-parse budget scanner for SVG `<style>` blocks and inline `style="..."`
//! attributes.
//!
//! Guards `simplecss 0.2.2` before `usvg::Tree::from_xmltree` runs:
//! - Bounds stylesheet and inline-style bytes, rules, declarations, comma-selector cloning, and
//!   value terms (`stroke-dasharray: 1 1 1 ...`).
//! - Bounds cumulative byte-offset scans (`sum(offset)`) to cap `simplecss::Stream::gen_text_pos`,
//!   which rescans from offset 0 on every declaration terminator, unitless number, numeric-leading
//!   hex color, and malformed token (`O(n^2)`).
//! - Bounds selector components and whitespace descendant combinators to block unmemoized
//!   exponential backtracking in `simplecss::Selector::matches_impl`.
//! - Extracts resource-referencing `url(#id)`, CSS filter function, and `inherit` declarations
//!   with sound rightmost simple-selector hints so the XML resource DAG checker sees CSS-assigned
//!   and inline-style `mask`, `clip-path`, `filter`, `fill`, `stroke`, and `marker*` edges.

use std::borrow::Cow;

use crate::ImageError;

/// Maximum combined byte length across all CSS `<style>` elements in one SVG: 64 KiB.
pub(super) const MAX_CSS_STYLE_BYTES: usize = 64 << 10;
/// Maximum total CSS rules (counting each comma-separated selector) across `<style>` elements.
pub(super) const MAX_CSS_RULES: usize = 1_024;
/// Maximum total source declarations parsed across all `<style>` elements.
pub(super) const MAX_CSS_DECLARATIONS: usize = 2_048;
/// Maximum total cloned declarations (`selectors * declarations`) across all `<style>` rules.
pub(super) const MAX_CSS_EXPANDED_DECLARATIONS: usize = 8_192;
/// Maximum total value terms across all `<style>` declarations.
pub(super) const MAX_CSS_DECL_TERMS: usize = 4_096;
/// Maximum byte length of a single inline `style="..."` attribute: 4 KiB.
pub(super) const MAX_INLINE_STYLE_BYTES: usize = 4 << 10;
/// Maximum declarations in a single inline `style="..."` attribute.
pub(super) const MAX_INLINE_STYLE_DECLARATIONS: usize = 128;
/// Maximum value terms in a single inline `style="..."` attribute.
pub(super) const MAX_INLINE_STYLE_TERMS: usize = 256;
/// Maximum combined byte length across all source inline `style="..."` attributes: 512 KiB.
pub(super) const MAX_TOTAL_INLINE_STYLE_BYTES: usize = 512 << 10;
/// Maximum combined declarations across all source inline `style="..."` attributes.
pub(super) const MAX_TOTAL_INLINE_STYLE_DECLARATIONS: usize = 16_384;
/// Maximum cumulative byte-offset scan cost (`sum(offset)`) across `<style>` blocks and expanded
/// inline `style="..."` attributes, capping `simplecss::Stream::gen_text_pos`.
pub(super) const MAX_CSS_SCAN_BYTES: usize = 16_000_000;
/// Maximum compound selector components in a single CSS selector.
pub(super) const MAX_CSS_SELECTOR_COMPONENTS: usize = 32;
/// Maximum whitespace descendant combinators in a single CSS selector.
pub(super) const MAX_CSS_DESCENDANT_COMBINATORS: usize = 8;

/// SVG property that can reference a resource subtree or override an inherited one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RefProp {
    Mask,
    ClipPath,
    Filter,
    Fill,
    Stroke,
    MarkerStart,
    MarkerMid,
    MarkerEnd,
}

#[derive(Clone, Debug)]
pub(super) enum PropTarget {
    Url(String),
    FilterFunc,
    Inherit,
    Concrete,
}

#[derive(Clone, Debug)]
pub(super) struct PropRef {
    pub(super) prop: RefProp,
    pub(super) target: PropTarget,
}

/// Sound over-approximation of a CSS selector using only its rightmost compound selector.
/// An element can only match the full selector in `simplecss` if it matches every present field.
#[derive(Clone, Debug, Default)]
pub(super) struct SelectorHint {
    pub(super) tag: Option<String>,
    pub(super) id: Option<String>,
    pub(super) classes: Vec<String>,
    pub(super) components: usize,
    pub(super) descendants: usize,
}

impl SelectorHint {
    fn reset_rightmost(&mut self) {
        self.tag = None;
        self.id = None;
        self.classes.clear();
    }

    pub(super) fn matches_node(&self, node: resvg::usvg::roxmltree::Node<'_, '_>) -> bool {
        if self.tag.as_deref().is_some_and(|t| node.tag_name().name() != t) {
            return false;
        }
        if self.id.as_deref().is_some_and(|id| node.attribute("id") != Some(id)) {
            return false;
        }
        if !self.classes.is_empty() {
            let Some(attr) = node.attribute("class") else {
                return false;
            };
            if !self.classes.iter().all(|c| attr.split_ascii_whitespace().any(|t| t == c)) {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct RuleCost {
    pub(super) components: usize,
    pub(super) descendants: usize,
    pub(super) decl_count: usize,
}

#[derive(Clone, Debug)]
pub(super) struct CssResourceRule {
    pub(super) hint: SelectorHint,
    pub(super) refs: Vec<PropRef>,
}

#[derive(Default)]
pub(super) struct StylesheetBudget {
    pub(super) rules: Vec<RuleCost>,
    pub(super) resource_rules: Vec<CssResourceRule>,
    pub(super) total_bytes: usize,
    pub(super) total_rules: usize,
    pub(super) total_decls: usize,
    pub(super) total_expanded_decls: usize,
    pub(super) total_terms: usize,
    pub(super) scan_bytes: usize,
}

#[derive(Default)]
pub(super) struct InlineStyleInfo {
    pub(super) decls: usize,
    pub(super) scan_bytes: usize,
    pub(super) refs: Vec<PropRef>,
}

fn add_scan_bytes(acc: &mut usize, offset: usize) -> Result<(), ImageError> {
    *acc = acc.saturating_add(offset.max(1));
    if *acc > MAX_CSS_SCAN_BYTES {
        return Err(scan_budget_exceeded());
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn scan_budget_exceeded() -> ImageError {
    ImageError(format!("SVG CSS exceeds maximum scan budget of {MAX_CSS_SCAN_BYTES} bytes"))
}

fn is_css_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
}

fn is_name_start(c: char) -> bool {
    matches!(c, '_' | 'a'..='z' | 'A'..='Z') || (c as u32) > 237
}

fn is_name_char(c: char) -> bool {
    matches!(c, '_' | 'a'..='z' | 'A'..='Z' | '0'..='9' | '-') || (c as u32) > 237
}

fn skip_spaces(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && is_css_space(b[i]) {
        i += 1;
    }
    i
}

/// Skips spaces and `/* ... */` comments; on an unterminated comment charges `scan_bytes` and
/// returns `Ok(None)`.
fn skip_ws_comments(b: &[u8], mut i: usize, scan_bytes: &mut usize) -> Result<Option<usize>, ImageError> {
    i = skip_spaces(b, i);
    while i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
        let Some(rel) = b[i + 2..].windows(2).position(|w| w == b"*/") else {
            add_scan_bytes(scan_bytes, i)?;
            return Ok(None);
        };
        i = skip_spaces(b, i + 2 + rel + 2);
    }
    Ok(Some(i))
}

/// Matches `simplecss::Stream::consume_ident` (optional leading `-`, then name_start + name_char*).
fn consume_ident(text: &str, start: usize) -> Option<(&str, usize)> {
    let b = text.as_bytes();
    let mut i = start + usize::from(b.get(start) == Some(&b'-'));
    let mut chars = text.get(i..)?.chars();
    let first = chars.next()?;
    if !is_name_start(first) {
        return None;
    }
    i += first.len_utf8();
    for c in chars {
        if !is_name_char(c) {
            break;
        }
        i += c.len_utf8();
    }
    Some((&text[start..i], i))
}

/// Matches `simplecss::Stream::consume_string` (`'...'`, `"..."` with single-byte `\` guard, or ident).
fn consume_string(text: &str, start: usize) -> Option<usize> {
    let b = text.as_bytes();
    let &quote = b.get(start)?;
    if quote != b'\'' && quote != b'"' {
        return consume_ident(text, start).map(|(_, end)| end);
    }
    let mut prev = quote;
    for (rel, &curr) in b[start + 1..].iter().enumerate() {
        if curr == quote && prev != b'\\' {
            return Some(start + 1 + rel + 1);
        }
        prev = curr;
    }
    None
}

/// Matches `simplecss::consume_until_block_end` verbatim (raw `{` / `}` brace balance).
fn skip_raw_block(b: &[u8], mut i: usize) -> usize {
    let mut braces = 0usize;
    while i < b.len() {
        match b[i] {
            b'{' => braces += 1,
            b'}' if braces == 0 => return i + 1,
            b'}' => braces -= 1,
            _ => {}
        }
        i += 1;
    }
    i
}

fn begin_component(hint: &mut SelectorHint, after_combinator: &mut bool, has_any: &mut bool) -> Result<(), ImageError> {
    if *after_combinator {
        *after_combinator = false;
        *has_any = true;
        hint.components += 1;
        if hint.components > MAX_CSS_SELECTOR_COMPONENTS {
            return Err(ImageError(format!(
                "SVG CSS selector exceeds maximum of {MAX_CSS_SELECTOR_COMPONENTS} components"
            )));
        }
    }
    Ok(())
}

/// Scans one CSS selector starting at `start` up to `,`, `{`, EOF, or an unexpected byte.
fn scan_selector(text: &str, start: usize) -> Result<(Option<SelectorHint>, usize), ImageError> {
    let b = text.as_bytes();
    let (mut i, mut after_combinator, mut has_any, mut wildcard) = (start, true, false, false);
    let mut hint = SelectorHint::default();

    while i < b.len() {
        match b[i] {
            b',' | b'{' => break,
            b'*' => {
                if !after_combinator {
                    return Ok((None, i));
                }
                begin_component(&mut hint, &mut after_combinator, &mut has_any)?;
                i += 1;
            }
            b'#' => {
                begin_component(&mut hint, &mut after_combinator, &mut has_any)?;
                let Some((id, end)) = consume_ident(text, i + 1) else { return Ok((None, i + 1)) };
                if hint.id.is_none() {
                    hint.id = Some(id.to_owned());
                }
                i = end;
            }
            b'.' => {
                begin_component(&mut hint, &mut after_combinator, &mut has_any)?;
                let Some((cls, end)) = consume_ident(text, i + 1) else { return Ok((None, i + 1)) };
                if !hint.classes.iter().any(|c| c == cls) {
                    hint.classes.push(cls.to_owned());
                }
                i = end;
            }
            b'[' => {
                begin_component(&mut hint, &mut after_combinator, &mut has_any)?;
                let Some((_, pos)) = consume_ident(text, i + 1) else { return Ok((None, i + 1)) };
                let after = match b.get(pos) {
                    Some(b']') => pos + 1,
                    Some(b'=') => {
                        let Some(end) = consume_string(text, pos + 1) else { return Ok((None, pos + 1)) };
                        if b.get(end) != Some(&b']') { return Ok((None, end)); }
                        end + 1
                    }
                    Some(b'~' | b'|') if b.get(pos + 1) == Some(&b'=') => {
                        let Some(end) = consume_string(text, pos + 2) else { return Ok((None, pos + 2)) };
                        if b.get(end) != Some(&b']') { return Ok((None, end)); }
                        end + 1
                    }
                    _ => return Ok((None, pos)),
                };
                i = after;
            }
            b':' => {
                begin_component(&mut hint, &mut after_combinator, &mut has_any)?;
                let Some((ident, mut pos)) = consume_ident(text, i + 1) else { return Ok((None, i + 1)) };
                if ident == "lang" {
                    if b.get(pos) != Some(&b'(') { return Ok((None, pos)); }
                    pos += 1;
                    let Some(rel) = b[pos..].iter().position(|&c| c == b')') else { return Ok((None, b.len())) };
                    if text[pos..pos + rel].trim().is_empty() { return Ok((None, pos + rel + 1)); }
                    pos += rel + 1;
                }
                i = pos;
            }
            b'>' | b'+' => {
                if after_combinator { return Ok((None, i)); }
                hint.reset_rightmost();
                after_combinator = true;
                i += 1;
            }
            c if is_css_space(c) => {
                i = skip_spaces(b, i);
                if after_combinator { continue; }
                while i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
                    let Some(rel) = b[i + 2..].windows(2).position(|w| w == b"*/") else {
                        return Ok((None, b.len()));
                    };
                    i = skip_spaces(b, i + 2 + rel + 2);
                }
                if matches!(b.get(i), Some(b'>' | b'+' | b',' | b'{') | None) { continue; }
                hint.descendants += 1;
                if hint.descendants > MAX_CSS_DESCENDANT_COMBINATORS {
                    return Err(ImageError(format!(
                        "SVG CSS selector exceeds maximum of {MAX_CSS_DESCENDANT_COMBINATORS} descendant combinators"
                    )));
                }
                hint.reset_rightmost();
                after_combinator = true;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let Some(rel) = b[i + 2..].windows(2).position(|w| w == b"*/") else {
                    return Ok((None, b.len()));
                };
                i += 2 + rel + 2;
            }
            b'\\' => {
                wildcard = true;
                break;
            }
            _ => {
                if !after_combinator { return Ok((None, i)); }
                let Some((ident, end)) = consume_ident(text, i) else { return Ok((None, i)) };
                begin_component(&mut hint, &mut after_combinator, &mut has_any)?;
                hint.tag = Some(ident.to_owned());
                i = end;
            }
        }
    }

    if !has_any || (after_combinator && !wildcard) {
        return Ok((None, i));
    }
    if wildcard {
        hint.reset_rightmost();
    }
    Ok((Some(hint), i))
}

struct DeclLimits<'a> {
    decls: &'a mut usize,
    max_decls: usize,
    terms: &'a mut usize,
    max_terms: usize,
    scan_bytes: &'a mut usize,
    record_concrete: bool,
    label: &'static str,
}

fn scan_declarations(
    text: &str,
    start: usize,
    in_block: bool,
    lim: &mut DeclLimits<'_>,
) -> Result<(usize, usize, Vec<PropRef>), ImageError> {
    let b = text.as_bytes();
    let (mut i, mut count) = (start, 0usize);
    let mut refs = Vec::new();
    let abort = |pos: usize| if in_block { skip_raw_block(b, pos) } else { b.len() };

    loop {
        let Some(pos) = skip_ws_comments(b, i, lim.scan_bytes)? else {
            return Ok((abort(i), count, refs));
        };
        i = pos;
        if i >= b.len() { break; }
        if in_block && b[i] == b'}' {
            i += 1;
            break;
        }
        // `simplecss` strips an IE7 leading `*` prefix on property names.
        if b[i] == b'*' { i += 1; }
        let Some((name, after_name)) = consume_ident(text, i) else {
            add_scan_bytes(lim.scan_bytes, i)?;
            return Ok((abort(i), count, refs));
        };
        let Some(pos) = skip_ws_comments(b, after_name, lim.scan_bytes)? else {
            return Ok((abort(after_name), count, refs));
        };
        if b.get(pos) != Some(&b':') {
            add_scan_bytes(lim.scan_bytes, pos)?;
            return Ok((abort(pos), count, refs));
        }
        let Some(pos) = skip_ws_comments(b, pos + 1, lim.scan_bytes)? else {
            return Ok((abort(pos + 1), count, refs));
        };
        i = pos;
        let (val_start, mut val_end) = (i, i);
        while i < b.len() {
            match b[i] {
                b'#' => {
                    // Numeric-leading hex colors fail `consume_ident` -> `gen_text_pos`.
                    add_scan_bytes(lim.scan_bytes, i)?;
                    i += 1;
                    if let Some((_, end)) = consume_ident(text, i) {
                        i = end;
                    } else {
                        while i < b.len() && b[i].is_ascii_hexdigit() { i += 1; }
                    }
                }
                b'+' | b'-' | b'0'..=b'9' | b'.' => {
                    i += 1;
                    while i < b.len() && b[i].is_ascii_digit() { i += 1; }
                    if b.get(i) == Some(&b'.') {
                        i += 1;
                        while i < b.len() && b[i].is_ascii_digit() { i += 1; }
                    }
                    if b.get(i) == Some(&b'%') {
                        i += 1;
                    } else if let Some((_, end)) = consume_ident(text, i) {
                        i = end;
                    } else {
                        // Unitless number fails `consume_ident` -> `gen_text_pos`.
                        add_scan_bytes(lim.scan_bytes, i)?;
                    }
                }
                b'\'' | b'"' => {
                    let Some(end) = consume_string(text, i) else {
                        add_scan_bytes(lim.scan_bytes, i)?;
                        return Ok((abort(i), count, refs));
                    };
                    i = end;
                }
                b',' => i += 1,
                _ => {
                    let Some((_, mut end)) = consume_ident(text, i) else { break };
                    if b.get(end) == Some(&b'(') {
                        let Some(rel) = b[end + 1..].iter().position(|&c| c == b')') else {
                            add_scan_bytes(lim.scan_bytes, end + 1)?;
                            return Ok((abort(end + 1), count, refs));
                        };
                        end += 1 + rel + 1;
                    }
                    i = end;
                }
            }
            *lim.terms = lim.terms.saturating_add(1);
            if *lim.terms > lim.max_terms {
                return Err(ImageError(format!(
                    "SVG {} exceeds maximum of {} CSS value terms",
                    lim.label, lim.max_terms
                )));
            }
            val_end = i;
            let Some(next) = skip_ws_comments(b, i, lim.scan_bytes)? else {
                return Ok((abort(i), count, refs));
            };
            i = next;
        }

        // `simplecss::consume_term` stops via failing `consume_ident()`, calling `gen_text_pos`.
        add_scan_bytes(lim.scan_bytes, i)?;

        if b.get(i) == Some(&b'!') {
            let Some(pos) = skip_ws_comments(b, i + 1, lim.scan_bytes)? else {
                return Ok((abort(i + 1), count, refs));
            };
            i = pos + if text[pos..].starts_with("important") { 9 } else { 0 };
        }
        let Some(pos) = skip_ws_comments(b, i, lim.scan_bytes)? else {
            return Ok((abort(i), count, refs));
        };
        i = pos;
        while b.get(i) == Some(&b';') {
            let Some(next) = skip_ws_comments(b, i + 1, lim.scan_bytes)? else {
                return Ok((abort(i + 1), count, refs));
            };
            i = next;
        }

        let raw_val = text[val_start..val_end].trim();
        if raw_val.is_empty() {
            add_scan_bytes(lim.scan_bytes, val_start)?;
            return Ok((abort(i), count, refs));
        }

        count += 1;
        *lim.decls = lim.decls.saturating_add(1);
        if *lim.decls > lim.max_decls {
            return Err(ImageError(format!(
                "SVG {} exceeds maximum of {} CSS declarations",
                lim.label, lim.max_decls
            )));
        }
        extract_prop_refs(name, raw_val, lim.record_concrete, &mut refs);
    }

    Ok((i, count, refs))
}

fn strip_css_comments(val: &str) -> Cow<'_, str> {
    if !val.contains("/*") {
        return Cow::Borrowed(val);
    }
    let b = val.as_bytes();
    let mut out = String::with_capacity(val.len());
    let mut i = 0;
    while i < b.len() {
        if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
            let Some(rel) = b[i + 2..].windows(2).position(|w| w == b"*/") else { break };
            out.push(' ');
            i += 2 + rel + 2;
            continue;
        }
        if let Some(ch) = val[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    Cow::Owned(out)
}

/// Extracts `url(#id)`, CSS filter function, and `inherit` references for SVG resource properties.
pub(super) fn extract_prop_refs(name: &str, raw_val: &str, record_concrete: bool, out: &mut Vec<PropRef>) {
    let props: &[RefProp] = match name {
        n if n.eq_ignore_ascii_case("mask") => &[RefProp::Mask],
        n if n.eq_ignore_ascii_case("clip-path") => &[RefProp::ClipPath],
        n if n.eq_ignore_ascii_case("filter") => &[RefProp::Filter],
        n if n.eq_ignore_ascii_case("fill") => &[RefProp::Fill],
        n if n.eq_ignore_ascii_case("stroke") => &[RefProp::Stroke],
        n if n.eq_ignore_ascii_case("marker") => {
            &[RefProp::MarkerStart, RefProp::MarkerMid, RefProp::MarkerEnd]
        }
        n if n.eq_ignore_ascii_case("marker-start") => &[RefProp::MarkerStart],
        n if n.eq_ignore_ascii_case("marker-mid") => &[RefProp::MarkerMid],
        n if n.eq_ignore_ascii_case("marker-end") => &[RefProp::MarkerEnd],
        _ => return,
    };

    let clean = strip_css_comments(raw_val);
    let val = clean.trim();
    if val.eq_ignore_ascii_case("inherit") {
        for &prop in props {
            out.push(PropRef { prop, target: PropTarget::Inherit });
        }
        return;
    }

    let b = val.as_bytes();
    let (mut i, mut found_ref) = (0usize, false);
    while let Some(rel) = b[i..].iter().position(|&c| c == b'(') {
        let paren = i + rel;
        let mut fn_start = paren;
        while fn_start > i && (b[fn_start - 1].is_ascii_alphanumeric() || b[fn_start - 1] == b'-') {
            fn_start -= 1;
        }
        let fn_name = &val[fn_start..paren];
        let close = b[paren + 1..]
            .iter()
            .position(|&c| c == b')')
            .map_or(b.len(), |r| paren + 1 + r);
        if fn_name.eq_ignore_ascii_case("url") {
            let inner = val[paren + 1..close].trim();
            let unquoted = inner
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| inner.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                .unwrap_or(inner)
                .trim();
            if let Some(id) = unquoted.strip_prefix('#')
                && !id.is_empty()
            {
                found_ref = true;
                for &prop in props {
                    out.push(PropRef { prop, target: PropTarget::Url(id.to_owned()) });
                }
            }
        } else if props == [RefProp::Filter] && !fn_name.is_empty() {
            found_ref = true;
            out.push(PropRef { prop: RefProp::Filter, target: PropTarget::FilterFunc });
        }
        i = (close + 1).min(b.len());
    }

    if record_concrete && !found_ref {
        for &prop in props {
            out.push(PropRef { prop, target: PropTarget::Concrete });
        }
    }
}

/// Validates and summarizes one CSS `<style>` element's text into `state`.
pub(super) fn scan_stylesheet_block(text: &str, state: &mut StylesheetBudget) -> Result<(), ImageError> {
    state.total_bytes = state.total_bytes.saturating_add(text.len());
    if state.total_bytes > MAX_CSS_STYLE_BYTES {
        return Err(ImageError(format!(
            "SVG <style> exceeds maximum size of {MAX_CSS_STYLE_BYTES} bytes"
        )));
    }
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let Some(pos) = skip_ws_comments(b, i, &mut state.scan_bytes)? else { break };
        i = pos;
        if i >= b.len() { break; }
        if b[i] == b'@' {
            add_scan_bytes(&mut state.scan_bytes, i)?;
            i += 1;
            if let Some((_, mut end)) = consume_ident(text, i) {
                while end < b.len() && b[end] != b';' && b[end] != b'{' { end += 1; }
                i = match b.get(end) {
                    Some(b';') => end + 1,
                    Some(b'{') => skip_raw_block(b, end + 1),
                    _ => end,
                };
            }
            continue;
        }

        let mut selectors: Vec<SelectorHint> = Vec::new();
        let mut first = true;
        while i < b.len() && (first || b[i] == b',') {
            if !first { i += 1; }
            first = false;
            let (sel_opt, next_i) = scan_selector(text, i)?;
            i = skip_spaces(b, next_i);
            state.total_rules = state.total_rules.saturating_add(1);
            if state.total_rules > MAX_CSS_RULES {
                return Err(ImageError(format!(
                    "SVG <style> exceeds maximum of {MAX_CSS_RULES} CSS rules"
                )));
            }
            if let Some(sel) = sel_opt { selectors.push(sel); }
            match b.get(i) {
                Some(b'{') => break,
                Some(b',') => {}
                Some(_) => {
                    add_scan_bytes(&mut state.scan_bytes, i)?;
                    while i < b.len() && b[i] != b'{' { i += 1; }
                    break;
                }
                None => break,
            }
        }
        if b.get(i) != Some(&b'{') { break; }
        add_scan_bytes(&mut state.scan_bytes, i)?;
        let mut lim = DeclLimits {
            decls: &mut state.total_decls,
            max_decls: MAX_CSS_DECLARATIONS,
            terms: &mut state.total_terms,
            max_terms: MAX_CSS_DECL_TERMS,
            scan_bytes: &mut state.scan_bytes,
            record_concrete: false,
            label: "<style>",
        };
        let (next_i, decl_count, refs) = scan_declarations(text, i + 1, true, &mut lim)?;
        i = next_i;

        state.total_expanded_decls = state
            .total_expanded_decls
            .saturating_add(selectors.len().saturating_mul(decl_count));
        if state.total_expanded_decls > MAX_CSS_EXPANDED_DECLARATIONS {
            return Err(ImageError(format!(
                "SVG <style> exceeds maximum of {MAX_CSS_EXPANDED_DECLARATIONS} expanded CSS declarations"
            )));
        }
        if decl_count > 0 {
            for hint in selectors {
                state.rules.push(RuleCost {
                    components: hint.components,
                    descendants: hint.descendants,
                    decl_count,
                });
                if !refs.is_empty() {
                    state.resource_rules.push(CssResourceRule { hint, refs: refs.clone() });
                }
            }
        }
    }
    Ok(())
}

/// Validates and extracts resource references from a single inline `style="..."` attribute.
pub(super) fn scan_inline_style(text: &str) -> Result<InlineStyleInfo, ImageError> {
    if text.len() > MAX_INLINE_STYLE_BYTES {
        return Err(ImageError(format!(
            "SVG inline style exceeds maximum size of {MAX_INLINE_STYLE_BYTES} bytes"
        )));
    }
    let (mut decls, mut terms, mut scan_bytes) = (0usize, 0usize, 0usize);
    let mut lim = DeclLimits {
        decls: &mut decls,
        max_decls: MAX_INLINE_STYLE_DECLARATIONS,
        terms: &mut terms,
        max_terms: MAX_INLINE_STYLE_TERMS,
        scan_bytes: &mut scan_bytes,
        record_concrete: true,
        label: "inline style",
    };
    let (_, _, refs) = scan_declarations(text, 0, false, &mut lim)?;
    Ok(InlineStyleInfo { decls, scan_bytes, refs })
}