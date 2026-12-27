//! Brace-matching and `{{name}}` scanning helpers for ICU MessageFormat patterns.

use std::collections::HashMap;

use super::{BlockKind, skip_ws};

/// Checks if `&src[open..]` is a Rune `{{name}}` placeholder (whitespace-trimmed identifier with no
/// nested braces or commas). Stops immediately on `{` or `,` so runs of `{` stay `O(1)` per byte.
pub(super) fn parse_double_brace(src: &str, open: usize) -> Option<(&str, usize)> {
    let rest = src.get(open..)?;
    if !rest.starts_with("{{") {
        return None;
    }
    let inner_start = open + 2;
    let bytes = src.as_bytes();
    let mut close = inner_start;
    while close < bytes.len() {
        match bytes[close] {
            b'}' => break,
            b'{' | b',' => return None,
            _ => close += 1,
        }
    }
    if !src.get(close..)?.starts_with("}}") {
        return None;
    }
    let name = src[inner_start..close].trim();
    (!name.is_empty()).then_some((name, close + 2))
}

pub(super) fn is_syntax_char(byte: u8, in_plural: bool) -> bool {
    matches!(byte, b'{' | b'}') || (in_plural && byte == b'#')
}

/// Advances past an ICU `DOUBLE_OPTIONAL` apostrophe sequence starting at `i` (without emitting).
pub(super) fn skip_apostrophe(src: &str, i: usize, in_plural: bool) -> usize {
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

#[derive(Clone, Copy)]
enum BraceKind {
    BranchBody { in_plural: bool },
    Arg { child_in_plural: Option<bool> },
}

pub(super) fn parse_block_header(src: &str, open_brace: usize) -> Option<(BlockKind, usize)> {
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

/// Lazy memoization of branch-body brace matches within a single `eval_into` slice.
///
/// Well-formed patterns never arm the cache and pay zero allocation. Once a malformed block fails
/// to parse, subsequent branch scans reuse previously matched and unclosed `(open, in_plural)`
/// offsets instead of re-scanning to EOF on every `{`.
#[cfg(feature = "runtime")]
#[derive(Default)]
pub(super) struct BraceCache {
    armed: bool,
    last_rbrace: Option<Option<usize>>,
    map: Option<HashMap<(usize, bool), Option<usize>>>,
}

#[cfg(feature = "runtime")]
impl BraceCache {
    pub(super) fn arm(&mut self) {
        self.armed = true;
    }

    pub(super) fn find_branch(&mut self, src: &str, open: usize, in_plural: bool) -> Option<usize> {
        let start = open.checked_add(1)?;
        if !self.armed {
            return find_matching_brace_from(
                src,
                open,
                start,
                BraceKind::BranchBody { in_plural },
                None,
            );
        }
        let last = *self.last_rbrace.get_or_insert_with(|| src.rfind('}'));
        if last.is_none_or(|r| open >= r) {
            return None;
        }
        let map = self.map.get_or_insert_with(HashMap::new);
        if let Some(&cached) = map.get(&(open, in_plural)) {
            return cached;
        }
        find_matching_brace_from(
            src,
            open,
            start,
            BraceKind::BranchBody { in_plural },
            Some(map),
        )
    }
}

/// Finds the `}` matching an ICU block `{` at `open_brace`.
#[cfg(any(feature = "codegen", test))]
pub(crate) fn find_matching_brace(src: &str, open_brace: usize, in_plural: bool) -> Option<usize> {
    let (start, child_in_plural) = match parse_block_header(src, open_brace) {
        Some((kind, body_start)) => (body_start, Some(kind.is_plural_like() || in_plural)),
        None => (open_brace.checked_add(1)?, None),
    };
    find_matching_brace_from(src, open_brace, start, BraceKind::Arg { child_in_plural }, None)
}

/// Finds the `}` matching a branch-body `{` at `open`.
pub(crate) fn find_matching_branch_brace(src: &str, open: usize, in_plural: bool) -> Option<usize> {
    let start = open.checked_add(1)?;
    find_matching_brace_from(src, open, start, BraceKind::BranchBody { in_plural }, None)
}

fn record_unclosed(
    cache: Option<&mut HashMap<(usize, bool), Option<usize>>>,
    stack: &[(usize, BraceKind)],
) {
    let Some(map) = cache else { return };
    for &(pos, kind) in stack {
        if let BraceKind::BranchBody { in_plural } = kind {
            map.insert((pos, in_plural), None);
        }
    }
}

fn find_matching_brace_from(
    src: &str,
    open_brace: usize,
    start: usize,
    initial: BraceKind,
    mut cache: Option<&mut HashMap<(usize, bool), Option<usize>>>,
) -> Option<usize> {
    let bytes = src.as_bytes();
    if bytes.get(open_brace) != Some(&b'{') {
        return None;
    }
    let mut stack = vec![(open_brace, initial)];
    let mut i = start;
    while i < bytes.len() {
        let (_, top) = *stack.last()?;
        match (bytes[i], top) {
            (b'\'', BraceKind::BranchBody { in_plural }) => i = skip_apostrophe(src, i, in_plural),
            (b'{', BraceKind::BranchBody { in_plural }) => {
                if let Some((_, next)) = parse_double_brace(src, i) {
                    i = next;
                } else if let Some((kind, body_start)) = parse_block_header(src, i) {
                    let child = Some(kind.is_plural_like() || in_plural);
                    stack.push((i, BraceKind::Arg { child_in_plural: child }));
                    i = body_start;
                } else {
                    stack.push((i, BraceKind::Arg { child_in_plural: None }));
                    i += 1;
                }
            }
            (b'{', BraceKind::Arg { child_in_plural }) => {
                if let Some(in_plural) = child_in_plural {
                    if let Some(map) = cache.as_deref()
                        && let Some(&cached) = map.get(&(i, in_plural))
                    {
                        match cached {
                            Some(close) => {
                                i = close + 1;
                                continue;
                            }
                            None => {
                                record_unclosed(cache, &stack);
                                return None;
                            }
                        }
                    }
                    stack.push((i, BraceKind::BranchBody { in_plural }));
                } else {
                    stack.push((i, BraceKind::Arg { child_in_plural: None }));
                }
                i += 1;
            }
            (b'}', _) => {
                if let Some((pos, BraceKind::BranchBody { in_plural })) = stack.pop()
                    && let Some(map) = cache.as_deref_mut()
                {
                    map.insert((pos, in_plural), Some(i));
                }
                if stack.is_empty() {
                    return Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    record_unclosed(cache, &stack);
    None
}
