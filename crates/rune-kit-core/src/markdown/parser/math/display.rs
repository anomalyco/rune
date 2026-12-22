use std::borrow::Cow;
use std::ops::Range;

use rune_markdown::{Event, Options, Tag, TagEnd};

use super::DisplayBlock;

/// Container prefix shape of a display equation: `quote_depth` blockquote markers (`>`), up to
/// `pre_quote_indent` columns of list indent before a `>` (for blockquotes nested inside list
/// items), and up to `post_quote_indent` columns of list indent after the last `>`.
#[derive(Clone, Copy)]
struct Prefix {
    quote_depth: usize,
    pre_quote_indent: usize,
    post_quote_indent: usize,
}

enum Cand {
    BlockStart(usize),
    AfterBreak { line_start: usize, prefix: Prefix },
}

impl Cand {
    fn start_pos(&self) -> usize {
        match *self {
            Self::BlockStart(pos) | Self::AfterBreak { line_start: pos, .. } => pos,
        }
    }
}

/// A display-math opener already matched on its opening line, ready to scan for its closer.
struct OpenedCand {
    start_pos: usize,
    line_start: usize,
    line_end: usize,
    next_line: usize,
    limit: usize,
    prefix: Prefix,
    opener: Range<usize>,
    closer: &'static str,
    closer_idx: usize,
}

/// Mutable scan state shared across candidate chains in document order.
#[derive(Default)]
struct MaskState {
    claimed_until: usize,
    // Per closer (`$$`, `$`, `\]`): `(quote_depth, stop)` where no closer exists before `stop`.
    no_close: [(usize, usize); 3],
    masked_ranges: Vec<(Range<usize>, Vec<Range<usize>>)>,
    blocks: Vec<DisplayBlock>,
    open_display_from: Option<usize>,
}

enum ScanBlock {
    Closed { opener: Range<usize>, blanks: Vec<Range<usize>>, body: Vec<Range<usize>>, end: usize },
    Unclosed { stop: usize, at_eof: bool },
    Empty,
}

/// Finds closed multi-line display equations (`$$`, `$`, or `\[` alone on a line through their
/// matching closer) outside code and HTML blocks—including `$$` and `\[` opening immediately after
/// a line break inside a paragraph, Setext heading, or tight list item—and masks each one in-place
/// (same byte length: opener bytes replaced with `a`, body and closer bytes replaced with spaces,
/// keeping container prefixes and line breaks intact) so CommonMark block rules (`=`, `---`, `- `,
/// `> `, `# `) cannot break an equation apart.
pub(super) fn mask_display_blocks<'a>(src: &'a str, opts: Options) -> (Cow<'a, str>, Vec<DisplayBlock>, Option<usize>) {
    if !src.contains(['\n', '\r']) || !(src.contains('$') || src.contains("\\[")) {
        return (Cow::Borrowed(src), Vec::new(), None);
    }
    // Single `parser_ext` walk: when `<` is present, gather `HtmlBlock` ranges alongside matched
    // openers and scan them right after the loop so forward lookahead sees upcoming HTML blocks
    // without parsing `src` a second time.
    let has_lt = src.contains('<');
    let mut html_blocks: Vec<Range<usize>> = Vec::new();
    let mut pending: Vec<OpenedCand> = Vec::new();
    let (mut code, mut item_first, mut link_depth) = (0usize, false, 0usize);
    let mut containers: Vec<(Range<usize>, bool)> = Vec::new();
    let mut block_prefix: Option<Prefix> = None;
    let mut state = MaskState::default();

    for (ev, r) in super::super::parser_ext(src, opts).into_offset_iter() {
        match &ev {
            Event::Start(tag @ (Tag::CodeBlock(_) | Tag::HtmlBlock)) => {
                if has_lt && matches!(tag, Tag::HtmlBlock) {
                    html_blocks.push(r);
                }
                code += 1;
                item_first = false;
                block_prefix = None;
                continue;
            }
            Event::End(TagEnd::CodeBlock | TagEnd::HtmlBlock) => {
                code = code.saturating_sub(1);
                continue;
            }
            _ if code > 0 => continue,
            // A container: a quote, or a list item whose first text may open an equation.
            Event::Start(tag @ (Tag::BlockQuote(_) | Tag::Item)) => {
                item_first = matches!(tag, Tag::Item);
                block_prefix = None;
                containers.push((r, item_first));
                continue;
            }
            Event::End(TagEnd::BlockQuote(_) | TagEnd::Item) => {
                // Items close before the quote holding them, so a quote's end finds this false already.
                item_first = false;
                block_prefix = None;
                containers.pop();
                continue;
            }
            Event::Start(Tag::Link { .. } | Tag::Image { .. }) => {
                if item_first {
                    item_first = false;
                    block_prefix = Some(capture_prefix(src, &containers, r.start));
                }
                link_depth += 1;
                continue;
            }
            Event::End(TagEnd::Link | TagEnd::Image) => {
                link_depth = link_depth.saturating_sub(1);
                continue;
            }
            Event::End(TagEnd::Paragraph | TagEnd::Heading(_)) => {
                block_prefix = None;
                continue;
            }
            _ => {}
        }
        let cand = match &ev {
            Event::Start(Tag::Paragraph | Tag::Heading { .. }) => {
                item_first = false;
                block_prefix = Some(capture_prefix(src, &containers, r.start));
                Some(Cand::BlockStart(r.start))
            }
            Event::Text(_) if item_first => {
                item_first = false;
                let pos = if src[..r.start].ends_with('\\') { r.start - 1 } else { r.start };
                block_prefix = Some(capture_prefix(src, &containers, pos));
                Some(Cand::BlockStart(pos))
            }
            Event::Start(Tag::Emphasis | Tag::Strong | Tag::Strikethrough)
            | Event::Code(_)
            | Event::InlineHtml(_)
            | Event::TaskListMarker(_)
                if item_first =>
            {
                item_first = false;
                block_prefix = Some(capture_prefix(src, &containers, r.start));
                None
            }
            Event::SoftBreak | Event::HardBreak if link_depth == 0 => {
                block_prefix.map(|prefix| Cand::AfterBreak { line_start: r.end, prefix })
            }
            Event::Start(
                Tag::List(_)
                | Tag::Table(_)
                | Tag::TableHead
                | Tag::TableRow
                | Tag::TableCell
                | Tag::FootnoteDefinition(_),
            )
            | Event::Rule => {
                item_first = false;
                block_prefix = None;
                None
            }
            _ => None,
        };
        let Some(cand) = cand else { continue };
        if !has_lt && cand.start_pos() < state.claimed_until {
            continue;
        }
        let limit = containers.last().map_or(src.len(), |(c, _)| c.end);
        let in_item = containers.iter().any(|(_, is_item)| *is_item);
        let quote_depth = containers.iter().filter(|(_, is_item)| !*is_item).count();
        let Some(first) = open_first_cand(src, cand, limit, in_item, quote_depth) else { continue };
        if has_lt {
            pending.push(first);
        } else {
            scan_candidate_chain(src, first, &[], &mut state);
        }
    }
    for first in pending {
        scan_candidate_chain(src, first, &html_blocks, &mut state);
    }

    if state.masked_ranges.is_empty() {
        return (Cow::Borrowed(src), Vec::new(), state.open_display_from);
    }
    let mut bytes = src.as_bytes().to_vec();
    for (opener, blanks) in state.masked_ranges {
        bytes[opener].fill(b'a');
        blanks.into_iter().for_each(|blank| bytes[blank].fill(b' '));
    }
    let Ok(masked) = String::from_utf8(bytes) else {
        return (Cow::Borrowed(src), Vec::new(), state.open_display_from);
    };
    (Cow::Owned(masked), state.blocks, state.open_display_from)
}

/// Matches a candidate's opening line as a display-math opener, returning its resolved bounds.
fn open_first_cand(
    src: &str,
    cand: Cand,
    limit: usize,
    in_item: bool,
    quote_depth: usize,
) -> Option<OpenedCand> {
    match cand {
        Cand::BlockStart(pos) => {
            let line_start = line_start_of(src, pos);
            let (line_end, next_line) = next_line_bounds(src, line_start, limit);
            let (opener, closer, closer_idx) = match_opener(src, pos, line_end, true)?;
            // Preserve the container prefix captured at block entry for mid-paragraph openers so
            // optional 1–3 space extra indentation cannot accumulate across chained equations.
            let prefix = line_prefix(src, line_start, opener.start, quote_depth, in_item);
            Some(OpenedCand {
                start_pos: pos,
                line_start,
                line_end,
                next_line,
                limit,
                prefix,
                opener,
                closer,
                closer_idx,
            })
        }
        Cand::AfterBreak { line_start, prefix } if line_start < limit => {
            open_continuation_line(src, line_start, limit, prefix, false)
        }
        Cand::AfterBreak { .. } => None,
    }
}

/// Matches a continuation or chained-equation opener starting at `line_start` within `limit`.
fn open_continuation_line(
    src: &str,
    line_start: usize,
    limit: usize,
    prefix: Prefix,
    allow_single_dollar: bool,
) -> Option<OpenedCand> {
    let (line_end, next_line) = next_line_bounds(src, line_start, limit);
    let after_q = strip_quotes(src, line_start, line_end, prefix.quote_depth, prefix.pre_quote_indent)?;
    let body_start = strip_indent(src, after_q, line_end, prefix.post_quote_indent);
    if extra_indent_cols(&src[body_start..line_end]) >= 4 {
        return None;
    }
    let (opener, closer, closer_idx) = match_opener(src, body_start, line_end, allow_single_dollar)?;
    Some(OpenedCand {
        start_pos: line_start,
        line_start,
        line_end,
        next_line,
        limit,
        prefix,
        opener,
        closer,
        closer_idx,
    })
}

/// Scans `first` and any back-to-back display equations immediately following its closer.
#[inline(never)]
fn scan_candidate_chain(src: &str, first: OpenedCand, html_blocks: &[Range<usize>], state: &mut MaskState) {
    if first.start_pos < state.claimed_until {
        return;
    }
    let mut cur = first;
    loop {
        if cur.line_end >= cur.limit {
            if cur.limit == src.len() {
                state.open_display_from.get_or_insert(cur.line_start);
            }
            break;
        }
        let (cached_qd, cached_stop) = state.no_close[cur.closer_idx];
        if cur.prefix.quote_depth == cached_qd && cur.line_start < cached_stop {
            break;
        }
        match scan_display_block(src, cur.opener, cur.next_line, cur.limit, cur.prefix, cur.closer, html_blocks) {
            ScanBlock::Closed { opener, blanks, body, end } => {
                state.masked_ranges.push((opener.clone(), blanks));
                state.blocks.push(DisplayBlock { opener, masked: true, lines: body });
                state.claimed_until = end;
                if end >= cur.limit {
                    break;
                }
                let Some(next) = open_continuation_line(src, end, cur.limit, cur.prefix, true) else {
                    break;
                };
                cur = next;
            }
            ScanBlock::Unclosed { stop, at_eof } => {
                state.no_close[cur.closer_idx] = (cur.prefix.quote_depth, stop);
                if at_eof {
                    state.open_display_from.get_or_insert(cur.line_start);
                }
                break;
            }
            ScanBlock::Empty => break,
        }
    }
}

/// Byte offset of the first byte of the line containing `pos` (after `\n`, `\r\n`, or `\r`).
pub(super) fn line_start_of(src: &str, pos: usize) -> usize {
    src.as_bytes()[..pos]
        .iter()
        .rposition(|&b| b == b'\n' || b == b'\r')
        .map_or(0, |i| i + 1)
}

fn capture_prefix(src: &str, containers: &[(Range<usize>, bool)], pos: usize) -> Prefix {
    let line_start = line_start_of(src, pos);
    let in_item = containers.iter().any(|(_, is_item)| *is_item);
    let quote_depth = containers.iter().filter(|(_, is_item)| !*is_item).count();
    line_prefix(src, line_start, pos, quote_depth, in_item)
}

/// Computes the blockquote depth and list-item indents from `src[line_start..pos]`.
fn line_prefix(src: &str, line_start: usize, pos: usize, quote_depth: usize, in_item: bool) -> Prefix {
    let slice = &src[line_start..pos];
    let (pre, post) = match (in_item, quote_depth) {
        (false, _) => (0, 0),
        (true, 0) => (0, col_width(slice)),
        (true, _) => {
            let after = slice.rfind('>').map_or("", |i| &slice[i + 1..]);
            (slice.find('>').map_or(0, |i| col_width(&slice[..i])), col_width(after.strip_prefix(' ').unwrap_or(after)))
        }
    };
    Prefix { quote_depth, pre_quote_indent: pre, post_quote_indent: post }
}

/// Matches a display equation opener (`$$`, optional `$`, or `\[`) alone on `src[start..end]`.
fn match_opener(
    src: &str,
    start: usize,
    end: usize,
    allow_single_dollar: bool,
) -> Option<(Range<usize>, &'static str, usize)> {
    let raw = &src[start..end];
    let lead = raw.len() - raw.trim_start_matches([' ', '\t']).len();
    let trimmed = raw[lead..].trim_end_matches([' ', '\t']);
    let (closer, idx) = match trimmed {
        "$$" => ("$$", 0),
        "$" if allow_single_dollar => ("$", 1),
        "\\[" => ("\\]", 2),
        _ => return None,
    };
    let a = start + lead;
    Some((a..a + trimmed.len(), closer, idx))
}

/// Scans body lines starting at `from` for a matching `closer` line before `limit`.
fn scan_display_block(
    src: &str,
    opener: Range<usize>,
    from: usize,
    limit: usize,
    prefix: Prefix,
    closer: &str,
    html_blocks: &[Range<usize>],
) -> ScanBlock {
    let (mut body, mut blanks, mut cur) = (Vec::new(), Vec::new(), from);
    while cur < limit {
        let (line_end, next_line) = next_line_bounds(src, cur, limit);
        // A line outside the quote, or a blank one, ends the equation unclosed.
        let after_q = strip_quotes(src, cur, line_end, prefix.quote_depth, prefix.pre_quote_indent)
            .filter(|&q| !src[q..line_end].bytes().all(|b| b.is_ascii_whitespace()));
        let Some(after_q) = after_q else {
            return ScanBlock::Unclosed { stop: cur, at_eof: false };
        };
        if hits_html_block(html_blocks, after_q, line_end) {
            return ScanBlock::Unclosed { stop: cur, at_eof: false };
        }
        let body_start = strip_indent(src, after_q, line_end, prefix.post_quote_indent);
        let content = &src[body_start..line_end];
        if content.trim_matches([' ', '\t']) == closer {
            if body.is_empty() {
                return ScanBlock::Empty;
            }
            blanks.push(after_q..line_end);
            return ScanBlock::Closed { opener, blanks, body, end: next_line };
        }
        if opens_code_fence(content) {
            return ScanBlock::Unclosed { stop: cur, at_eof: false };
        }
        blanks.push(after_q..line_end);
        body.push(body_start..line_end);
        cur = next_line;
    }
    ScanBlock::Unclosed { stop: limit, at_eof: limit == src.len() }
}

fn hits_html_block(html_blocks: &[Range<usize>], start: usize, end: usize) -> bool {
    let i = html_blocks.partition_point(|hb| hb.end <= start);
    html_blocks.get(i).is_some_and(|hb| hb.start < end)
}

/// Returns `(line_end, next_line_start)` for the line starting at `start` within `limit`,
/// treating `\r\n`, `\n`, and standalone `\r` as line endings (CommonMark §2.1).
fn next_line_bounds(src: &str, start: usize, limit: usize) -> (usize, usize) {
    let bytes = src.as_bytes();
    let mut j = start;
    while j < limit && bytes[j] != b'\n' && bytes[j] != b'\r' {
        j += 1;
    }
    let next = if j < limit {
        if bytes[j] == b'\r' && j + 1 < limit && bytes[j + 1] == b'\n' { j + 2 } else { j + 1 }
    } else {
        limit
    };
    (j, next)
}

/// Strips `quote_depth` leading `>` markers (each with optional single space), allowing up to
/// `pre_indent + 3` leading columns before a `>`.
fn strip_quotes(src: &str, start: usize, end: usize, quote_depth: usize, pre_indent: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut i = start;
    let max_lead = pre_indent + 3;
    for q in 0..quote_depth {
        let mut cols = 0usize;
        let limit_cols = if q == 0 { max_lead } else { 3 };
        while i < end && cols <= limit_cols {
            match bytes[i] {
                b' ' => cols += 1,
                b'\t' => cols = tab_stop(cols),
                _ => break,
            }
            i += 1;
        }
        if cols > limit_cols || i >= end || bytes[i] != b'>' {
            return None;
        }
        i += 1;
        if i < end && bytes[i] == b' ' {
            i += 1;
        }
    }
    Some(i)
}

/// Strips up to `max_cols` columns of leading spaces/tabs from `src[start..end]`.
fn strip_indent(src: &str, start: usize, end: usize, max_cols: usize) -> usize {
    let bytes = src.as_bytes();
    let mut i = start;
    let mut cols = 0usize;
    while i < end && cols < max_cols {
        let next = match bytes[i] {
            b' ' => cols + 1,
            b'\t' => tab_stop(cols),
            _ => break,
        };
        // A space always fits (`cols < max_cols`); a tab that overshoots stays.
        if next > max_cols {
            break;
        }
        (cols, i) = (next, i + 1);
    }
    i
}

/// The column a tab at `cols` advances to (tab stops every 4 columns).
fn tab_stop(cols: usize) -> usize {
    (cols / 4 + 1) * 4
}

fn col_width(s: &str) -> usize {
    s.bytes().fold(0, |cols, b| if b == b'\t' { tab_stop(cols) } else { cols + 1 })
}

/// The columns of `s`'s leading spaces and tabs.
fn extra_indent_cols(s: &str) -> usize {
    col_width(&s[..s.len() - s.trim_start_matches([' ', '\t']).len()])
}

/// Whether `line` opens a CommonMark fenced code block (0–3 spaces, then `>= 3` backticks with
/// no backticks in the info string, or `>= 3` tildes).
fn opens_code_fence(line: &str) -> bool {
    let bytes = line.as_bytes();
    let i = bytes.iter().take(3).take_while(|&&b| b == b' ').count();
    let Some(&ch @ (b'`' | b'~')) = bytes.get(i) else { return false };
    let n = bytes[i..].iter().take_while(|&&b| b == ch).count();
    n >= 3 && (ch == b'~' || !bytes[i + n..].contains(&b'`'))
}

#[cfg(test)]
#[path = "display_tests.rs"]
mod tests;
