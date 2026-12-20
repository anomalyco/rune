//! Iterative, linear-time CommonMark and GFM inline parser.

mod delim;
mod emit;
mod links;
mod scan;
pub(crate) mod segmap;

use alloc::borrow::Cow;
use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use crate::blocks::{SpanLine, split_lines};
use crate::blocks::table::TableCellSlice;
use crate::entities::decode_entity;
use crate::event::{Event, LinkType, ReferenceDefinitions, Tag, TagEnd};
use crate::options::Options;
use crate::util::{is_space_or_tab, normalize_label};

use delim::{DelimList, DelimStack, DelimTagNode, flanking_flags};
use emit::emit_tokens;
pub(crate) use links::is_valid_raw_label;
use links::{extract_footnote_label, parse_inline_link, parse_link_label};
use scan::{BacktickIndex, FailCache, scan_autolink, scan_inline_html, scan_math};
use segmap::{SegMap, SegScratch};

/// Document context shared across every inline parse call.
pub(crate) struct InlineCtx<'a, 'b> {
    pub(crate) options: Options,
    pub(crate) refdefs: &'b ReferenceDefinitions<'a>,
    pub(crate) footnotes: &'b BTreeSet<String>,
    /// Remaining byte budget for cloning owned (escaped/multi-line) reference-link
    /// destinations and titles; zero-copy `Cow::Borrowed` entries consume zero budget.
    pub(crate) ref_budget: usize,
}

impl<'a> InlineCtx<'a, '_> {
    fn resolve_ref(&mut self, key: &str) -> Option<(Cow<'a, str>, Cow<'a, str>)> {
        let def = self.refdefs.get_normalized(key)?;
        let owned_dest = match &def.dest {
            Cow::Borrowed(_) => 0,
            Cow::Owned(s) => s.len(),
        };
        let owned_title = match &def.title {
            Some(Cow::Owned(s)) => s.len(),
            _ => 0,
        };
        let cost = owned_dest.saturating_add(owned_title);
        if cost > self.ref_budget {
            return None;
        }
        self.ref_budget -= cost;
        Some((
            def.dest.clone(),
            def.title.clone().unwrap_or(Cow::Borrowed("")),
        ))
    }
}

enum Tok {
    Text(Range<usize>),
    /// Unmodified slice emitted verbatim without bare-URL or smart-punctuation rewriting
    /// (used for backslash-escaped ASCII punctuation and angle-bracket autolinks).
    RawText(Range<usize>),
    TextOwned(usize, Range<usize>),
    Code(usize, Range<usize>),
    InlineMath(usize, Range<usize>),
    DisplayMath(usize, Range<usize>),
    InlineHtml(usize, Range<usize>),
    FootnoteRef(usize, Range<usize>),
    SoftBreak(Range<usize>),
    HardBreak(Range<usize>),
    Delim {
        rem_start: usize,
        rem_end: usize,
        after_open: DelimList,
        before_close: DelimList,
    },
    Bracket {
        buf_start: usize,
        buf_end: usize,
    },
    Start(usize, Range<usize>, Range<usize>),
    End(TagEnd, Range<usize>, Range<usize>),
}

const _: () = assert!(core::mem::size_of::<DelimList>() == 8);
const _: () = assert!(core::mem::size_of::<Tok>() <= 48);
const _: () = assert!(!core::mem::needs_drop::<Tok>());

#[derive(Clone, Copy)]
struct BracketEntry {
    id: usize,
    tok_idx: usize,
    delim_bottom: Option<usize>,
    buf_start: usize,
    buf_end: usize,
    is_image: bool,
}

/// Reusable per-document scratch buffers and lazily reset caches for inline parsing.
///
/// `start_tags` and `strings` borrow only from the document source `src: &'a str` (never from
/// `segs`), so splitting `segs` and `parse` lets `SegMap` borrow `segs` while `parse_segmap`
/// mutably reuses `parse` with zero `unsafe`.
#[derive(Default)]
pub(crate) struct InlineScratch<'a> {
    segs: SegScratch,
    parse: ParseScratch<'a>,
}

#[derive(Default)]
struct ParseScratch<'a> {
    toks: Vec<Tok>,
    start_tags: Vec<Tag<'a>>,
    strings: Vec<Cow<'a, str>>,
    delim_tags: Vec<DelimTagNode>,
    delims: DelimStack,
    brackets: Vec<BracketEntry>,
    open_kept: Vec<bool>,
    /// Lazily initialized on the first `` ` `` in the document to avoid zeroing the 512-byte
    /// inline cursor arrays when no backticks appear.
    backticks: Option<BacktickIndex>,
    backticks_dirty: bool,
    cache: FailCache,
    cache_dirty: bool,
}

impl ParseScratch<'_> {
    #[inline]
    fn clear(&mut self) {
        self.toks.clear();
        self.start_tags.clear();
        self.strings.clear();
        self.delim_tags.clear();
        self.delims.clear();
        self.brackets.clear();
        self.open_kept.clear();
        if self.backticks_dirty {
            if let Some(backticks) = &mut self.backticks {
                backticks.clear();
            }
            self.backticks_dirty = false;
        }
        if self.cache_dirty {
            self.cache.clear();
            self.cache_dirty = false;
        }
    }
}

const TRIG_ALWAYS: u8 = 1 << 0;
const TRIG_STRIKE: u8 = 1 << 1;
const TRIG_MATH: u8 = 1 << 2;
const TRIG_AUTOLINK: u8 = 1 << 3;
const TRIG_SMART: u8 = 1 << 4;

/// Conservative per-byte mask of bytes that can alter a contiguous inline slice in
/// `parse_segmap`, `emit::emit_plain`, `emit::emit_text_segment`, or `util::replace_nul`.
///
/// Non-ASCII UTF-8 bytes (`0x80..=0xFF`) never trigger inline parsing, bare-URL detection,
/// smart punctuation, or NUL replacement, so they stay `0`.
const PLAIN_TRIGGERS: [u8; 256] = {
    let mut t = [0u8; 256];
    let always = b"\0\n!&*<[\\]_`";
    let mut i = 0;
    while i < always.len() {
        t[always[i] as usize] |= TRIG_ALWAYS;
        i += 1;
    }
    t[b'~' as usize] |= TRIG_STRIKE;
    t[b'$' as usize] |= TRIG_MATH;
    // Every `scan::scan_bare_url` match (`http://`, `https://`, `www.`) requires at least one
    // `.` (both `www.` itself and `scan_gfm_domain`'s `seg_count >= 2` check). Keep this in
    // sync with `emit::emit_plain` and `scan::scan_bare_url` if email or other scheme
    // autolinks are added.
    t[b'.' as usize] |= TRIG_AUTOLINK;
    // `emit::emit_text_segment` rewrites only `...` and `--` runs when smart punctuation is on.
    t[b'.' as usize] |= TRIG_SMART;
    t[b'-' as usize] |= TRIG_SMART;
    t
};

#[inline]
const fn plain_trigger_mask(options: Options) -> u8 {
    let mut mask = TRIG_ALWAYS;
    if options.contains(Options::ENABLE_STRIKETHROUGH) {
        mask |= TRIG_STRIKE;
    }
    if options.contains(Options::ENABLE_MATH) {
        mask |= TRIG_MATH;
    }
    if options.bare_autolinks() {
        mask |= TRIG_AUTOLINK;
    }
    if options.contains(Options::ENABLE_SMART_PUNCTUATION) {
        mask |= TRIG_SMART;
    }
    mask
}

/// Fast path for a single contiguous source slice `src[start..end]`.
///
/// Strips trailing ASCII spaces/tabs to match `parse_segmap`. Returns `None` once handled
/// (either empty/whitespace-only or emitted verbatim as a single borrowed `Event::Text`), or
/// `Some((trimmed_end, first_trigger))` when full inline parsing must proceed starting its
/// trigger scan at relative offset `first_trigger` (with `text_start = 0`).
#[inline]
fn try_emit_plain_slice<'a>(
    src: &'a str,
    start: usize,
    mut end: usize,
    options: Options,
    out: &mut Vec<(Event<'a>, Range<usize>)>,
) -> Option<(usize, usize)> {
    let bytes = src.as_bytes();
    while end > start && is_space_or_tab(bytes[end - 1]) {
        end -= 1;
    }
    if end <= start {
        return None;
    }
    let mask = plain_trigger_mask(options);
    if let Some(rel) = bytes[start..end]
        .iter()
        .position(|&b| PLAIN_TRIGGERS[b as usize] & mask != 0)
    {
        return Some((end, rel));
    }
    out.push((Event::Text(Cow::Borrowed(&src[start..end])), start..end));
    None
}

/// Default byte budget for cloning owned (escaped/multi-line) reference-link destinations and
/// titles during inline parsing.
pub(crate) fn default_ref_budget(len: usize) -> usize {
    len.saturating_mul(16).max(65_536)
}

/// Parses `src` purely as inline content (no block parsing, no reference-definition extraction,
/// and no footnote definitions), splitting lines per CommonMark §2.1 so `\n`, `\r\n`, and `\r`
/// preserve exact UTF-8 byte offsets in `src`.
pub(crate) fn parse_inline<'a>(
    src: &'a str,
    options: Options,
    refdefs: &ReferenceDefinitions<'a>,
) -> Vec<(Event<'a>, Range<usize>)> {
    let mut split = split_lines(src);
    let Some(first) = split.next() else {
        return Vec::new();
    };
    let first = SpanLine {
        start: first.start,
        end: first.content_end,
        nl_end: first.end,
    };
    let mut out = Vec::new();
    let second = split.next();
    let mut single_hit = (0, 0);
    if second.is_none() {
        let Some(hit) = try_emit_plain_slice(src, first.start, first.end, options, &mut out)
        else {
            return out;
        };
        single_hit = hit;
    }
    let footnotes = BTreeSet::new();
    let mut ctx = InlineCtx {
        options,
        refdefs,
        footnotes: &footnotes,
        ref_budget: default_ref_budget(src.len()),
    };
    let mut scratch = InlineScratch::default();
    if let Some(second) = second {
        let mut lines = alloc::vec![
            first,
            SpanLine {
                start: second.start,
                end: second.content_end,
                nl_end: second.end,
            },
        ];
        lines.extend(split.map(|raw| SpanLine {
            start: raw.start,
            end: raw.content_end,
            nl_end: raw.end,
        }));
        parse_lines(src, &lines, &mut ctx, &mut scratch, &mut out);
    } else {
        let segs = SegMap::from_borrowed(src, first.start, single_hit.0);
        parse_segmap(&segs, single_hit.1, &mut ctx, &mut scratch.parse, &mut out);
    }
    out
}

#[inline]
fn parse_contiguous_slice<'a>(
    src: &'a str,
    start: usize,
    end: usize,
    ctx: &mut InlineCtx<'a, '_>,
    scratch: &mut ParseScratch<'a>,
    out: &mut Vec<(Event<'a>, Range<usize>)>,
) {
    if let Some((trimmed_end, scan_start)) =
        try_emit_plain_slice(src, start, end, ctx.options, out)
    {
        let segs = SegMap::from_borrowed(src, start, trimmed_end);
        parse_segmap(&segs, scan_start, ctx, scratch, out);
    }
}

/// Parses inline content across one or more stripped source lines.
pub(crate) fn parse_lines<'a>(
    src: &'a str,
    lines: &[SpanLine],
    ctx: &mut InlineCtx<'a, '_>,
    scratch: &mut InlineScratch<'a>,
    out: &mut Vec<(Event<'a>, Range<usize>)>,
) {
    if lines.is_empty() {
        return;
    }
    if lines.len() == 1 {
        let line = lines[0];
        parse_contiguous_slice(src, line.start, line.end, ctx, &mut scratch.parse, out);
        return;
    }
    let segs = SegMap::from_lines(src, lines, &mut scratch.segs);
    parse_segmap(&segs, 0, ctx, &mut scratch.parse, out);
}

/// Parses inline content of a single GFM table cell (unescaping `\|` per GFM §4.10).
pub(crate) fn parse_table_cell<'a>(
    src: &'a str,
    cell: TableCellSlice,
    ctx: &mut InlineCtx<'a, '_>,
    scratch: &mut InlineScratch<'a>,
    out: &mut Vec<(Event<'a>, Range<usize>)>,
) {
    if cell.start >= cell.end {
        return;
    }
    if !cell.has_escaped_pipe {
        parse_contiguous_slice(src, cell.start, cell.end, ctx, &mut scratch.parse, out);
        return;
    }
    let segs = SegMap::from_table_cell(src, cell.start, cell.end, true, &mut scratch.segs);
    parse_segmap(&segs, 0, ctx, &mut scratch.parse, out);
}

fn parse_segmap<'a>(
    segs: &SegMap<'a, '_>,
    scan_start: usize,
    ctx: &mut InlineCtx<'a, '_>,
    scratch: &mut ParseScratch<'a>,
    out: &mut Vec<(Event<'a>, Range<usize>)>,
) {
    let buf = segs.as_str();
    let bytes = buf.as_bytes();
    let mut end = bytes.len();
    while end > 0 && is_space_or_tab(bytes[end - 1]) {
        end -= 1;
    }
    if end == 0 {
        return;
    }

    let enable_strike = ctx.options.contains(Options::ENABLE_STRIKETHROUGH);
    let enable_math = ctx.options.contains(Options::ENABLE_MATH);
    let enable_smart = ctx.options.contains(Options::ENABLE_SMART_PUNCTUATION);

    scratch.clear();
    let mut next_bracket_id = 1usize;
    let mut min_valid_link_id = 0usize;

    let mut text_start = 0usize;
    let mut i = scan_start;
    while i < end {
        match bytes[i] {
            b'\\' => {
                if i + 1 < end && bytes[i + 1] == b'\n' {
                    flush_text(&mut scratch.toks, text_start, i);
                    scratch.toks.push(Tok::HardBreak(segs.span(i, i + 2)));
                    i += 2;
                    while i < end && is_space_or_tab(bytes[i]) {
                        i += 1;
                    }
                    text_start = i;
                } else if i + 1 < end && bytes[i + 1].is_ascii_punctuation() {
                    flush_text(&mut scratch.toks, text_start, i);
                    // Emit just the escaped character verbatim with its own source range.
                    scratch.toks.push(Tok::RawText(i + 1..i + 2));
                    i += 2;
                    text_start = i;
                } else {
                    i += 1;
                }
            }
            b'\n' => {
                flush_text(&mut scratch.toks, text_start, i);
                let trailing = trim_trailing_spaces(&mut scratch.toks, bytes);
                if trailing >= 2 {
                    scratch.toks.push(Tok::HardBreak(segs.span(i - trailing, i + 1)));
                } else {
                    scratch.toks.push(Tok::SoftBreak(segs.span(i, i + 1)));
                }
                i += 1;
                while i < end && is_space_or_tab(bytes[i]) {
                    i += 1;
                }
                text_start = i;
            }
            b'`' => {
                flush_text(&mut scratch.toks, text_start, i);
                let open_start = i;
                while i < end && bytes[i] == b'`' {
                    i += 1;
                }
                let run_len = i - open_start;
                scratch.backticks_dirty = true;
                let bt = scratch.backticks.get_or_insert_with(BacktickIndex::default);
                if let Some((close_start, close_end)) = bt.find_close(&bytes[..end], i, run_len) {
                    let code = normalize_code_span(segs, i, close_start);
                    let idx = push_arena(&mut scratch.strings, code);
                    scratch.toks.push(Tok::Code(idx, segs.span(open_start, close_end)));
                    i = close_end;
                } else {
                    scratch.toks.push(Tok::Text(open_start..i));
                }
                text_start = i;
            }
            ch @ (b'*' | b'_' | b'~') => {
                if ch == b'~' && !enable_strike {
                    i += 1;
                    continue;
                }
                let run_start = i;
                while i < end && bytes[i] == ch {
                    i += 1;
                }
                let run_len = i - run_start;
                if ch == b'~' && run_len > 2 {
                    continue;
                }
                let (can_open, can_close) = flanking_flags(&buf[..end], ch, run_start, i);
                if !can_open && !can_close {
                    continue;
                }
                flush_text(&mut scratch.toks, text_start, run_start);
                let tok_idx = scratch.toks.len();
                scratch.toks.push(Tok::Delim {
                    rem_start: run_start,
                    rem_end: i,
                    after_open: DelimList::EMPTY,
                    before_close: DelimList::EMPTY,
                });
                scratch.delims.push(tok_idx, ch, run_len, can_open, can_close);
                text_start = i;
            }
            b'!' if i + 1 < end && bytes[i + 1] == b'[' => {
                flush_text(&mut scratch.toks, text_start, i);
                let tok_idx = scratch.toks.len();
                scratch.toks.push(Tok::Bracket {
                    buf_start: i,
                    buf_end: i + 2,
                });
                let id = next_bracket_id;
                next_bracket_id += 1;
                scratch.brackets.push(BracketEntry {
                    id,
                    tok_idx,
                    delim_bottom: scratch.delims.tail(),
                    buf_start: i,
                    buf_end: i + 2,
                    is_image: true,
                });
                i += 2;
                text_start = i;
            }
            b'[' => {
                flush_text(&mut scratch.toks, text_start, i);
                let tok_idx = scratch.toks.len();
                scratch.toks.push(Tok::Bracket {
                    buf_start: i,
                    buf_end: i + 1,
                });
                let id = next_bracket_id;
                next_bracket_id += 1;
                scratch.brackets.push(BracketEntry {
                    id,
                    tok_idx,
                    delim_bottom: scratch.delims.tail(),
                    buf_start: i,
                    buf_end: i + 1,
                    is_image: false,
                });
                i += 1;
                text_start = i;
            }
            b']' => {
                flush_text(&mut scratch.toks, text_start, i);
                scratch.cache_dirty = true;
                i = handle_close_bracket(
                    segs, end, i, ctx, scratch, next_bracket_id, &mut min_valid_link_id,
                );
                text_start = i;
            }
            b'<' => {
                scratch.cache_dirty = true;
                if let Some((link_type, in_s, in_e, total_e)) =
                    scan_autolink(&buf[..end], i, &mut scratch.cache)
                {
                    flush_text(&mut scratch.toks, text_start, i);
                    let dest = segs.to_cow(in_s, in_e);
                    let full = segs.span(i, total_e);
                    let tag = Tag::Link {
                        link_type,
                        dest_url: dest,
                        title: Cow::Borrowed(""),
                        id: Cow::Borrowed(""),
                    };
                    let tag_idx = push_arena(&mut scratch.start_tags, tag);
                    scratch.toks.push(Tok::Start(tag_idx, full.clone(), i..in_s));
                    scratch.toks.push(Tok::RawText(in_s..in_e));
                    scratch.toks.push(Tok::End(TagEnd::Link, full, in_e..total_e));
                    min_valid_link_id = next_bracket_id;
                    i = total_e;
                    text_start = i;
                } else if let Some(total_e) = scan_inline_html(&buf[..end], i, &mut scratch.cache) {
                    flush_text(&mut scratch.toks, text_start, i);
                    let idx = push_arena(&mut scratch.strings, segs.to_raw_cow(i, total_e));
                    scratch.toks.push(Tok::InlineHtml(idx, segs.span(i, total_e)));
                    i = total_e;
                    text_start = i;
                } else {
                    i += 1;
                }
            }
            b'&' => {
                if let Some((decoded, len)) = decode_entity(&buf[i..end]) {
                    flush_text(&mut scratch.toks, text_start, i);
                    let idx = push_arena(&mut scratch.strings, decoded.into_cow());
                    scratch.toks.push(Tok::TextOwned(idx, segs.span(i, i + len)));
                    i += len;
                    text_start = i;
                } else {
                    i += 1;
                }
            }
            b'$' if enable_math => {
                scratch.cache_dirty = true;
                if let Some((display, in_s, in_e, total_e)) =
                    scan_math(buf, i, end, &mut scratch.cache)
                {
                    flush_text(&mut scratch.toks, text_start, i);
                    let idx = push_arena(&mut scratch.strings, segs.to_cow(in_s, in_e));
                    let range = segs.span(i, total_e);
                    scratch.toks.push(if display {
                        Tok::DisplayMath(idx, range)
                    } else {
                        Tok::InlineMath(idx, range)
                    });
                    i = total_e;
                    text_start = i;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    flush_text(&mut scratch.toks, text_start, end);
    scratch.delims.process(&mut scratch.toks, &mut scratch.delim_tags, None);
    emit_tokens(scratch, segs, ctx.options.bare_autolinks(), enable_smart, out);
}

#[inline]
fn push_arena<T>(arena: &mut Vec<T>, value: T) -> usize {
    let idx = arena.len();
    arena.push(value);
    idx
}

#[inline]
fn flush_text(toks: &mut Vec<Tok>, start: usize, end: usize) {
    if start < end {
        toks.push(Tok::Text(start..end));
    }
}

fn trim_trailing_spaces(toks: &mut Vec<Tok>, bytes: &[u8]) -> usize {
    let Some(Tok::Text(range)) = toks.last_mut() else {
        return 0;
    };
    let mut spaces = 0usize;
    while range.end > range.start && bytes[range.end - 1] == b' ' {
        range.end -= 1;
        spaces += 1;
    }
    if range.start == range.end {
        toks.pop();
    }
    spaces
}

fn normalize_code_span<'a>(segs: &SegMap<'a, '_>, mut start: usize, mut end: usize) -> Cow<'a, str> {
    let raw = &segs.as_str()[start..end];
    let has_nl = raw.as_bytes().contains(&b'\n');
    let has_nul = raw.as_bytes().contains(&0);
    if !has_nl && !has_nul {
        let bytes = raw.as_bytes();
        if bytes.len() >= 2
            && bytes[0] == b' '
            && bytes[bytes.len() - 1] == b' '
            && !bytes.iter().all(|&b| b == b' ')
        {
            start += 1;
            end -= 1;
        }
        return segs.to_cow(start, end);
    }
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\n' => out.push(' '),
            '\0' => out.push('\u{FFFD}'),
            _ => out.push(ch),
        }
    }
    let bytes = out.as_bytes();
    if bytes.len() >= 2
        && bytes[0] == b' '
        && bytes[bytes.len() - 1] == b' '
        && !bytes.iter().all(|&b| b == b' ')
    {
        out.pop();
        out.remove(0);
    }
    Cow::Owned(out)
}

fn handle_close_bracket<'a>(
    segs: &SegMap<'a, '_>,
    end: usize,
    close_pos: usize,
    ctx: &mut InlineCtx<'a, '_>,
    scratch: &mut ParseScratch<'a>,
    next_bracket_id: usize,
    min_valid_link_id: &mut usize,
) -> usize {
    let Some(bracket) = scratch.brackets.pop() else {
        scratch.toks.push(Tok::Text(close_pos..close_pos + 1));
        return close_pos + 1;
    };
    if !bracket.is_image && bracket.id < *min_valid_link_id {
        scratch.toks.push(Tok::Text(close_pos..close_pos + 1));
        return close_pos + 1;
    }

    let buf = segs.as_str();
    let bytes = buf.as_bytes();
    let after = close_pos + 1;

    // Footnote reference `[^label]` (when enabled, defined, and not followed by `(`).
    if !bracket.is_image
        && ctx.options.contains(Options::ENABLE_FOOTNOTES)
        && bytes.get(after) != Some(&b'(')
    {
        let raw = &buf[bracket.buf_end..close_pos];
        if let Some(label) = extract_footnote_label(raw) {
            if let Some(norm) = normalize_label(label) {
                if ctx.footnotes.contains(&norm) {
                    let cow = segs.to_cow(bracket.buf_end + 1, close_pos);
                    let range = segs.span(bracket.buf_start, after);
                    let idx = push_arena(&mut scratch.strings, cow);
                    scratch.toks[bracket.tok_idx] = Tok::FootnoteRef(idx, range);
                    scratch.toks.truncate(bracket.tok_idx + 1);
                    scratch.delims.remove_above(bracket.delim_bottom);
                    return after;
                }
            }
        }
    }

    let mut matched: Option<(LinkType, Cow<'a, str>, Cow<'a, str>, Cow<'a, str>, usize)> = None;
    if after < end && bytes[after] == b'(' {
        if let Some(pl) = parse_inline_link(buf, after, end, &mut scratch.cache) {
            let dest = segs.unescape_to_cow(pl.dest_start, pl.dest_end);
            let title = if pl.has_title {
                segs.unescape_to_cow(pl.title_start, pl.title_end)
            } else {
                Cow::Borrowed("")
            };
            matched = Some((LinkType::Inline, dest, title, Cow::Borrowed(""), pl.end));
        }
    }

    if matched.is_none() {
        let mut try_shortcut = true;
        if after < end && bytes[after] == b'[' {
            if let Some((ls, le, label_end)) = parse_link_label(buf, after, end, &mut scratch.cache) {
                try_shortcut = false;
                if ls == le {
                    let raw = &buf[bracket.buf_end..close_pos];
                    if is_valid_raw_label(raw) {
                        if let Some(key) = normalize_label(raw) {
                            if let Some((dest, title)) = ctx.resolve_ref(&key) {
                                matched = Some((
                                    LinkType::Collapsed,
                                    dest,
                                    title,
                                    segs.to_cow(bracket.buf_end, close_pos),
                                    label_end,
                                ));
                            }
                        }
                    }
                } else {
                    let raw = &buf[ls..le];
                    if let Some(key) = normalize_label(raw) {
                        if let Some((dest, title)) = ctx.resolve_ref(&key) {
                            matched = Some((
                                LinkType::Reference,
                                dest,
                                title,
                                segs.to_cow(ls, le),
                                label_end,
                            ));
                        }
                    }
                }
            }
        }
        if matched.is_none() && try_shortcut {
            let raw = &buf[bracket.buf_end..close_pos];
            if is_valid_raw_label(raw) {
                if let Some(key) = normalize_label(raw) {
                    if let Some((dest, title)) = ctx.resolve_ref(&key) {
                        matched = Some((
                            LinkType::Shortcut,
                            dest,
                            title,
                            segs.to_cow(bracket.buf_end, close_pos),
                            after,
                        ));
                    }
                }
            }
        }
    }

    let Some((link_type, dest_url, title, id, end_pos)) = matched else {
        scratch.toks.push(Tok::Text(close_pos..after));
        return after;
    };

    scratch.delims.process(&mut scratch.toks, &mut scratch.delim_tags, bracket.delim_bottom);
    scratch.delims.remove_above(bracket.delim_bottom);
    let full = segs.span(bracket.buf_start, end_pos);
    let tag = if bracket.is_image {
        Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        }
    } else {
        Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        }
    };
    let tag_end = tag.to_end();
    let tag_idx = push_arena(&mut scratch.start_tags, tag);
    scratch.toks[bracket.tok_idx] =
        Tok::Start(tag_idx, full.clone(), bracket.buf_start..bracket.buf_end);
    scratch.toks.push(Tok::End(tag_end, full, close_pos..end_pos));
    if !bracket.is_image {
        *min_valid_link_id = next_bracket_id;
    }
    end_pos
}

#[cfg(test)]
mod tests;
