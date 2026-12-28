//! Minimal `<details>` / `<summary>` HTML tag scanner for [`super::super::Dialect::details`].
//!
//! Only `<details>`, `</details>`, `<summary>`, and `</summary>` are recognised; all other raw
//! HTML continues to be dropped (or drawn literally when `html_as_text` is also enabled).
//! A non-empty `<summary>` is parsed as inline Markdown and stored as the first child
//! (`Block::Para`) of the enclosing `Block::Quote` so search, `Rendered`, source maps,
//! highlights, selection, and copy treat it as part of the document's text.

use std::ops::Range;

use super::super::{Block, Dialect, Inline, Options};
use super::builder::{Builder, Container, MAX_ELEMENT_DEPTH};
use super::footnote::FootnoteNumbers;
use super::map::{BlockMap, DetailsMeta, QuoteMeta, SpanMap};
use super::{Walk, math, parser_ext};

/// Neutral prefix keeping a summary's leading `#`, `-`, `1.`, `>`, `---`, or raw HTML tag inline
/// inside a single paragraph during sub-parsing.
const INLINE_PREFIX: &str = "x ";

#[derive(Clone, Debug)]
struct RawPiece {
    raw_start: usize,
    raw_end: usize,
    src_start: usize,
    src_end: usize,
}

/// Raw Markdown collected inside a `<summary>` from `Event::Html`, paired with byte ranges back to
/// the original document source.
#[derive(Debug, Default)]
pub(super) struct RawSummary {
    text: String,
    pieces: Vec<RawPiece>,
}

impl RawSummary {
    pub(super) fn push(&mut self, seg: &str, src_range: Range<usize>) {
        if seg.is_empty() {
            return;
        }
        let raw_start = self.text.len();
        self.text.push_str(seg);
        let raw_end = self.text.len();
        let linear = raw_end - raw_start == src_range.len();
        if let Some(last) = self.pieces.last_mut()
            && linear
            && last.raw_end == raw_start
            && last.src_end == src_range.start
            && last.raw_end - last.raw_start == last.src_end - last.src_start
        {
            last.raw_end = raw_end;
            last.src_end = src_range.end;
            return;
        }
        self.pieces.push(RawPiece {
            raw_start,
            raw_end,
            src_start: src_range.start,
            src_end: src_range.end,
        });
    }
}

/// Active `<summary>` capture state while scanning a `<details>` block.
pub(super) enum SummaryBuf {
    /// Opened inside an `Event::Html` block; parsed as inline Markdown when closed.
    Raw(RawSummary),
    /// Opened by `Event::InlineHtml`; inline Markdown events write directly into `Builder::inline`.
    Inline,
}

enum TagKind {
    OpenDetails { open_attr: bool },
    CloseDetails,
    OpenSummary,
    CloseSummary,
    Other,
}

fn has_open_attr(attrs: &str) -> bool {
    let bytes = attrs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'/' {
            i += 1;
        }
        let name = &attrs[start..i];
        if name.eq_ignore_ascii_case("open") {
            return true;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
            }
        } else if i == start {
            i += 1;
        }
    }
    false
}

fn classify_tag(inner: &str) -> TagKind {
    let trimmed = inner.trim();
    if let Some(rest) = trimmed.strip_prefix('/') {
        let name = rest.trim();
        if name.eq_ignore_ascii_case("details") {
            return TagKind::CloseDetails;
        }
        if name.eq_ignore_ascii_case("summary") {
            return TagKind::CloseSummary;
        }
        return TagKind::Other;
    }
    if trimmed.ends_with('/') {
        return TagKind::Other;
    }
    let name_end = trimmed.find(|c: char| c.is_ascii_whitespace()).unwrap_or(trimmed.len());
    let (name, attrs) = trimmed.split_at(name_end);
    if name.eq_ignore_ascii_case("details") {
        TagKind::OpenDetails { open_attr: has_open_attr(attrs) }
    } else if name.eq_ignore_ascii_case("summary") {
        TagKind::OpenSummary
    } else {
        TagKind::Other
    }
}

fn find_tag_end(s: &str, from: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = from;
    let mut quote = 0u8;
    while i < bytes.len() {
        let ch = bytes[i];
        if quote != 0 {
            if ch == quote {
                quote = 0;
            }
        } else if ch == b'"' || ch == b'\'' {
            quote = ch;
        } else if ch == b'>' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn contains_details_or_summary_tag(html: &str) -> bool {
    let mut pos = 0;
    while let Some(rel) = html[pos..].find('<') {
        let lt = pos + rel;
        let Some(gt) = find_tag_end(html, lt + 1) else { break };
        if !matches!(classify_tag(&html[lt + 1..gt]), TagKind::Other) {
            return true;
        }
        pos = gt + 1;
    }
    false
}

/// Processes a raw HTML chunk when `dialect.details` is enabled. Returns `true` when the chunk
/// carried a `<details>`/`<summary>` tag or fed an active raw `<summary>`.
pub(super) fn handle_html(
    b: &mut Builder,
    src: &str,
    html: &str,
    range: &Range<usize>,
    is_inline: bool,
    dialect: Dialect,
    footnotes: Option<&FootnoteNumbers>,
) -> bool {
    let in_raw = matches!(b.in_summary, Some(SummaryBuf::Raw(_)));
    if !in_raw && !contains_details_or_summary_tag(html) {
        return false;
    }
    let mut pos = 0;
    while pos < html.len() {
        let Some(rel) = html[pos..].find('<') else {
            push_segment(b, src, html, range, pos..html.len());
            break;
        };
        let lt = pos + rel;
        if lt > pos {
            push_segment(b, src, html, range, pos..lt);
        }
        let Some(gt) = find_tag_end(html, lt + 1) else {
            push_segment(b, src, html, range, lt..html.len());
            break;
        };
        match classify_tag(&html[lt + 1..gt]) {
            TagKind::OpenDetails { open_attr } => {
                finish_summary(b, src, dialect, footnotes);
                b.flush_inline();
                if b.depth() + 2 <= MAX_ELEMENT_DEPTH && b.layout_fits(2) {
                    let index = b.next_details;
                    b.next_details += 1;
                    let meta = QuoteMeta::Details(Box::new(DetailsMeta {
                        index,
                        has_summary: false,
                        open_attr,
                        unclosed: false,
                    }));
                    b.stack.push((Container::Quote(meta), Vec::new(), Vec::new()));
                }
            }
            TagKind::OpenSummary => {
                let wants_summary = b.in_summary.is_none()
                    && matches!(
                        b.stack.last(),
                        Some((Container::Quote(QuoteMeta::Details(d)), _, _)) if !d.has_summary
                    );
                if wants_summary {
                    b.flush_inline();
                    b.in_summary = Some(if is_inline {
                        SummaryBuf::Inline
                    } else {
                        SummaryBuf::Raw(RawSummary::default())
                    });
                }
            }
            TagKind::CloseSummary => finish_summary(b, src, dialect, footnotes),
            TagKind::CloseDetails => {
                finish_summary(b, src, dialect, footnotes);
                b.flush_inline();
                if matches!(b.stack.last(), Some((Container::Quote(QuoteMeta::Details(_)), _, _))) {
                    b.pop_container();
                }
            }
            TagKind::Other => {
                // Keep inner `<...>` (autolinks, `<br>`, or inline HTML) for the inline sub-parse
                // so `<summary>` treats them just like a paragraph.
                if let Some(SummaryBuf::Raw(raw)) = b.in_summary.as_mut() {
                    push_html_slice(raw, src, html, range, lt..gt + 1);
                }
            }
        }
        pos = gt + 1;
    }
    true
}

fn push_html_slice(
    raw: &mut RawSummary,
    src: &str,
    html: &str,
    html_range: &Range<usize>,
    seg_range: Range<usize>,
) {
    let seg = &html[seg_range.clone()];
    if seg.is_empty() {
        return;
    }
    if src.get(html_range.clone()) == Some(html) {
        raw.push(seg, html_range.start + seg_range.start..html_range.start + seg_range.end);
        return;
    }
    // Inside a container (such as a block quote), `rune-markdown` strips line prefixes from `html`
    // while `html_range` spans the original source bytes; align line by line inside `html_range`.
    if let Some(hay) = src.get(html_range.clone()) {
        let mut cursor = 0usize;
        let mut html_pos = 0usize;
        let mut mapped_any = false;
        for line in html.split_inclusive('\n') {
            let line_end = html_pos + line.len();
            let found = hay[cursor..].find(line).map(|rel| cursor + rel);
            if let Some(at) = found {
                let ov_start = seg_range.start.max(html_pos);
                let ov_end = seg_range.end.min(line_end);
                if ov_start < ov_end {
                    let s0 = html_range.start + at + (ov_start - html_pos);
                    let s1 = html_range.start + at + (ov_end - html_pos);
                    raw.push(&html[ov_start..ov_end], s0..s1);
                    mapped_any = true;
                }
                cursor = at + line.len();
            } else if seg_range.start < line_end && seg_range.end > html_pos {
                let ov_start = seg_range.start.max(html_pos);
                let ov_end = seg_range.end.min(line_end);
                raw.push(&html[ov_start..ov_end], html_range.clone());
                mapped_any = true;
            }
            html_pos = line_end;
            if html_pos >= seg_range.end {
                break;
            }
        }
        if mapped_any {
            return;
        }
    }
    raw.push(seg, html_range.clone());
}

fn push_segment(b: &mut Builder, src: &str, html: &str, html_range: &Range<usize>, seg_range: Range<usize>) {
    if let Some(SummaryBuf::Raw(raw)) = b.in_summary.as_mut() {
        push_html_slice(raw, src, html, html_range, seg_range);
        return;
    }
    let trimmed = html[seg_range].trim();
    if !trimmed.is_empty()
        && matches!(b.stack.last(), Some((Container::Quote(QuoteMeta::Details(_)), _, _)))
    {
        let inl = b.inline();
        if !inl.1.text.is_empty() {
            inl.1.text.push(' ');
        }
        inl.1.text.push_str(trimmed);
    }
}

/// Drops `cut` leading bytes from `inl.text` and shifts spans, links, and `map` output ranges.
fn strip_inline_out_prefix(inl: &mut Inline, map: &mut SpanMap, cut: usize) {
    if cut == 0 {
        return;
    }
    inl.text.drain(..cut);
    let cut_u32 = u32::try_from(cut).unwrap_or(u32::MAX);
    inl.spans.retain_mut(|s| {
        if s.1 <= cut_u32 {
            return false;
        }
        s.0 = s.0.saturating_sub(cut_u32);
        s.1 -= cut_u32;
        s.0 < s.1
    });
    inl.links.retain_mut(|l| {
        if l.1 <= cut {
            return false;
        }
        l.0 = l.0.saturating_sub(cut);
        l.1 -= cut;
        l.0 < l.1
    });
    map.0.retain_mut(|e| {
        if e.out_end <= cut_u32 {
            return false;
        }
        if e.out_start < cut_u32 {
            let drop = cut_u32 - e.out_start;
            if e.src_len() == e.out_len() {
                e.src_start = e.src_start.saturating_add(drop);
            }
            e.out_start = 0;
        } else {
            e.out_start -= cut_u32;
        }
        e.out_end -= cut_u32;
        e.src_start < e.src_end && e.out_start < e.out_end
    });
    if !map.1.is_empty() {
        let kept: Vec<(u32, u32)> = map
            .1
            .iter()
            .filter_map(|&(a, b)| {
                if b <= cut_u32 {
                    return None;
                }
                let a = a.saturating_sub(cut_u32);
                let b = b - cut_u32;
                (a < b).then_some((a, b))
            })
            .collect();
        map.1 = kept.into_boxed_slice();
    }
}

/// Trims leading ASCII whitespace only, preserving `U+202F` inline-code padding.
fn trim_leading_ascii_ws(inl: &mut Inline, map: &mut SpanMap) {
    let lead = inl.text.len() - inl.text.trim_start_matches([' ', '\t', '\r', '\n']).len();
    if lead > 0 {
        strip_inline_out_prefix(inl, map, lead);
    }
}

fn remap_span_map(
    map: &SpanMap,
    pieces: &[RawPiece],
    lead: usize,
    pfx: usize,
    orig_src: &str,
    out_text: &str,
) -> SpanMap {
    let mut out = SpanMap::default();
    let orig_bytes = orig_src.as_bytes();
    let out_bytes = out_text.as_bytes();
    for e in &map.0 {
        let r_start = (e.src_start as usize).saturating_sub(pfx) + lead;
        let r_end = (e.src_end as usize).saturating_sub(pfx) + lead;
        if r_start >= r_end {
            continue;
        }
        let o_start = e.out_start as usize;
        let o_end = e.out_end as usize;
        let first = pieces.partition_point(|p| p.raw_end <= r_start);
        if r_end - r_start == o_end - o_start {
            let mut all_linear = true;
            let mut covered = r_start;
            for p in &pieces[first..] {
                if p.raw_start >= r_end {
                    break;
                }
                let next = p.raw_end.min(r_end);
                if p.raw_start > covered
                    || p.raw_end - p.raw_start != p.src_end - p.src_start
                    || !out_text.is_char_boundary(o_start + (next - r_start))
                {
                    all_linear = false;
                    break;
                }
                covered = next;
            }
            if all_linear && covered == r_end {
                for p in &pieces[first..] {
                    if p.raw_start >= r_end {
                        break;
                    }
                    let a = r_start.max(p.raw_start);
                    let b = r_end.min(p.raw_end);
                    let s0 = p.src_start + (a - p.raw_start);
                    let s1 = p.src_start + (b - p.raw_start);
                    let o0 = o_start + (a - r_start);
                    let o1 = o_start + (b - r_start);
                    out.push_checked(s0..s1, o0..o1, orig_bytes, out_bytes);
                }
                continue;
            }
        }
        let mut s_min: Option<usize> = None;
        let mut s_max = 0usize;
        for p in &pieces[first..] {
            if p.raw_start >= r_end {
                break;
            }
            let a = r_start.max(p.raw_start);
            let b = r_end.min(p.raw_end);
            let (s0, s1) = if p.raw_end - p.raw_start == p.src_end - p.src_start {
                (p.src_start + (a - p.raw_start), p.src_start + (b - p.raw_start))
            } else {
                (p.src_start, p.src_end)
            };
            s_min = Some(s_min.map_or(s0, |m| m.min(s0)));
            s_max = s_max.max(s1);
        }
        if let Some(s0) = s_min && s0 < s_max {
            out.push_checked(s0..s_max, o_start..o_end, orig_bytes, out_bytes);
        }
    }
    out.1 = map.1.clone();
    out
}

fn parse_raw_summary(
    raw: &RawSummary,
    orig_src: &str,
    dialect: Dialect,
    footnotes: Option<&FootnoteNumbers>,
) -> Option<(Inline, SpanMap)> {
    let trimmed_start = raw.text.trim_start();
    let lead = raw.text.len() - trimmed_start.len();
    let trimmed = trimmed_start.trim_end();
    if trimmed.is_empty() {
        return None;
    }
    let mut buf = String::with_capacity(INLINE_PREFIX.len() + trimmed.len());
    buf.push_str(INLINE_PREFIX);
    buf.push_str(trimmed);

    let sub_dialect = Dialect { details: false, alerts: false, ..dialect };
    let mut opts = Options::ENABLE_STRIKETHROUGH;
    if sub_dialect.footnotes {
        opts |= Options::ENABLE_FOOTNOTES;
    }
    let (parse_src, mut math) = math::Math::prepare(&buf, opts, sub_dialect.math_allow_suffix);
    let parse_src: &str = &parse_src;
    let mut sub = Builder::new(sub_dialect.autolink, sub_dialect.autolink_code);
    sub.keep_inline_images = true;
    {
        let mut walk = Walk::new(&mut sub, &mut math, &buf, parse_src, sub_dialect, footnotes);
        for (ev, range) in parser_ext(parse_src, opts).into_offset_iter() {
            walk.step(ev, range, false);
        }
        walk.finish_to_depth(1, buf.len());
    }
    let (_, blocks, maps) = sub.stack.pop()?;
    if blocks.len() == 1
        && let (Some(Block::Para(mut inl)), Some(BlockMap::Inline(mut map))) =
            (blocks.into_iter().next(), maps.into_iter().next())
    {
        let pfx = INLINE_PREFIX.len();
        if inl.text.len() <= pfx || !inl.text.starts_with(INLINE_PREFIX) {
            return None;
        }
        strip_inline_out_prefix(&mut inl, &mut map, pfx);
        trim_leading_ascii_ws(&mut inl, &mut map);
        if inl.text.is_empty() {
            return None;
        }
        let remapped = remap_span_map(&map, &raw.pieces, lead, pfx, orig_src, &inl.text);
        return Some((inl, remapped));
    }
    // A multi-line summary whose continuation started a second block: keep its words verbatim.
    let mut plain_map = SpanMap::default();
    plain_map.push(0..trimmed.len(), 0..trimmed.len());
    let remapped = remap_span_map(&plain_map, &raw.pieces, lead, 0, orig_src, trimmed);
    Some((Inline { text: trimmed.to_owned(), ..Inline::default() }, remapped))
}

/// Flushes an active `<summary>` into the enclosing `<details>` container as its first child
/// (`Block::Para`), if non-empty.
pub(super) fn finish_summary(
    b: &mut Builder,
    src: &str,
    dialect: Dialect,
    footnotes: Option<&FootnoteNumbers>,
) {
    let Some(state) = b.in_summary.take() else {
        return;
    };
    match state {
        SummaryBuf::Raw(raw) => {
            let wants = matches!(
                b.stack.last(),
                Some((Container::Quote(QuoteMeta::Details(d)), _, _)) if !d.has_summary
            );
            if !wants {
                return;
            }
            if let Some((inl, map)) = parse_raw_summary(&raw, src, dialect, footnotes)
                && let Some((Container::Quote(QuoteMeta::Details(d)), blocks, maps)) = b.stack.last_mut()
            {
                blocks.insert(0, Block::Para(inl));
                maps.insert(0, BlockMap::Inline(map));
                d.has_summary = true;
            }
        }
        SummaryBuf::Inline => {
            let Some((Container::Quote(QuoteMeta::Details(d)), blocks, _)) = b.stack.last() else {
                return;
            };
            if d.has_summary {
                return;
            }
            let before = blocks.len();
            b.flush_inline();
            if let Some((Container::Quote(QuoteMeta::Details(d)), blocks, maps)) = b.stack.last_mut()
                && blocks.len() == before + 1
                && matches!(blocks.last(), Some(Block::Para(_)))
                && let (Some(mut blk), Some(mut map)) = (blocks.pop(), maps.pop())
                && let (Block::Para(inl), BlockMap::Inline(m)) = (&mut blk, &mut map)
            {
                trim_leading_ascii_ws(inl, m);
                if !inl.text.is_empty() {
                    blocks.insert(0, blk);
                    maps.insert(0, map);
                    d.has_summary = true;
                }
            }
        }
    }
}

/// Closes any unclosed `<details>` containers sitting directly on top of `b.stack` before an
/// enclosing Markdown container (block quote, list item, or list) pops.
pub(super) fn close_open_details(
    b: &mut Builder,
    src: &str,
    dialect: Dialect,
    footnotes: Option<&FootnoteNumbers>,
) {
    finish_summary(b, src, dialect, footnotes);
    while matches!(b.stack.last(), Some((Container::Quote(QuoteMeta::Details(_)), _, _))) {
        b.pop_container();
    }
}
