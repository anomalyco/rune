//! CSS declaration scanning and SVG resource-property extraction.

use std::borrow::Cow;

use crate::ImageError;

use super::{
    DeclLimits, PropRef, PropTarget, RefProp, add_scan_bytes, consume_ident, consume_string,
    skip_raw_block, skip_ws_comments,
};

pub(super) fn scan_declarations(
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
pub(in crate::svg) fn extract_prop_refs(name: &str, raw_val: &str, record_concrete: bool, out: &mut Vec<PropRef>) {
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
