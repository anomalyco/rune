//! CSS selector scanning and rightmost-component hints.

use crate::ImageError;

use super::{
    MAX_CSS_DESCENDANT_COMBINATORS, MAX_CSS_SELECTOR_COMPONENTS, SelectorHint, consume_ident,
    consume_string, is_css_space, skip_spaces,
};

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
pub(super) fn scan_selector(text: &str, start: usize) -> Result<(Option<SelectorHint>, usize), ImageError> {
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
