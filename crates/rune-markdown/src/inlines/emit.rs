//! Inline token emission with bounded nesting depth and optional GFM bare-URL autolinking.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use crate::MAX_NESTING_DEPTH;
use crate::event::{Event, LinkType, Tag, TagEnd};
use crate::util::replace_nul;

use super::Tok;
use super::scan::scan_bare_url;
use super::segmap::SegMap;

/// Emits resolved inline tokens into `out`, enforcing [`MAX_NESTING_DEPTH`] by flattening
/// deeper emphasis, strong, strikethrough, link, and image wrappers back to literal text.
pub(super) fn emit_tokens<'a>(
    toks: Vec<Tok<'a>>,
    segs: &SegMap<'a>,
    bare_autolinks: bool,
    out: &mut Vec<(Event<'a>, Range<usize>)>,
) {
    let mut open_kept: Vec<bool> = Vec::new();
    let mut depth = 0usize;
    let mut link_depth = 0usize;
    let mut last_url_scan_end = 0usize;
    for tok in toks {
        match tok {
            Tok::Text(r) => {
                emit_plain(
                    segs,
                    r.start,
                    r.end,
                    bare_autolinks && link_depth == 0 && depth < MAX_NESTING_DEPTH,
                    &mut last_url_scan_end,
                    out,
                );
            }
            Tok::TextOwned(s, r) => out.push((Event::Text(s), r)),
            Tok::Code(s, r) => out.push((Event::Code(s), r)),
            Tok::InlineMath(s, r) => out.push((Event::InlineMath(s), r)),
            Tok::DisplayMath(s, r) => out.push((Event::DisplayMath(s), r)),
            Tok::InlineHtml(s, r) => out.push((Event::InlineHtml(s), r)),
            Tok::FootnoteRef(s, r) => out.push((Event::FootnoteReference(s), r)),
            Tok::SoftBreak(r) => out.push((Event::SoftBreak, r)),
            Tok::HardBreak(r) => out.push((Event::HardBreak, r)),
            Tok::Bracket { buf_start, buf_end } => {
                segs.emit_text(buf_start, buf_end, out);
            }
            Tok::Start(tag, range, raw) => {
                if depth < MAX_NESTING_DEPTH {
                    if matches!(tag, Tag::Link { .. }) {
                        link_depth += 1;
                    }
                    out.push((Event::Start(tag), range));
                    depth += 1;
                    open_kept.push(true);
                } else {
                    segs.emit_text(raw.start, raw.end, out);
                    open_kept.push(false);
                }
            }
            Tok::End(tag_end, range, raw) => {
                if open_kept.pop().unwrap_or(false) {
                    if matches!(tag_end, TagEnd::Link) {
                        link_depth = link_depth.saturating_sub(1);
                    }
                    depth = depth.saturating_sub(1);
                    out.push((Event::End(tag_end), range));
                } else {
                    segs.emit_text(raw.start, raw.end, out);
                }
            }
            Tok::Delim {
                rem_start,
                rem_end,
                after_open,
                before_close,
            } => {
                for dt in before_close {
                    if open_kept.pop().unwrap_or(false) {
                        depth = depth.saturating_sub(1);
                        out.push((Event::End(dt.end), segs.span(dt.full_start, dt.full_end)));
                    } else {
                        segs.emit_text(dt.delim_start, dt.delim_end, out);
                    }
                }
                segs.emit_text(rem_start, rem_end, out);
                for dt in after_open.into_iter().rev() {
                    if depth < MAX_NESTING_DEPTH {
                        let tag = match dt.end {
                            TagEnd::Strong => Tag::Strong,
                            TagEnd::Strikethrough => Tag::Strikethrough,
                            _ => Tag::Emphasis,
                        };
                        out.push((Event::Start(tag), segs.span(dt.full_start, dt.full_end)));
                        depth += 1;
                        open_kept.push(true);
                    } else {
                        segs.emit_text(dt.delim_start, dt.delim_end, out);
                        open_kept.push(false);
                    }
                }
            }
        }
    }
}

fn emit_plain<'a>(
    segs: &SegMap<'a>,
    start: usize,
    end: usize,
    autolink: bool,
    last_url_scan_end: &mut usize,
    out: &mut Vec<(Event<'a>, Range<usize>)>,
) {
    if !autolink || start >= end {
        segs.emit_text(start, end, out);
        return;
    }
    let buf = segs.as_str();
    let bytes = buf.as_bytes();
    let mut cursor = start;
    let mut i = start;
    while i < end {
        if matches!(bytes[i], b'h' | b'H' | b'w' | b'W') {
            if let Some((url_end, prepend_http)) = scan_bare_url(buf, i, end, last_url_scan_end) {
                segs.emit_text(cursor, i, out);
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
    segs.emit_text(cursor, end, out);
}
