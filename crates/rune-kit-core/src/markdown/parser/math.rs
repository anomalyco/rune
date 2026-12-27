//! Math in Markdown text (`math` feature): `$…$`, `\(…\)`, `$$…$$`, and `\[…\]` in a line, and a
//! paragraph that is one display equation, with `anomalyco/opencode`'s delimiter rules
//! (`packages/ui/src/context/marked-parser.tsx`), so `$0.60 to $12.50`, `$5.00/$6.00` and
//! `$HOME/$USER` stay text. Inline math keeps its source as written in the text, styled
//! [`Style::Math`]: the renderer sets its bitmap over it once ready, and until then (or when
//! it fails) the source shows as it is.
//!
//! Multi-line display equations (`$$`, `$`, or `\[` alone on a line through their closer) are
//! found first and masked in-place (exact byte length preserved) before rune-markdown parses the
//! document, so TeX lines like `=`, `---`, `- x`, or `> 0` cannot split an equation into Setext
//! headings, lists, or quotes. A second pass over the masked parse finds single-line `$$…$$`
//! and `\[…\]` paragraphs and inline math runs (less code spans, raw HTML, autolinks, and
//! link/image destinations or reference tails, and never across a link or image's edge). Inline
//! math is opaque to emphasis, strong, and strikethrough delimiters: when any span crosses one,
//! `*`, `_`, and `~` bytes inside kept inline spans (excluding collapsed/shortcut reference link
//! labels) are replaced with `a` in `parse_src` (preserving exact byte length and surrounding
//! punctuation such as `<$x$>`) before the final walk, which hands [`Math::claim`] each event
//! before its own handling.

mod display;

use std::borrow::Cow;

use rune_markdown::LinkType;

use super::super::*;
use super::builder::{Builder, Fence};
use super::{SpanMap, Tail};
use display::mask_display_blocks;

/// One display equation claimed from the event walk.
struct DisplayBlock {
    /// For a masked multi-line equation, the opener token range replaced with `a`s; for a
    /// single-line `$$…$$` paragraph, the paragraph's source range.
    opener: Range<usize>,
    /// True when produced by [`mask_display_blocks`] (may arrive as a `Paragraph` or a tight list
    /// item's `Text`).
    masked: bool,
    /// Source ranges of each TeX body line in the original source.
    lines: Vec<Range<usize>>,
}

/// The math found in a document, and the walk's place in it.
#[derive(Default)]
pub(super) struct Math {
    /// Inline math, in source order: each source range, and whether the walk set it down yet.
    spans: Vec<(Range<usize>, bool)>,
    /// Display equations: each one's opener range, masking flag, and TeX source lines.
    blocks: Vec<DisplayBlock>,
    /// The TeX lines of the display equation the walk is inside.
    block: Option<Vec<Range<usize>>>,
    /// Start of an unclosed multi-line display equation open at EOF, so incremental parsing keeps
    /// its cut at the opener line until the closing delimiter (or a blank line) arrives.
    open_display_from: Option<usize>,
}

impl Math {
    /// Prepares `src` for parsing: masks any closed multi-line display equations (preserving all
    /// byte offsets) and finds all display and inline math ranges.
    pub(super) fn prepare<'a>(src: &'a str, opts: Options, allow_suffix: bool) -> (Cow<'a, str>, Math) {
        if !super::super::renderers::may_have_inline_math(src) {
            return (Cow::Borrowed(src), Math::default());
        }
        let (parse_src, mut blocks, open_display_from) = mask_display_blocks(src, opts);
        let (mut found, mut code) = (Found::default(), 0usize);
        for (ev, r) in super::parser_ext(&parse_src, opts).into_offset_iter() {
            let inline = match &ev {
                Event::Start(Tag::CodeBlock(_)) => {
                    code += 1;
                    false
                }
                Event::End(TagEnd::CodeBlock) => {
                    code = code.saturating_sub(1);
                    false
                }
                _ if code > 0 => continue,
                Event::Code(_) | Event::InlineHtml(_) => {
                    found.advance_link_label(r.end);
                    found.opaque.push(r.clone());
                    true
                }
                Event::Start(Tag::Link { link_type: LinkType::Autolink | LinkType::Email, .. }) => {
                    found.advance_link_label(r.end);
                    found.open_links.push(None);
                    found.opaque.push(r.clone());
                    true
                }
                Event::Start(Tag::Emphasis | Tag::Strong | Tag::Strikethrough) => {
                    found.advance_link_label(r.end);
                    found.emph.push(r.clone());
                    true
                }
                Event::Start(Tag::Link { link_type, .. } | Tag::Image { link_type, .. }) => {
                    found.advance_link_label(r.end);
                    let open_len = if matches!(ev, Event::Start(Tag::Image { .. })) { 2 } else { 1 };
                    let label_start = r.start.saturating_add(open_len).min(r.end);
                    found.open_links.push(Some((label_start, r.end)));
                    if matches!(link_type, LinkType::Collapsed | LinkType::Shortcut) {
                        found.self_refs.push(r.clone());
                    }
                    found.links.push(r.clone());
                    true
                }
                Event::End(TagEnd::Link | TagEnd::Image) => {
                    if let Some(Some((label_end, full_end))) = found.open_links.pop()
                        && label_end < full_end
                    {
                        found.opaque.push(label_end..full_end);
                    }
                    found.advance_link_label(r.end);
                    true
                }
                Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough)
                | Event::Text(_)
                | Event::SoftBreak
                | Event::HardBreak
                | Event::FootnoteReference(_) => {
                    found.advance_link_label(r.end);
                    true
                }
                Event::Start(Tag::Paragraph) => {
                    found.para = Some(Vec::new());
                    false
                }
                Event::End(TagEnd::Paragraph) => {
                    found.end_run();
                    if let Some(events) = found.para.take()
                        && let Some(lines) = block_lines(&parse_src, &events)
                    {
                        found.blocks.push(DisplayBlock { opener: r, masked: false, lines });
                    }
                    continue;
                }
                _ => false,
            };
            if inline {
                // Include a leading escape's backslash when a run opens with `\(`, `\[`, or `\\`
                // so inline paren/bracket math (and escaped-backslash runs before them) at the
                // start of a paragraph, heading, list item, quote, or table cell scans with intact
                // escape parity.
                let run_start = if found.run.is_none()
                    && matches!(ev, Event::Text(_))
                    && r.start > 0
                    && matches!(parse_src.as_bytes().get(r.start), Some(b'(' | b'[' | b'\\'))
                    && escaped(parse_src.as_bytes(), r.start)
                {
                    r.start - 1
                } else {
                    r.start
                };
                found.run = Some(found.run.map_or_else(|| run_start..r.end, |run| run.start.min(run_start)..run.end.max(r.end)));
                if let Some(events) = &mut found.para {
                    events.push((matches!(ev, Event::SoftBreak | Event::HardBreak), r));
                }
            } else {
                found.end_run();
            }
        }
        found.end_run();
        let Found { runs, opaque, links, self_refs, emph, blocks: single_blocks, .. } = found;
        let mut spans = Vec::new();
        for run in runs {
            if !single_blocks.iter().any(|b| b.opener.start <= run.start && run.end <= b.opener.end) {
                scan(&parse_src, run, &opaque, allow_suffix, &mut spans);
            }
        }
        blocks.extend(single_blocks);
        // Never across a link or image's edge: only around one, or inside one. Keep collapsed and
        // shortcut reference link labels unmasked so their reference lookup keys stay intact.
        let apart = |a: &Range<usize>, b: &Range<usize>| a.end <= b.start || b.end <= a.start;
        let holds = |a: &Range<usize>, b: &Range<usize>| a.start <= b.start && b.end <= a.end;
        let in_self_ref = |m: &Range<usize>| self_refs.iter().any(|s| holds(s, m));
        let crosses_emph = |m: &Range<usize>| emph.iter().any(|e| !apart(e, m) && !holds(m, e) && !holds(e, m));
        spans.retain(|m| {
            links.iter().all(|e| apart(e, m) || holds(m, e) || holds(e, m))
                && (!in_self_ref(m) || !crosses_emph(m))
        });
        let mask_inline = spans.iter().any(|m| !in_self_ref(m) && crosses_emph(m));
        let parse_src = if mask_inline {
            let mut bytes = parse_src.into_owned().into_bytes();
            for m in &spans {
                if in_self_ref(m) {
                    continue;
                }
                for b in &mut bytes[m.clone()] {
                    if matches!(*b, b'*' | b'_' | b'~') {
                        *b = b'a';
                    }
                }
            }
            Cow::Owned(String::from_utf8(bytes).expect("masked delimiter bytes are ASCII"))
        } else {
            parse_src
        };
        let spans = spans.into_iter().map(|m| (m, false)).collect();
        (parse_src, Math { spans, blocks, block: None, open_display_from })
    }

    /// Whether an incremental parse cut at `at` should be suppressed because an unclosed display
    /// equation opened earlier is still waiting for its closer at EOF.
    pub(super) fn holds_cut(&self, at: usize) -> bool {
        self.open_display_from.is_some_and(|start| at > start)
    }

    /// Takes event `ev` at source `r` when it is math's: true when the walk should do nothing
    /// more with it.
    pub(super) fn claim(&mut self, b: &mut Builder, src: &str, parse_src: &str, ev: &Event<'_>, r: &Range<usize>) -> bool {
        if self.block.is_some() {
            if matches!(ev, Event::End(TagEnd::Paragraph)) {
                push_block(b, src, &self.block.take().unwrap_or_default());
            }
            return true;
        }
        if matches!(ev, Event::Start(Tag::Paragraph))
            && let Some(i) = self.blocks.iter().position(|blk| {
                if blk.masked {
                    r.start <= blk.opener.start
                        && blk.opener.end <= r.end
                        && src.as_bytes()[r.start..blk.opener.start]
                            .iter()
                            .all(|&ch| matches!(ch, b' ' | b'\t'))
                } else {
                    blk.opener.start == r.start
                }
            })
        {
            b.flush_inline();
            b.tail = Tail::Code;
            self.block = Some(self.blocks.swap_remove(i).lines);
            return true;
        }
        if matches!(ev, Event::Text(_))
            && let Some(i) = self.blocks.iter().position(|blk| blk.masked && blk.opener == *r)
        {
            b.flush_inline();
            if b.stack.len() == 1 {
                b.root_start = display::line_start_of(src, r.start);
            }
            b.tail = Tail::Code;
            push_block(b, src, &self.blocks.swap_remove(i).lines);
            return true;
        }
        if self.spans.is_empty() {
            return false;
        }
        let first = self.spans.partition_point(|(m, _)| m.end <= r.start);
        let hit: Vec<usize> = (first..self.spans.len()).take_while(|&i| self.spans[i].0.start < r.end).collect();
        let inside = hit.iter().copied().find(|&i| self.spans[i].0.start <= r.start && r.end <= self.spans[i].0.end);
        if let Some(i) = inside
            && matches!(
                ev,
                Event::Start(Tag::Emphasis | Tag::Strong | Tag::Strikethrough | Tag::Link { .. } | Tag::Image { .. })
                    | Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link | TagEnd::Image)
                    | Event::Text(_)
            )
        {
            self.set_down(b, src, i);
            return true;
        }
        match ev {
            Event::Text(t) if !hit.is_empty() => {
                // The text is `parse_src` as written (which may mask inline math spans), or that
                // after an escape's backslash; emitted slices still come from original `src`.
                let shown = &parse_src[r.clone()];
                let mut at = if shown == &**t {
                    r.start
                } else if shown.ends_with(&**t) {
                    r.end - t.len()
                } else if shown.as_bytes().contains(&0) {
                    // `rune-markdown` replaces `\0` with `U+FFFD` (CommonMark §2.3); match after
                    // the same replacement so masked delimiter bytes never leak via `t`.
                    if shown.replace('\0', "\u{FFFD}") == &**t {
                        r.start
                    } else if let Some(rest) = shown.strip_prefix('\\')
                        && rest.replace('\0', "\u{FFFD}") == &**t
                    {
                        r.start + 1
                    } else {
                        return false;
                    }
                } else {
                    return false;
                };
                for i in hit {
                    let m = self.spans[i].0.clone();
                    if m.start > at {
                        push_text(b, src, at..m.start);
                    }
                    self.set_down(b, src, i);
                    at = at.max(m.end);
                }
                if at < r.end {
                    push_text(b, src, at..r.end);
                }
                true
            }
            _ => false,
        }
    }

    /// Sets down math `i` as its source, once.
    fn set_down(&mut self, b: &mut Builder, src: &str, i: usize) {
        let (m, done) = &mut self.spans[i];
        if std::mem::replace(done, true) {
            return;
        }
        let at = push_text(b, src, m.clone());
        push_span(&mut b.inline().1.spans, at.start, at.end, Style::Math);
    }
}

#[derive(Default)]
struct Found {
    run: Option<Range<usize>>,
    runs: Vec<Range<usize>>,
    opaque: Vec<Range<usize>>,
    links: Vec<Range<usize>>,
    self_refs: Vec<Range<usize>>,
    /// Open links/images: `None` for autolinks/emails, `Some((label_end, full_end))` otherwise so
    /// `label_end..full_end` (destination, title, or `[ref]` tail) is recorded as opaque on close.
    open_links: Vec<Option<(usize, usize)>>,
    emph: Vec<Range<usize>>,
    /// The paragraph being read: each event's range and whether it breaks a line.
    para: Option<Vec<(bool, Range<usize>)>>,
    blocks: Vec<DisplayBlock>,
}

impl Found {
    fn end_run(&mut self) {
        if let Some(run) = self.run.take() {
            self.runs.push(run);
        }
        self.open_links.clear();
    }

    fn advance_link_label(&mut self, end: usize) {
        if let Some(Some((label_end, _))) = self.open_links.last_mut() {
            *label_end = (*label_end).max(end);
        }
    }
}

/// Source `r` as text, mapped back to it: where it landed in the inline's text.
fn push_text(b: &mut Builder, src: &str, r: Range<usize>) -> Range<usize> {
    let inl = b.inline();
    let start = inl.1.text.len();
    let slice = &src[r.clone()];
    if slice.as_bytes().contains(&0) {
        for (k, part) in slice.split('\0').enumerate() {
            if k > 0 {
                inl.1.text.push('\u{FFFD}');
            }
            inl.1.text.push_str(part);
        }
    } else {
        inl.1.text.push_str(slice);
    }
    let end = inl.1.text.len();
    inl.3.push_checked(r, start..end, src.as_bytes(), inl.1.text.as_bytes());
    start..end
}

/// A display equation's TeX, one line per source line, as a closed ```` ```math ```` fence.
fn push_block(b: &mut Builder, src: &str, lines: &[Range<usize>]) {
    let (mut text, mut map) = (String::new(), SpanMap::default());
    for (k, l) in lines.iter().enumerate() {
        if k > 0 {
            text.push('\n');
        }
        let start = text.len();
        text.push_str(&src[l.clone()]);
        map.push(l.clone(), start..text.len());
    }
    b.push_code(text, Fence::Plain(Some("math".into()), true), map, false, false);
}

/// The TeX source lines of a paragraph that is one display equation: `$$` (or `$`, `\[`) alone
/// on its first line and its closer alone on its last, as OpenCode's block rule reads it, or
/// one line that is a whole `$$…$$` or `\[…\]`. Each line runs from its first event to the break
/// after it, so a quote's `>` and a list's indent stay out.
fn block_lines(src: &str, events: &[(bool, Range<usize>)]) -> Option<Vec<Range<usize>>> {
    let mut lines: Vec<Range<usize>> = Vec::new();
    let mut open: Option<usize> = None;
    for (brk, r) in events {
        if *brk {
            let start = open.take()?;
            lines.push((start <= r.start).then_some(start..r.start)?);
        } else if open.is_none() {
            // An escape's text starts after its backslash.
            open = Some(if escaped(src.as_bytes(), r.start) { r.start - 1 } else { r.start });
        }
    }
    let (start, end) = (open?, events.last()?.1.end);
    lines.push((start <= end).then_some(start..end)?);
    let trimmed = |r: &Range<usize>| {
        let t = &src[r.clone()];
        let at = r.start + (t.len() - t.trim_start().len());
        at..at + t.trim().len()
    };
    if let [line] = &lines[..] {
        let t = trimmed(line);
        let bytes = src.as_bytes();
        let matched = display_at(bytes, t.start, t.end)
            .or_else(|| bracket_at(bytes, t.start, t.end).ok().flatten());
        return matched
            .filter(|&e| e == t.end)
            .map(|_| std::iter::once(t.start + 2..t.end - 2).collect());
    }
    let text = |r: &Range<usize>| &src[trimmed(r)];
    let closer = match text(&lines[0]) {
        "$$" => "$$",
        "$" => "$",
        "\\[" => "\\]",
        _ => return None,
    };
    if lines.len() < 3 || text(&lines[lines.len() - 1]) != closer {
        return None;
    }
    let body = lines[1..lines.len() - 1].to_vec();
    body.iter().any(|l| !text(l).is_empty()).then_some(body)
}

/// Inline math in source `run`, skipping `opaque` ranges (code spans, raw HTML, autolinks) and
/// never reaching into one.
///
/// One pass: `opaque` is in source order and its ranges never overlap (each is one event: a
/// code span, an inline HTML tag, an autolink), so `next`, the first range that ends after `i`,
/// only moves forward. A `\(` or `\[` whose line holds no matching closer is looked for once per
/// line, not once per opener (see [`paren_at`] and [`bracket_at`]).
fn scan(src: &str, run: Range<usize>, opaque: &[Range<usize>], allow_suffix: bool, out: &mut Vec<Range<usize>>) {
    let s = src.as_bytes();
    let end = run.end.min(s.len());
    let mut i = run.start;
    let mut next = opaque.partition_point(|o| o.end <= i);
    // Every `\(` / `\[` at `i` with `i + 2 <= no_close_*` has no closer before its line ends.
    let (mut no_close_paren, mut no_close_bracket) = (0, 0);
    while i < end {
        while opaque.get(next).is_some_and(|o| o.end <= i) {
            next += 1;
        }
        if let Some(o) = opaque.get(next).filter(|o| o.start <= i) {
            i = o.end;
            continue;
        }
        // An escape's text starts after its backslash, so a run can begin just past one.
        if i == run.start && escaped(s, i) {
            i += 1;
            continue;
        }
        let found = match s[i] {
            b'\\' if i + 1 < end && s[i + 1] == b'(' && i + 2 <= no_close_paren => None,
            b'\\' if i + 1 < end && s[i + 1] == b'(' => paren_at(s, i, end).unwrap_or_else(|stop| {
                no_close_paren = stop;
                None
            }),
            b'\\' if i + 1 < end && s[i + 1] == b'[' && i + 2 <= no_close_bracket => None,
            b'\\' if i + 1 < end && s[i + 1] == b'[' => bracket_at(s, i, end).unwrap_or_else(|stop| {
                no_close_bracket = stop;
                None
            }),
            b'\\' => {
                // An escape: the next character is text.
                i += if i + 1 < end && s[i + 1].is_ascii_punctuation() { 2 } else { 1 };
                continue;
            }
            b'$' if i + 1 < end && s[i + 1] == b'$' => display_at(s, i, end),
            b'$' => inline_at(s, i, end, allow_suffix),
            _ => None,
        };
        match found {
            // Ranges before `next` end at or before `i`; from `next` on, the first starts first.
            Some(e) if !opaque.get(next).is_some_and(|o| o.start < e) => {
                out.push(i..e);
                i = e;
            }
            // A run of `$` that opens nothing is text, all of it.
            _ if s[i] == b'$' => i += s[i..end].iter().take_while(|&&c| c == b'$').count(),
            _ => i += 1,
        }
    }
}

/// Whether the byte at `i` follows an odd run of backslashes.
fn escaped(s: &[u8], i: usize) -> bool {
    s[..i].iter().rev().take_while(|&&c| c == b'\\').count() % 2 == 1
}

/// `\(…\)` at `i`, on one line and not empty: its end. `Err(stop)` when no `\)` follows before
/// the line or `end` does, `stop` being where the search ended. A later `\(` at `k` with
/// `k + 2 <= stop` has none either: this search passes through `k + 2` (it steps onto the `\` or
/// over it as an escaped character, then onto the `(`), so a search from there sees the same bytes.
fn paren_at(s: &[u8], i: usize, end: usize) -> Result<Option<usize>, usize> {
    let end = end.min(s.len());
    if end.saturating_sub(i) < 2 || s[i] != b'\\' || s[i + 1] != b'(' {
        return Ok(None);
    }
    let mut j = i + 2;
    while j < end {
        match s[j] {
            b'\n' => return Err(j),
            b'\\' if j + 1 < end && s[j + 1] == b')' => return Ok(s[i + 2..j].iter().any(|c| !c.is_ascii_whitespace()).then_some(j + 2)),
            b'\\' => j += 2,
            _ => j += 1,
        }
    }
    Err(j.min(end))
}

/// `\[…\]` at `i`, on one line and containing math content (not empty and not a plain numeric
/// citation like `\[1\]` or `\[1, 2\]`): its end. `Err(stop)` when no `\]` follows before the
/// line or `end` does, `stop` being where the search ended. A later `\[` at `k` with
/// `k + 2 <= stop` has none either: this search passes through `k + 2` (it steps onto the `\` or
/// over it as an escaped character, then onto the `[`), so a search from there sees the same bytes.
fn bracket_at(s: &[u8], i: usize, end: usize) -> Result<Option<usize>, usize> {
    let end = end.min(s.len());
    if end.saturating_sub(i) < 2 || s[i] != b'\\' || s[i + 1] != b'[' || escaped(s, i) {
        return Ok(None);
    }
    let mut j = i + 2;
    while j < end {
        match s[j] {
            b'\n' => return Err(j),
            b'\\' if j + 1 < end && s[j + 1] == b'\n' => return Err(j + 1),
            b'\\' if j + 1 < end && s[j + 1] == b']' => {
                let has_math = s[i + 2..j]
                    .iter()
                    .any(|&c| !c.is_ascii_whitespace() && !c.is_ascii_digit() && c != b',');
                return Ok(has_math.then_some(j + 2));
            }
            b'\\' => j += 2,
            _ => j += 1,
        }
    }
    Err(j.min(end))
}

/// `$$…$$` at `i`, on one line, its TeX not empty: its end.
fn display_at(s: &[u8], i: usize, end: usize) -> Option<usize> {
    let end = end.min(s.len());
    if end.saturating_sub(i) < 5 || s[i] != b'$' || s[i + 1] != b'$' || s[i + 2] == b'$' {
        return None;
    }
    let mut j = i + 2;
    while j + 1 < end {
        match s[j] {
            b'\n' => return None,
            b'\\' if s[j + 1] == b'\n' => return None,
            b'\\' => j += 2,
            b'$' if s[j + 1] == b'$' => return (j > i + 2).then_some(j + 2),
            _ => j += 1,
        }
    }
    None
}

/// `$…$` at `i`: opened before a non-space and not after an ASCII letter or digit, closed on the
/// same line after a non-space and not before an ASCII word byte (`[A-Za-z0-9_]`, or only `[0-9]`
/// when `allow_suffix` is set), with no `$` between. Its end.
fn inline_at(s: &[u8], i: usize, end: usize, allow_suffix: bool) -> Option<usize> {
    let end = end.min(s.len());
    if i >= end || s[i] != b'$' || (i > 0 && s[i - 1].is_ascii_alphanumeric()) {
        return None;
    }
    let first = *s.get(i + 1).filter(|_| i + 1 < end)?;
    if first.is_ascii_whitespace() || first == b'$' {
        return None;
    }
    let mut j = i + 1;
    // Whether the TeX so far ends in a non-space (or an escaped character).
    let mut solid = false;
    while j < end {
        match s[j] {
            b'\n' => return None,
            b'\\' => {
                let next = *s.get(j + 1).filter(|_| j + 1 < end)?;
                if next == b'\n' {
                    return None;
                }
                solid = !next.is_ascii_whitespace();
                j += 2;
            }
            b'$' => {
                let blocked = s.get(j + 1).filter(|_| j + 1 < end).is_some_and(|&c| {
                    if allow_suffix { c.is_ascii_digit() } else { c.is_ascii_alphanumeric() || c == b'_' }
                });
                return (solid && !blocked).then_some(j + 1);
            }
            c => {
                solid = !c.is_ascii_whitespace();
                j += 1;
            }
        }
    }
    None
}

#[cfg(test)]
#[path = "math/bracket_tests.rs"]
mod bracket_tests;

#[cfg(test)]
#[path = "math_tests.rs"]
mod tests;
