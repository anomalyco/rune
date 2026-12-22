//! Incremental append extension for open top-level unindented fenced code blocks.
//!
//! Appends without `\r`, `\0`, or a closing fence mutate the trailing `String`, `Source`, `SpanMap`,
//! and `PreBlock` digest in `O(|delta|)` without re-running `rune-markdown`. The saved [`PairHasher`]
//! stops right before any stripped trailing `'\n'` and before `str::hash`'s `0xff` terminator, so
//! finalization clones the cursor without mutating it.

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use super::super::Block;
use super::super::memo::{self, PairHasher, PreBlock};
use super::super::parser::{BlockMap, SpanMap};
use super::key::{CacheKey, RECENT};
#[cfg(test)]
use super::{PARSES, REPARSED_BLOCKS};
use super::{Parsed, bytes, last_newline_after, rc_into_vec, ref_def};

#[derive(Clone, Copy, PartialEq, Eq)]
enum CodeKind { Code, Diff, Mermaid }

impl CodeKind {
    fn seed_hasher(self) -> PairHasher {
        let mut h = PairHasher::new();
        match self { Self::Code => 3u8.hash(&mut h), Self::Diff => (4u8, true).hash(&mut h), Self::Mermaid => 5u8.hash(&mut h) }
        h
    }
    fn empty_pre_block(self) -> Rc<PreBlock> {
        match self {
            Self::Code => memo::precompute_block(&Block::Code(String::new()), None),
            Self::Diff => memo::precompute_block(&Block::Diff(String::new()), Some(&BlockMap::Diff { open: true, map: SpanMap::default() })),
            Self::Mermaid => memo::precompute_block(&Block::Mermaid(String::new()), None),
        }
    }
}

/// Per-line scanner matching the superset of CommonMark closing fences and `tags::fence_closed`
/// in `O(|delta|)` even on arbitrarily long single lines.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LineState { Lead, Fence(u16), Trail, Body }

/// Resumable cursor for an open top-level unindented fenced block at EOF.
#[derive(Clone)]
pub(super) struct OpenCodeTail {
    fence_start: usize, body_start: usize, fence_ch: u8, fence_len: u16,
    kind: CodeKind, stripped_nl: bool, line_state: LineState, hasher: PairHasher,
}

/// Bounded side-table of [`OpenCodeTail`] cursors parallel to `Cache::recent` (`<= RECENT`).
#[derive(Default)]
pub(super) struct CodeTailCache { entries: Vec<(CacheKey, OpenCodeTail)> }

impl CodeTailCache {
    pub(super) fn peek(&self, key: &CacheKey) -> Option<&OpenCodeTail> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, t)| t)
    }
    pub(super) fn clone_or_take(&mut self, key: &CacheKey, keep: bool) -> Option<OpenCodeTail> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        Some(if keep { self.entries[pos].1.clone() } else { self.entries.swap_remove(pos).1 })
    }
    pub(super) fn remember(&mut self, key: CacheKey, tail: OpenCodeTail) {
        self.entries.retain(|(k, _)| *k != key);
        while self.entries.len() >= RECENT { self.entries.remove(0); }
        self.entries.push((key, tail));
    }
    pub(super) fn remove(&mut self, key: &CacheKey) { self.entries.retain(|(k, _)| k != key); }
    pub(super) fn retain(&mut self, mut keep: impl FnMut(&CacheKey) -> bool, trim: bool) {
        self.entries.retain(|(k, _)| keep(k));
        if trim && self.entries.is_empty() && self.entries.capacity() > 0 { self.entries = Vec::new(); }
    }
    pub(super) fn clear(&mut self) { if self.entries.capacity() > 0 { self.entries = Vec::new(); } }
}

fn has_cr_or_nul(bytes: &[u8]) -> bool { bytes.iter().any(|&b| b == b'\r' || b == 0) }
fn may_close(state: LineState, fence_len: u16) -> bool {
    state == LineState::Trail || matches!(state, LineState::Fence(n) if n >= fence_len)
}
fn coloured_len(last_nl: Option<usize>, body_start: usize, visible_len: usize, stripped_nl: bool) -> usize {
    if stripped_nl { visible_len } else { last_nl.and_then(|nl| nl.checked_sub(body_start)).map_or(0, |r| r + 1) }
}

fn parse_open_fence_header(bytes: &[u8]) -> Option<(u8, u16, usize, bool)> {
    let &ch = bytes.first()?;
    if ch != b'`' && ch != b'~' { return None; }
    let run = bytes.iter().take_while(|&&b| b == ch).count();
    let fence_len = if run >= 3 { u16::try_from(run).ok()? } else { return None };
    let rest = &bytes[run..];
    let (info, body_start, has_nl) = match rest.iter().position(|&b| b == b'\n') {
        Some(rel) => (&rest[..rel], run + rel + 1, true),
        None => (rest, bytes.len(), false),
    };
    if has_cr_or_nul(info) || (ch == b'`' && info.contains(&b'`')) { return None; }
    Some((ch, fence_len, body_start, has_nl))
}

fn advance_line_state(mut state: LineState, text: &str, fence_ch: u8, fence_len: u16) -> Option<LineState> {
    let (bytes, mut i) = (text.as_bytes(), 0usize);
    while i < bytes.len() {
        if state == LineState::Body {
            let Some(rel) = bytes[i..].iter().position(|&b| b == b'\n') else { return Some(LineState::Body); };
            (i, state) = (i + rel + 1, LineState::Lead);
            continue;
        }
        let b = bytes[i];
        if b == b'\n' {
            if may_close(state, fence_len) { return None; }
            (i, state) = (i + 1, LineState::Lead);
            continue;
        }
        let (is_ws, is_quote, is_fence) = if b < 0x80 {
            i += 1;
            // Match Unicode `White_Space` on ASCII (includes `0x0b`, unlike `is_ascii_whitespace`).
            (matches!(b, b'\t'..=b'\r' | b' '), b == b'>', b == fence_ch)
        } else {
            let ch = text[i..].chars().next()?;
            i += ch.len_utf8();
            (ch.is_whitespace(), false, false)
        };
        state = match state {
            LineState::Lead if is_ws || is_quote => LineState::Lead,
            LineState::Lead if is_fence => LineState::Fence(1),
            LineState::Fence(n) if is_fence => LineState::Fence(n.saturating_add(1)),
            LineState::Fence(n) if n >= fence_len && is_ws => LineState::Trail,
            LineState::Trail if is_ws => LineState::Trail,
            _ => LineState::Body,
        };
    }
    (!may_close(state, fence_len)).then_some(state)
}

/// Whether `src` begins at byte 0 with an unindented CommonMark fenced code block containing no
/// `\r` and no potential closing fence line, so `Tail::Code` holds without running `probe_doc_tail`.
pub(in crate::markdown) fn is_unclosed_top_level_fence(src: &str) -> bool {
    let bytes = src.as_bytes();
    let Some((ch, fence_len, body_start, _)) = parse_open_fence_header(bytes) else { return false; };
    !bytes[body_start..].contains(&b'\r') && advance_line_state(LineState::Lead, &src[body_start..], ch, fence_len).is_some()
}

fn match_tail(parsed: &Parsed, fence_start: usize, body_start: usize, visible_len: usize) -> Option<(CodeKind, &str)> {
    let (blocks, sources, _, starts, maps) = &parsed.doc;
    if blocks.is_empty() || blocks.len() != maps.len() || parsed.meta.len() != blocks.len() || starts.last() != Some(&fence_start) { return None; }
    let (kind, code, map) = match (blocks.last()?, maps.last()?) {
        (Block::Code(s), BlockMap::Code(m)) => (CodeKind::Code, s.as_str(), m),
        (Block::Diff(s), BlockMap::Diff { open: true, map: m }) => (CodeKind::Diff, s.as_str(), m),
        (Block::Mermaid(s), BlockMap::Code(m)) => (CodeKind::Mermaid, s.as_str(), m),
        _ => return None,
    };
    if code.len() != visible_len || !map.1.is_empty() { return None; }
    let map_ok = if visible_len == 0 { map.0.is_empty() } else {
        matches!(map.0.as_slice(), [e] if e.src_start as usize == body_start
            && e.src_end as usize == body_start + visible_len && e.out_start == 0 && e.out_end as usize == visible_len)
    };
    if !map_ok || (!matches!(kind, CodeKind::Diff) && !sources.last().is_some_and(|s| s.open && s.verbatim && s.len == visible_len)) { return None; }
    Some((kind, code))
}

/// Builds an [`OpenCodeTail`] cursor when `parsed` ends in an eligible open top-level fence.
pub(super) fn detect_code_tail(src: &str, parsed: &Parsed, allow: bool) -> Option<OpenCodeTail> {
    if !allow || parsed.has_ref_def || parsed.edited || !parsed.eof_scan.in_fence() { return None; }
    let (blocks, sources, _, starts, _) = &parsed.doc;
    let (&fence_start, last_cut, bytes) = (starts.last()?, parsed.cuts.last()?, src.as_bytes());
    if blocks.is_empty() || last_cut.at != fence_start || last_cut.blocks != blocks.len() - 1
        || last_cut.list_items.is_some() || fence_start >= bytes.len() || u32::try_from(bytes.len()).is_err() { return None; }
    let (fence_ch, fence_len, rel_body, has_nl) = parse_open_fence_header(&bytes[fence_start..])?;
    if !has_nl { return None; }
    let (body_start, body) = (fence_start + rel_body, &bytes[fence_start + rel_body..]);
    if has_cr_or_nul(body) { return None; }
    let stripped_nl = body.last() == Some(&b'\n');
    let visible_len = body.len() - usize::from(stripped_nl);
    let (kind, code) = match_tail(parsed, fence_start, body_start, visible_len)?;
    if code.as_bytes() != &body[..visible_len] { return None; }
    let src_ok = if matches!(kind, CodeKind::Diff) { sources.len() == last_cut.sources } else {
        sources.len() == last_cut.sources + 1 && sources.last()?.coloured == coloured_len(parsed.last_nl, body_start, visible_len, stripped_nl)
    };
    if !src_ok { return None; }
    let line_start = parsed.last_nl.map_or(body_start, |nl| (nl + 1).max(body_start));
    let line_state = advance_line_state(LineState::Lead, &src[line_start..], fence_ch, fence_len)?;
    let mut hasher = kind.seed_hasher();
    hasher.write(code.as_bytes());
    Some(OpenCodeTail { fence_start, body_start, fence_ch, fence_len, kind, stripped_nl, line_state, hasher })
}

/// Checks whether appending `src[base_len..]` stays inside `open` without `\r`, `\0`, or closing.
pub(super) fn plan_code_tail(base: &Parsed, base_len: usize, src: &str, open: &OpenCodeTail) -> Option<(LineState, ref_def::ScanState)> {
    let bytes = src.as_bytes();
    if base.has_ref_def || base.edited || !base.eof_scan.in_fence() || open.body_start > base_len
        || base_len >= bytes.len() || u32::try_from(bytes.len()).is_err() || !src.is_char_boundary(base_len) { return None; }
    let append_start = base_len.checked_sub(usize::from(open.stripped_nl))?;
    if append_start < open.body_start || (open.stripped_nl && bytes[append_start] != b'\n')
        || match_tail(base, open.fence_start, open.body_start, append_start - open.body_start)?.0 != open.kind { return None; }
    let delta = &src[base_len..];
    if has_cr_or_nul(delta.as_bytes()) { return None; }
    let line_state = advance_line_state(open.line_state, delta, open.fence_ch, open.fence_len)?;
    let (eof_scan, may_have_ref_def) = ref_def::scan_from(base.eof_scan, delta.as_bytes());
    (!may_have_ref_def && eof_scan.in_fence()).then_some((line_state, eof_scan))
}

/// Extends `base`'s trailing open fenced code block in place (when uniquely owned) in `O(|delta|)`.
pub(super) fn extend_code_tail_owned(
    base: Parsed, base_len: usize, mut open: OpenCodeTail, line_state: LineState, eof_scan: ref_def::ScanState, src: &str,
) -> Option<(Parsed, OpenCodeTail)> {
    let bytes = src.as_bytes();
    let append_start = base_len.checked_sub(usize::from(open.stripped_nl))?;
    let next_stripped_nl = bytes.last() == Some(&b'\n');
    let append_end = bytes.len().checked_sub(usize::from(next_stripped_nl))?;
    if append_start > append_end || append_start < open.body_start { return None; }
    let (added, new_len) = (&src[append_start..append_end], append_end - open.body_start);
    let next_last_nl = last_newline_after(bytes, base_len, base.last_nl);
    let Parsed { doc: (blocks_rc, sources_rc, tasks, starts, maps_rc), cuts, meta: meta_rc, chunks, ast_bytes, meta_bytes, table_tail, .. } = base;
    let last_idx = blocks_rc.len().checked_sub(1)?;
    let (mut blocks, blocks_cloned) = rc_into_vec(blocks_rc);
    let (Block::Code(s) | Block::Diff(s) | Block::Mermaid(s)) = blocks.get_mut(last_idx)? else { return None; };
    let old_code_cap = s.capacity();
    if !added.is_empty() { s.push_str(added); }
    let new_code_cap = s.capacity();
    let (mut maps, maps_cloned) = rc_into_vec(maps_rc);
    let (BlockMap::Code(m) | BlockMap::Diff { open: true, map: m }) = maps.get_mut(last_idx)? else { return None; };
    let old_map_bytes = m.heap_bytes();
    if new_len > 0 {
        if let Some(e) = m.0.first_mut() { (e.src_end, e.out_end) = (u32::try_from(append_end).ok()?, u32::try_from(new_len).ok()?); }
        else { m.push(open.body_start..append_end, 0..new_len); }
    }
    let new_map_bytes = m.heap_bytes();
    let sources = if matches!(open.kind, CodeKind::Diff) { sources_rc } else {
        let (mut srcs, _) = rc_into_vec(sources_rc);
        let s = srcs.last_mut()?;
        (s.len, s.coloured) = (new_len, coloured_len(next_last_nl, open.body_start, new_len, next_stripped_nl));
        Rc::new(srcs)
    };
    if !added.is_empty() { open.hasher.write(added.as_bytes()); }
    let mut final_h = open.hasher.clone();
    final_h.write_u8(0xff);
    let digest = final_h.finish128();
    let (mut meta, _) = rc_into_vec(meta_rc);
    let slot = meta.get_mut(last_idx)?;
    if let Some(pb) = Rc::get_mut(slot) { pb.digest = digest; } else {
        let mut fresh = open.kind.empty_pre_block();
        Rc::get_mut(&mut fresh)?.digest = digest;
        *slot = fresh;
    }
    let ast_bytes = if blocks_cloned || maps_cloned { bytes::doc_ast_bytes(&blocks, &maps, &sources) }
        else { ast_bytes.saturating_sub(old_code_cap + old_map_bytes) + new_code_cap + new_map_bytes };
    (open.stripped_nl, open.line_state) = (next_stripped_nl, line_state);
    #[cfg(test)]
    PARSES.with(|p| p.set((p.get().0, p.get().1 + 1)));
    #[cfg(test)]
    REPARSED_BLOCKS.with(|n| n.set(n.get() + 1));
    Some((Parsed {
        doc: (Rc::new(blocks), sources, tasks, starts, Rc::new(maps)), cuts, meta: Rc::new(meta), chunks,
        ast_bytes, meta_bytes, has_ref_def: false, edited: false, eof_scan, last_nl: next_last_nl, eof_deep_tail: None, table_tail,
    }, open))
}
