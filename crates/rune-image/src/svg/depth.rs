//! Iterative XML pre-scan for open element depth and expanded entity bytes, run before
//! `roxmltree` parses an SVG.

use std::collections::HashMap;

/// Iterative byte scan for open XML element depth and expanded entity bytes, run before
/// `roxmltree` so deeply nested or amplified DTD entities cannot overflow the stack or heap.
pub(super) fn svg_exceeds_depth(text: &str, max_nested: usize, max_bytes: usize) -> bool {
    let limit = max_nested + 1;
    let mut entities: HashMap<&[u8], &[u8]> = HashMap::new();
    let mut frames: Vec<(&[u8], usize)> = vec![(text.as_bytes(), 0)];
    let (mut depth, mut entity_refs, mut expanded_bytes) = (0usize, 0usize, 0usize);

    while let Some((b, mut i)) = frames.pop() {
        if frames.is_empty() { entity_refs = 0; }
        while i < b.len() {
            let next_delim = b[i..].iter().position(|&c| c == b'<' || (c == b'&' && !entities.is_empty()));
            let Some(rel) = next_delim else { break };
            i += rel;
            if b[i] == b'&' {
                let Some((name, after)) = parse_entity_ref(b, i) else {
                    if is_long_entity_ref(b, i) { return true; }
                    i += 1;
                    continue;
                };
                if let Some(&val) = entities.get(name) {
                    i = after;
                    if frames.len() >= 10 || entity_refs >= 255 { return true; }
                    expanded_bytes = expanded_bytes.saturating_add(val.len());
                    if expanded_bytes > max_bytes { return true; }
                    entity_refs += 1;
                    frames.push((b, i));
                    frames.push((val, 0));
                    break;
                }
                i += 1;
                continue;
            }
            if b[i..].starts_with(b"<!--") {
                i += 4;
                let Some(end) = b[i..].windows(3).position(|w| w == b"-->") else { return false };
                i += end + 3;
            } else if b[i..].starts_with(b"<![CDATA[") {
                i += 9;
                let Some(end) = b[i..].windows(3).position(|w| w == b"]]>") else { return false };
                i += end + 3;
            } else if b[i..].starts_with(b"<?") {
                i += 2;
                let Some(end) = b[i..].windows(2).position(|w| w == b"?>") else { return false };
                i += end + 2;
            } else if b[i..].starts_with(b"<!DOCTYPE") && frames.is_empty() {
                i = scan_doctype(b, i + 9, &mut entities);
            } else if b[i..].starts_with(b"<!") {
                i = skip_decl(b, i + 2);
            } else if b[i..].starts_with(b"</") {
                i += 2;
                depth = depth.saturating_sub(1);
                let mut quote = 0u8;
                while i < b.len() {
                    let c = b[i];
                    i += 1;
                    if quote != 0 { if c == quote { quote = 0; } }
                    else if c == b'"' || c == b'\'' { quote = c; }
                    else if c == b'>' { break; }
                }
            } else {
                i += 1;
                let (mut quote, mut last_non_ws, mut closed) = (0u8, 0u8, false);
                while i < b.len() {
                    let c = b[i];
                    i += 1;
                    if quote != 0 {
                        if c == quote {
                            quote = 0;
                        } else if c == b'&' && !entities.is_empty() {
                            let Some(next) = expand_attr_entity(
                                b, i - 1, &entities, frames.len(), &mut entity_refs, &mut expanded_bytes, max_bytes,
                            ) else {
                                return true;
                            };
                            i = next;
                        }
                    } else if c == b'"' || c == b'\'' {
                        quote = c;
                        last_non_ws = c;
                    } else if c == b'>' {
                        closed = true;
                        break;
                    } else if !c.is_ascii_whitespace() {
                        last_non_ws = c;
                    }
                }
                if !closed { return false; }
                if last_non_ws != b'/' {
                    depth += 1;
                    if depth > limit { return true; }
                }
            }
        }
    }
    false
}

fn is_entity_delim(c: u8) -> bool {
    matches!(c, b';' | b'<' | b'>' | b'&' | b'"' | b'\'') || c.is_ascii_whitespace()
}

/// A non-numeric `&` whose name runs past 256 bytes without a delimiter could expand uncounted
/// inside `roxmltree`, so the pre-scan refuses it.
fn is_long_entity_ref(b: &[u8], start: usize) -> bool {
    let Some(rest) = b.get(start + 1..) else { return false };
    rest.first() != Some(&b'#') && !rest[..rest.len().min(256)].iter().any(|&c| is_entity_delim(c))
}

fn parse_entity_ref(b: &[u8], start: usize) -> Option<(&[u8], usize)> {
    let rest = b.get(start + 1..)?;
    let semi = rest[..rest.len().min(256)].iter().position(|&c| c == b';')?;
    let name = &rest[..semi];
    if name.is_empty() || name[0] == b'#' || name.iter().any(|&c| is_entity_delim(c)) {
        return None;
    }
    Some((name, start + 1 + semi + 1))
}

fn expand_attr_entity(
    b: &[u8],
    amp: usize,
    entities: &HashMap<&[u8], &[u8]>,
    base_depth: usize,
    entity_refs: &mut usize,
    expanded_bytes: &mut usize,
    max_bytes: usize,
) -> Option<usize> {
    let Some((name, after)) = parse_entity_ref(b, amp) else {
        return (!is_long_entity_ref(b, amp)).then_some(amp + 1);
    };
    let Some(&root_val) = entities.get(name) else { return Some(after) };
    if base_depth >= 10 || (base_depth > 0 && *entity_refs >= 255) { return None; }
    *expanded_bytes = expanded_bytes.saturating_add(root_val.len());
    if *expanded_bytes > max_bytes { return None; }
    let mut refs = if base_depth == 0 { 0 } else { *entity_refs += 1; *entity_refs };
    let mut stack = vec![(root_val, 0usize)];
    while let Some((eb, mut ei)) = stack.pop() {
        while let Some(rel) = eb[ei..].iter().position(|&c| c == b'&') {
            ei += rel;
            let Some((ename, eafter)) = parse_entity_ref(eb, ei) else {
                if is_long_entity_ref(eb, ei) { return None; }
                ei += 1;
                continue;
            };
            if let Some(&eval) = entities.get(ename) {
                if base_depth + 1 + stack.len() >= 10 || refs >= 255 { return None; }
                refs += 1;
                *expanded_bytes = expanded_bytes.saturating_add(eval.len());
                if *expanded_bytes > max_bytes { return None; }
                stack.push((eb, eafter));
                stack.push((eval, 0));
                break;
            }
            ei = eafter;
        }
    }
    if base_depth > 0 { *entity_refs = refs; }
    Some(after)
}

fn skip_decl(b: &[u8], mut i: usize) -> usize {
    let (mut decl, mut quote) = (1usize, 0u8);
    while i < b.len() && decl > 0 {
        let c = b[i];
        if quote != 0 { if c == quote { quote = 0; } }
        else if c == b'"' || c == b'\'' { quote = c; }
        else if c == b'<' { decl += 1; }
        else if c == b'>' { decl -= 1; }
        i += 1;
    }
    i
}

/// Walks a `<!DOCTYPE ...>` declaration and records internal general and `%` entity
/// definitions (matching `roxmltree`) so the scan counts expanded markup when reached.
fn scan_doctype<'a>(b: &'a [u8], mut i: usize, entities: &mut HashMap<&'a [u8], &'a [u8]>) -> usize {
    let (mut quote, mut in_subset) = (0u8, false);
    while i < b.len() {
        if !in_subset {
            let c = b[i];
            i += 1;
            if quote != 0 { if c == quote { quote = 0; } }
            else if c == b'"' || c == b'\'' { quote = c; }
            else if c == b'[' { in_subset = true; }
            else if c == b'>' { return i; }
            continue;
        }
        while i < b.len() && b[i].is_ascii_whitespace() { i += 1; }
        if i >= b.len() { return i; }
        if b[i] == b']' {
            i += 1;
            while i < b.len() && b[i] != b'>' { i += 1; }
            return (i + 1).min(b.len());
        }
        if b[i..].starts_with(b"<!--") {
            i += 4;
            let Some(end) = b[i..].windows(3).position(|w| w == b"-->") else { return b.len() };
            i += end + 3;
        } else if b[i..].starts_with(b"<?") {
            i += 2;
            let Some(end) = b[i..].windows(2).position(|w| w == b"?>") else { return b.len() };
            i += end + 2;
        } else if b[i..].starts_with(b"<!ENTITY") && b.get(i + 8).is_some_and(u8::is_ascii_whitespace) {
            i = scan_entity_decl(b, i + 8, entities);
        } else if b[i..].starts_with(b"<!") {
            i = skip_decl(b, i + 2);
        } else {
            i += 1;
        }
    }
    i
}

fn scan_entity_decl<'a>(b: &'a [u8], mut i: usize, entities: &mut HashMap<&'a [u8], &'a [u8]>) -> usize {
    while i < b.len() && b[i].is_ascii_whitespace() { i += 1; }
    if b.get(i) == Some(&b'%') {
        i += 1;
        while i < b.len() && b[i].is_ascii_whitespace() { i += 1; }
    }
    if i >= b.len() { return skip_decl(b, i); }
    let name_start = i;
    while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' { i += 1; }
    let name = &b[name_start..i];
    while i < b.len() && b[i].is_ascii_whitespace() { i += 1; }
    if let Some(&q @ (b'"' | b'\'')) = b.get(i) {
        i += 1;
        let val_start = i;
        while i < b.len() && b[i] != q { i += 1; }
        if i < b.len() {
            if !name.is_empty() { entities.entry(name).or_insert(&b[val_start..i]); }
            i += 1;
        }
    }
    skip_decl(b, i)
}
