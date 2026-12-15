//! Bounded CSS `<style>` stylesheet and inline `style="..."` declaration parser.

use crate::limits::{
    MAX_CSS_DECLARATIONS, MAX_CSS_DECL_TERMS, MAX_CSS_EXPANDED_DECLARATIONS, MAX_CSS_RULES,
    MAX_CSS_STYLE_BYTES, MAX_INLINE_STYLE_BYTES, MAX_INLINE_STYLE_DECLARATIONS,
    MAX_INLINE_STYLE_TERMS, SvgError,
};

use super::selector::Selector;

/// A single CSS `property: value [!important]` declaration.
#[derive(Clone, Debug)]
pub(crate) struct Declaration {
    pub(crate) property: Box<str>,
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
pub(crate) fn parse_stylesheet(
    css: &str,
    out: &mut Vec<StyleRule>,
    budget: &mut SheetBudget,
) -> Result<(), SvgError> {
    budget.bytes = budget.bytes.saturating_add(css.len());
    if budget.bytes > MAX_CSS_STYLE_BYTES {
        return Err(SvgError::new(format!(
            "SVG CSS <style> exceeds maximum size of {MAX_CSS_STYLE_BYTES} bytes"
        )));
    }
    let clean = strip_css_comments(css);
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
            i = skip_at_rule(bytes, i);
            continue;
        }
        let sel_start = i;
        while i < bytes.len() && bytes[i] != b'{' && bytes[i] != b'}' {
            i += 1;
        }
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
        let mut quote = 0u8;
        while i < bytes.len() && depth > 0 {
            let c = bytes[i];
            i += 1;
            if quote != 0 {
                if c == b'\\' && i < bytes.len() {
                    i += 1;
                } else if c == quote {
                    quote = 0;
                }
            } else if c == b'"' || c == b'\'' {
                quote = c;
            } else if c == b'{' {
                depth += 1;
            } else if c == b'}' {
                depth -= 1;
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
        let mut sel_count = 0usize;
        for raw_sel in split_top_level(sel_list, b',') {
            let Some(sel) = Selector::parse(raw_sel)? else {
                continue;
            };
            sel_count += 1;
            budget.rules = budget.rules.saturating_add(1);
            if budget.rules > MAX_CSS_RULES {
                return Err(SvgError::new(format!(
                    "SVG CSS exceeds maximum rule count of {MAX_CSS_RULES}"
                )));
            }
            budget.expanded_decls = budget.expanded_decls.saturating_add(decls.len());
            if budget.expanded_decls > MAX_CSS_EXPANDED_DECLARATIONS {
                return Err(SvgError::new(format!(
                    "SVG CSS exceeds maximum expanded declaration count of {MAX_CSS_EXPANDED_DECLARATIONS}"
                )));
            }
            if !decls.is_empty() {
                let order = out.len() as u32;
                out.push(StyleRule {
                    selector: sel,
                    declarations: decls.clone(),
                    source_order: order,
                });
            }
        }
        let _ = sel_count;
    }
    Ok(())
}

/// Parses an inline `style="..."` attribute value with strict per-attribute caps.
pub(crate) fn parse_inline_style(raw: &str) -> Result<Vec<Declaration>, SvgError> {
    if raw.len() > MAX_INLINE_STYLE_BYTES {
        return Err(SvgError::new(format!(
            "SVG inline style exceeds maximum size of {MAX_INLINE_STYLE_BYTES} bytes"
        )));
    }
    let clean = if raw.contains("/*") {
        std::borrow::Cow::Owned(strip_css_comments(raw))
    } else {
        std::borrow::Cow::Borrowed(raw)
    };
    let mut local = SheetBudget::default();
    parse_declarations(&clean, true, &mut local)
}

fn parse_declarations(
    body: &str,
    inline: bool,
    budget: &mut SheetBudget,
) -> Result<Vec<Declaration>, SvgError> {
    let mut out = Vec::new();
    for item in split_top_level(body, b';') {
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
        let decl_cap = if inline {
            MAX_INLINE_STYLE_DECLARATIONS
        } else {
            MAX_CSS_DECLARATIONS
        };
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
        let term_cap = if inline {
            MAX_INLINE_STYLE_TERMS
        } else {
            MAX_CSS_DECL_TERMS
        };
        if budget.terms > term_cap {
            return Err(SvgError::new(format!(
                "SVG CSS exceeds maximum value term budget of {term_cap}"
            )));
        }

        out.push(Declaration {
            property: prop.to_ascii_lowercase().into_boxed_str(),
            value: val.into(),
            important,
        });
    }
    Ok(out)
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

fn strip_css_comments(css: &str) -> String {
    if !css.contains("/*") {
        return css.to_string();
    }
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut i = 0usize;
    let mut quote = 0u8;
    while i < bytes.len() {
        let c = bytes[i];
        if quote != 0 {
            if c == b'\\' {
                out.push('\\');
                i += 1;
                if i < bytes.len() {
                    let ch_len = utf8_char_len(bytes[i]);
                    if let Some(s) = css.get(i..i + ch_len) {
                        out.push_str(s);
                    }
                    i += ch_len;
                }
            } else {
                let ch_len = utf8_char_len(c);
                if let Some(s) = css.get(i..i + ch_len) {
                    out.push_str(s);
                }
                i += ch_len;
                if c == quote {
                    quote = 0;
                }
            }
            continue;
        }
        if c == b'"' || c == b'\'' {
            quote = c;
            out.push(c as char);
            i += 1;
            continue;
        }
        if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push(' ');
            continue;
        }
        let ch_len = utf8_char_len(c);
        if let Some(s) = css.get(i..i + ch_len) {
            out.push_str(s);
        }
        i += ch_len;
    }
    out
}

#[inline]
fn utf8_char_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first < 0xE0 {
        2
    } else if first < 0xF0 {
        3
    } else {
        4
    }
}

fn skip_at_rule(bytes: &[u8], mut i: usize) -> usize {
    let start = i;
    let mut quote = 0u8;
    let mut depth = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if quote == 0 && depth == 0 && c == b'@' && i > start {
            break;
        }
        i += 1;
        if quote != 0 {
            if c == b'\\' && i < bytes.len() {
                i += 1;
            } else if c == quote {
                quote = 0;
            }
        } else if c == b'"' || c == b'\'' {
            quote = c;
        } else if c == b';' && depth == 0 {
            break;
        } else if c == b'{' {
            depth += 1;
        } else if c == b'}' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                break;
            }
        }
    }
    i
}

fn split_top_level(s: &str, delim: u8) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut quote = 0u8;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if quote != 0 {
            if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if c == quote {
                quote = 0;
            }
        } else if c == b'"' || c == b'\'' {
            quote = c;
        } else if c == b'(' {
            paren += 1;
        } else if c == b')' {
            paren = paren.saturating_sub(1);
        } else if c == b'[' {
            bracket += 1;
        } else if c == b']' {
            bracket = bracket.saturating_sub(1);
        } else if c == delim && paren == 0 && bracket == 0 {
            out.push(&s[start..i]);
            start = i + 1;
        }
        i += 1;
    }
    if start <= s.len() {
        out.push(&s[start..]);
    }
    out
}

#[inline]
fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}