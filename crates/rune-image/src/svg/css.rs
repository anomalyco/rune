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

use crate::ImageError;

mod declarations;
mod selector;

pub(super) use declarations::extract_prop_refs;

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

struct DeclLimits<'a> {
    decls: &'a mut usize,
    max_decls: usize,
    terms: &'a mut usize,
    max_terms: usize,
    scan_bytes: &'a mut usize,
    record_concrete: bool,
    label: &'static str,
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
            let (sel_opt, next_i) = selector::scan_selector(text, i)?;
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
        let (next_i, decl_count, refs) = declarations::scan_declarations(text, i + 1, true, &mut lim)?;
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
    let (_, _, refs) = declarations::scan_declarations(text, 0, false, &mut lim)?;
    Ok(InlineStyleInfo { decls, scan_bytes, refs })
}
