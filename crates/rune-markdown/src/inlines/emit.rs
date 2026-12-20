//! Inline token emission with bounded nesting depth and optional GFM bare-URL autolinking.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;
use core::mem;
use core::ops::Range;

use crate::MAX_NESTING_DEPTH;
use crate::event::{Event, LinkType, Tag, TagEnd};
use crate::util::replace_nul;

use super::{ParseScratch, Tok};
use super::scan::{BareUrlCache, scan_bare_url};
use super::segmap::SegMap;

struct Emitter<'a, 'b> {
    segs: &'b SegMap<'a, 'b>,
    bare_autolinks: bool,
    smart_punctuation: bool,
    open_kept: &'b mut Vec<bool>,
    depth: usize,
    link_depth: usize,
    url_cache: BareUrlCache,
    pending: Option<Range<usize>>,
    out: &'b mut Vec<(Event<'a>, Range<usize>)>,
}

impl<'a> Emitter<'a, '_> {
    #[inline]
    fn autolink_active(&self) -> bool {
        self.bare_autolinks && self.link_depth == 0 && self.depth < MAX_NESTING_DEPTH
    }

    fn flush(&mut self) {
        if let Some(r) = self.pending.take() {
            let autolink = self.autolink_active();
            emit_plain(
                self.segs,
                r.start,
                r.end,
                autolink,
                self.smart_punctuation,
                &mut self.url_cache,
                self.out,
            );
        }
    }

    fn push_lit(&mut self, start: usize, end: usize) {
        if start >= end {
            return;
        }
        if self.autolink_active() || self.smart_punctuation {
            if let Some(cur) = &mut self.pending {
                if cur.end == start {
                    cur.end = end;
                    return;
                }
            }
            self.flush();
            self.pending = Some(start..end);
        } else {
            self.flush();
            self.segs.emit_text(start, end, self.out);
        }
    }

    fn emit_raw(&mut self, ev: Event<'a>, range: Range<usize>) {
        self.flush();
        self.out.push((ev, range));
    }
}

/// Emits resolved inline tokens into `out`, enforcing [`MAX_NESTING_DEPTH`] by flattening
/// deeper emphasis, strong, strikethrough, link, and image wrappers back to literal text.
///
/// When `bare_autolinks` is enabled (outside links and below `MAX_NESTING_DEPTH`), adjacent
/// literal buffer slices are coalesced before scanning so unmatched delimiter tokens inside
/// a URL (such as `_` in `Rust_(lang)`) do not split the URL across separate scans.
pub(super) fn emit_tokens<'a>(
    scratch: &mut ParseScratch<'a>,
    segs: &SegMap<'a, '_>,
    bare_autolinks: bool,
    smart_punctuation: bool,
    out: &mut Vec<(Event<'a>, Range<usize>)>,
) {
    let toks = &mut scratch.toks;
    let start_tags = &mut scratch.start_tags;
    let strings = &mut scratch.strings;
    let delim_tags = scratch.delim_tags.as_slice();
    let open_kept = &mut scratch.open_kept;
    open_kept.clear();
    let mut em = Emitter {
        segs,
        bare_autolinks,
        smart_punctuation,
        open_kept,
        depth: 0,
        link_depth: 0,
        url_cache: BareUrlCache::default(),
        pending: None,
        out,
    };
    for tok in toks.drain(..) {
        match tok {
            Tok::Text(r) => em.push_lit(r.start, r.end),
            Tok::RawText(r) => {
                em.flush();
                em.segs.emit_text(r.start, r.end, em.out);
            }
            Tok::TextOwned(s, r) => em.emit_raw(Event::Text(take_cow(strings, s)), r),
            Tok::Code(s, r) => em.emit_raw(Event::Code(take_cow(strings, s)), r),
            Tok::InlineMath(s, r) => em.emit_raw(Event::InlineMath(take_cow(strings, s)), r),
            Tok::DisplayMath(s, r) => em.emit_raw(Event::DisplayMath(take_cow(strings, s)), r),
            Tok::InlineHtml(s, r) => em.emit_raw(Event::InlineHtml(take_cow(strings, s)), r),
            Tok::FootnoteRef(s, r) => {
                em.emit_raw(Event::FootnoteReference(take_cow(strings, s)), r);
            }
            Tok::SoftBreak(r) => em.emit_raw(Event::SoftBreak, r),
            Tok::HardBreak(r) => em.emit_raw(Event::HardBreak, r),
            Tok::Bracket { buf_start, buf_end } => em.push_lit(buf_start, buf_end),
            Tok::Start(tag_idx, range, raw) => {
                if em.depth < MAX_NESTING_DEPTH {
                    em.flush();
                    let tag = mem::replace(&mut start_tags[tag_idx], Tag::Emphasis);
                    if matches!(tag, Tag::Link { .. }) {
                        em.link_depth += 1;
                    }
                    em.out.push((Event::Start(tag), range));
                    em.depth += 1;
                    em.open_kept.push(true);
                } else {
                    em.push_lit(raw.start, raw.end);
                    em.open_kept.push(false);
                }
            }
            Tok::End(tag_end, range, raw) => {
                if em.open_kept.pop().unwrap_or(false) {
                    em.flush();
                    if matches!(tag_end, TagEnd::Link) {
                        em.link_depth = em.link_depth.saturating_sub(1);
                    }
                    em.depth = em.depth.saturating_sub(1);
                    em.out.push((Event::End(tag_end), range));
                } else {
                    em.push_lit(raw.start, raw.end);
                }
            }
            Tok::Delim {
                rem_start,
                rem_end,
                after_open,
                before_close,
            } => {
                for dt in before_close.iter(delim_tags) {
                    if em.open_kept.pop().unwrap_or(false) {
                        em.flush();
                        em.depth = em.depth.saturating_sub(1);
                        em.out
                            .push((Event::End(dt.end), segs.span(dt.full_start, dt.full_end)));
                    } else {
                        em.push_lit(dt.delim_start, dt.delim_end);
                    }
                }
                em.push_lit(rem_start, rem_end);
                for dt in after_open.iter(delim_tags) {
                    if em.depth < MAX_NESTING_DEPTH {
                        em.flush();
                        let tag = match dt.end {
                            TagEnd::Strong => Tag::Strong,
                            TagEnd::Strikethrough => Tag::Strikethrough,
                            _ => Tag::Emphasis,
                        };
                        em.out
                            .push((Event::Start(tag), segs.span(dt.full_start, dt.full_end)));
                        em.depth += 1;
                        em.open_kept.push(true);
                    } else {
                        em.push_lit(dt.delim_start, dt.delim_end);
                        em.open_kept.push(false);
                    }
                }
            }
        }
    }
    em.flush();
    start_tags.clear();
    strings.clear();
}

#[inline]
fn take_cow<'a>(strings: &mut [Cow<'a, str>], idx: usize) -> Cow<'a, str> {
    mem::replace(&mut strings[idx], Cow::Borrowed(""))
}

fn emit_plain<'a>(
    segs: &SegMap<'a, '_>,
    start: usize,
    end: usize,
    autolink: bool,
    smart_punctuation: bool,
    url_cache: &mut BareUrlCache,
    out: &mut Vec<(Event<'a>, Range<usize>)>,
) {
    if !autolink || start >= end {
        emit_text_segment(segs, start, end, smart_punctuation, out);
        return;
    }
    let buf = segs.as_str();
    let bytes = buf.as_bytes();
    let mut cursor = start;
    let mut i = start;
    while i < end {
        if matches!(bytes[i], b'h' | b'H' | b'w' | b'W') {
            if let Some((url_end, prepend_http)) = scan_bare_url(buf, i, end, url_cache) {
                emit_text_segment(segs, cursor, i, smart_punctuation, out);
                let range = segs.span(i, url_end);
                let dest_url = if prepend_http {
                    let mut owned = String::with_capacity(7 + (url_end - i));
                    owned.push_str("http://");
                    owned.push_str(&replace_nul(&buf[i..url_end]));
                    Cow::Owned(owned)
                } else {
                    segs.to_cow(i, url_end)
                };
                out.push((
                    Event::Start(Tag::Link {
                        link_type: LinkType::Autolink,
                        dest_url,
                        title: Cow::Borrowed(""),
                        id: Cow::Borrowed(""),
                    }),
                    range.clone(),
                ));
                segs.emit_text(i, url_end, out);
                out.push((Event::End(TagEnd::Link), range));
                i = url_end;
                cursor = i;
                continue;
            }
        }
        i += 1;
    }
    emit_text_segment(segs, cursor, end, smart_punctuation, out);
}

fn emit_text_segment<'a>(
    segs: &SegMap<'a, '_>,
    start: usize,
    end: usize,
    smart_punctuation: bool,
    out: &mut Vec<(Event<'a>, Range<usize>)>,
) {
    if !smart_punctuation || start >= end {
        segs.emit_text(start, end, out);
        return;
    }
    let bytes = segs.as_str().as_bytes();
    let mut cursor = start;
    let mut i = start;
    while i < end {
        match bytes[i] {
            b'.' if i + 2 < end && bytes[i + 1] == b'.' && bytes[i + 2] == b'.' => {
                segs.emit_text(cursor, i, out);
                out.push((Event::Text(Cow::Borrowed("\u{2026}")), segs.span(i, i + 3)));
                i += 3;
                cursor = i;
            }
            b'-' if i + 1 < end && bytes[i + 1] == b'-' => {
                segs.emit_text(cursor, i, out);
                let run_start = i;
                while i < end && bytes[i] == b'-' {
                    i += 1;
                }
                emit_dash_run(segs, run_start, i, out);
                cursor = i;
            }
            _ => i += 1,
        }
    }
    segs.emit_text(cursor, end, out);
}

fn emit_dash_run<'a>(
    segs: &SegMap<'a, '_>,
    start: usize,
    end: usize,
    out: &mut Vec<(Event<'a>, Range<usize>)>,
) {
    let count = end - start;
    let (em_count, en_count) = if count % 3 == 0 {
        (count / 3, 0)
    } else if count % 2 == 0 {
        (0, count / 2)
    } else if count % 3 == 2 {
        ((count - 2) / 3, 1)
    } else {
        ((count - 4) / 3, 2)
    };
    let mut pos = start;
    for _ in 0..em_count {
        out.push((
            Event::Text(Cow::Borrowed("\u{2014}")),
            segs.span(pos, pos + 3),
        ));
        pos += 3;
    }
    for _ in 0..en_count {
        out.push((
            Event::Text(Cow::Borrowed("\u{2013}")),
            segs.span(pos, pos + 2),
        ));
        pos += 2;
    }
}
