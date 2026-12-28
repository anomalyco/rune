//! Safe HTML fragment parser into [`TextEdit`].

mod marks;
mod scratch;
mod whitespace;

use std::collections::HashMap;

use super::{HtmlPill, ListKind, WhiteSpace, decode_entities_cow, extract_attr};
use crate::{Block, MAX_LIST_LEVEL, MarkRange, TextEdit};
use marks::{InlineMarks, TagMarks};
use scratch::{HtmlParseScratch, TagFrame, TagKey, TagName, with_html_parse_scratch};
use whitespace::{append_preserved_text, next_is_block_child};

const MAX_DEPTH: usize = 512;
const MAX_KNOWN_TAG_LEN: usize = 10;
const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
const _: () = assert!(MAX_DEPTH <= u16::MAX as usize);

/// Recognized HTML tags indexed into stack `u16` counters (`H1`..=`H6` stay contiguous).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[rustfmt::skip]
pub(super) enum KnownTag {
    P, Div, Span, Br, Img, Hr, Ul, Ol, Li, Blockquote, Pre, Table, Tr, Th, Td, H1, H2, H3, H4, H5, H6,
    B, Strong, I, Em, U, Ins, S, Del, Strike, A, Code, Font, Script, Style, Head,
    Area, Base, Col, Embed, Input, Link, Meta, Source, Track, Wbr,
}
const KNOWN_TAG_COUNT: usize = KnownTag::Wbr as usize + 1;

impl KnownTag {
    #[rustfmt::skip]
    fn from_ascii_ci(raw: &str) -> Option<Self> {
        let table: &[(&str, Self)] = match raw.len() {
            1 => &[("p", Self::P), ("a", Self::A), ("b", Self::B), ("i", Self::I), ("s", Self::S), ("u", Self::U)],
            2 => &[("br", Self::Br), ("li", Self::Li), ("em", Self::Em), ("hr", Self::Hr), ("ul", Self::Ul), ("ol", Self::Ol),
                   ("tr", Self::Tr), ("th", Self::Th), ("td", Self::Td),
                   ("h1", Self::H1), ("h2", Self::H2), ("h3", Self::H3), ("h4", Self::H4), ("h5", Self::H5), ("h6", Self::H6)],
            3 => &[("div", Self::Div), ("img", Self::Img), ("pre", Self::Pre), ("del", Self::Del), ("ins", Self::Ins), ("col", Self::Col), ("wbr", Self::Wbr)],
            4 => &[("span", Self::Span), ("code", Self::Code), ("font", Self::Font), ("head", Self::Head), ("link", Self::Link), ("meta", Self::Meta), ("area", Self::Area), ("base", Self::Base)],
            5 => &[("style", Self::Style), ("input", Self::Input), ("embed", Self::Embed), ("track", Self::Track), ("table", Self::Table)],
            6 => &[("strong", Self::Strong), ("script", Self::Script), ("strike", Self::Strike), ("source", Self::Source)],
            10 => &[("blockquote", Self::Blockquote)],
            _ => return None,
        };
        table.iter().find_map(|&(name, tag)| raw.eq_ignore_ascii_case(name).then_some(tag))
    }

    #[rustfmt::skip]
    fn is_void(self) -> bool {
        matches!(self, Self::Area | Self::Base | Self::Col | Self::Embed | Self::Hr | Self::Img
            | Self::Input | Self::Link | Self::Meta | Self::Source | Self::Track | Self::Wbr)
    }

    #[rustfmt::skip]
    fn is_block_child(self) -> bool {
        matches!(self, Self::P | Self::Div | Self::Ul | Self::Ol | Self::Li | Self::Blockquote
            | Self::Pre | Self::Table | Self::Tr | Self::Th | Self::Td
            | Self::H1 | Self::H2 | Self::H3 | Self::H4 | Self::H5 | Self::H6 | Self::Hr)
    }

    fn rawtext_end(self) -> Option<&'static [u8]> {
        match self {
            Self::Script => Some(&b"</script"[..]),
            Self::Style => Some(&b"</style"[..]),
            Self::Head => Some(&b"</head"[..]),
            _ => None,
        }
    }
}

fn lower_ascii<'a>(raw: &'a str, buf: &'a mut [u8; 32], owned: &'a mut String) -> &'a str {
    if !raw.bytes().any(|b| b.is_ascii_uppercase()) {
        raw
    } else if raw.is_ascii() && raw.len() <= buf.len() {
        for (dst, &src) in buf.iter_mut().zip(raw.as_bytes()) { *dst = src.to_ascii_lowercase(); }
        std::str::from_utf8(&buf[..raw.len()]).unwrap_or(raw)
    } else {
        *owned = raw.to_ascii_lowercase();
        owned.as_str()
    }
}

#[inline]
const fn swar_splat(b: u8) -> u64 { (b as u64) * SWAR_LO }

/// Sets bit 7 of each lane iff that byte equals `b` (strictly carry-free).
#[inline]
const fn swar_eq(w: u64, b: u8) -> u64 {
    let x = w ^ swar_splat(b);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

/// Sets bit 7 of each lane iff that byte is outside `0x21..=0x7E` (strictly carry-free).
#[inline]
const fn swar_non_print(w: u64) -> u64 {
    let lo = w & SWAR_LO7;
    let is_ascii = !w & SWAR_HI;
    let ge_21 = lo.wrapping_add(swar_splat(0x5f)) & SWAR_HI;
    let le_7e = !(lo.wrapping_add(SWAR_LO)) & SWAR_HI;
    (!is_ascii | !ge_21 | !le_7e) & SWAR_HI
}

/// Sets bit 7 of each lane iff that byte is outside `0x20..=0x7E` and not `b'\t'` (carry-free).
#[inline]
const fn swar_non_pre_bulk(w: u64) -> u64 {
    let lo = w & SWAR_LO7;
    let is_print = !w & lo.wrapping_add(swar_splat(0x60)) & !lo.wrapping_add(SWAR_LO);
    !(is_print | swar_eq(w, b'\t')) & SWAR_HI
}

#[inline]
fn find_swar(bytes: &[u8], word_mask: impl Fn(u64) -> u64, byte_hit: impl Fn(u8) -> bool) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let mask = word_mask(u64::from_le_bytes(*chunk));
        if mask != 0 { return idx * 8 + (mask.trailing_zeros() >> 3) as usize; }
    }
    tail.iter().position(|&b| byte_hit(b)).map_or(bytes.len(), |off| chunks.len() * 8 + off)
}

/// Matches the ASCII subset of `char::is_whitespace` (`\t`, `\n`, `\x0B`, `\x0C`, `\r`, `' '`).
#[inline]
const fn is_ascii_flow_ws(b: u8) -> bool { b == b' ' || (b >= 0x09 && b <= 0x0d) }

/// Finds the closing `>` of an HTML tag in `rest` (immediately after `<`), ignoring `>` inside
/// quoted attribute values (`"..."` / `'...'`).
///
/// If a quote is unclosed before EOF, falls back to the first `>` seen inside that unclosed quote
/// (or `None` if no `>` exists). Because an unclosed quote means that quote character never recurs
/// in the remainder of `rest`, this fallback can trigger at most twice per document (once per
/// quote character), keeping parsing strictly `O(N)`.
fn find_tag_end(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    let (mut quote, mut expect_val, mut fallback_gt, mut idx): (Option<u8>, bool, Option<usize>, usize) =
        (None, false, None, 0);
    while idx < bytes.len() {
        if let Some(q) = quote {
            idx += if fallback_gt.is_none() {
                find_swar(&bytes[idx..], |w| swar_eq(w, q) | swar_eq(w, b'>'), |b| b == q || b == b'>')
            } else {
                find_swar(&bytes[idx..], |w| swar_eq(w, q), |b| b == q)
            };
            let Some(&b) = bytes.get(idx) else { break };
            if b == q { (quote, expect_val, fallback_gt) = (None, false, None); } else { fallback_gt = Some(idx); }
        } else {
            match bytes[idx] {
                b'>' => return Some(idx),
                b'=' => expect_val = true,
                b @ (b'"' | b'\'') if expect_val => { quote = Some(b); expect_val = false; }
                b if !b.is_ascii_whitespace() => expect_val = false,
                _ => {}
            }
        }
        idx += 1;
    }
    fallback_gt
}

pub(crate) fn parse_html_with(
    html: &str,
    keep_data_pills: bool,
    import_image: Option<&mut dyn FnMut(&str, Option<&str>) -> Option<HtmlPill>>,
) -> TextEdit {
    let (text, marks, blocks, soft_breaks) =
        with_html_parse_scratch(|scratch| parse_into(html, keep_data_pills, import_image, scratch));
    TextEdit::from_parsed_html(text, marks, blocks, soft_breaks)
}

fn parse_into(
    html: &str,
    keep_data_pills: bool,
    mut import_image: Option<&mut dyn FnMut(&str, Option<&str>) -> Option<HtmlPill>>,
    scratch: &mut HtmlParseScratch,
) -> (String, Vec<MarkRange>, Vec<Block>, Vec<u32>) {
    let mut text = String::new();
    let mut marks = InlineMarks::new(&mut scratch.added_arena, &mut scratch.suppressed_arena);
    let mut blocks: Vec<Block> = vec![Block::Paragraph];
    let mut soft_breaks: Vec<u32> = Vec::new();

    let stack = &mut scratch.stack;
    // Stack counters for known tags; lazy SipHash map for untrusted custom tag names.
    let mut known_open = [0u16; KNOWN_TAG_COUNT];
    let mut custom_open_tags: Option<HashMap<TagName, usize>> = None;
    let list_stack = &mut scratch.list_stack;
    let mut in_pre: usize = 0;
    let mut ws_mode = WhiteSpace::Normal;
    let mut in_quote: usize = 0;
    let mut in_li: usize = 0;
    let mut in_cell: usize = 0;
    let mut row_stack: Vec<bool> = Vec::new();
    // Whether the current line has been claimed by a block tag or text, whether that block is
    // still open awaiting its first content, and whether text/br has been written on this line.
    let mut line_has_block = false;
    let mut line_open = false;
    let mut line_has_content = false;

    let current_default_block = |list_stack: &[ListKind], in_pre: usize, in_quote: usize, in_li: usize| -> Block {
        if in_pre > 0 {
            Block::Code
        } else if in_li > 0 && let Some(&kind) = list_stack.last() {
            let level = (list_stack.len() - 1).min(MAX_LIST_LEVEL as usize) as u8;
            match kind {
                ListKind::Bullet => Block::Bullet(level),
                ListKind::Numbered => Block::Numbered(level),
            }
        } else if in_quote > 0 {
            Block::Quote
        } else {
            Block::Paragraph
        }
    };

    fn start_new_paragraph(
        text: &mut String, blocks: &mut Vec<Block>, marks: &mut InlineMarks<'_>,
        line_has_block: &mut bool, line_open: &mut bool, line_has_content: &mut bool,
        block: Block, in_pre: usize,
    ) {
        if (!*line_has_block || *line_open) && !*line_has_content {
            if let Some(last) = blocks.last_mut() {
                *last = block;
            }
            *line_has_block = true;
            *line_open = true;
            return;
        }
        let pos = text.len();
        marks.flush(pos, in_pre);
        text.push('\n');
        blocks.push(block);
        marks.restart(text.len());
        *line_has_block = true;
        *line_open = true;
        *line_has_content = false;
    }

    fn push_br(
        text: &mut String, blocks: &mut Vec<Block>, soft_breaks: &mut Vec<u32>,
        marks: &mut InlineMarks<'_>, in_pre: usize,
    ) {
        marks.flush(text.len(), in_pre);
        let blk = blocks.last().copied().unwrap_or(Block::Paragraph);
        text.push('\n');
        blocks.push(blk);
        if in_pre == 0 {
            soft_breaks.push((blocks.len() - 1) as u32);
        }
        marks.restart(text.len());
    }
    // A `<br>` (text and block counts where it fell) waiting to see whether text follows it.
    let mut deferred_br: Option<(usize, usize)> = None;

    let mut i = 0;
    let bytes = html.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'<' {
            // Comment `<!-- ... -->`
            if html[i..].starts_with("<!--") {
                if let Some(end) = html[i + 4..].find("-->") {
                    i += 4 + end + 3;
                } else {
                    break;
                }
                continue;
            }
            // Processing instruction or doctype `<!...>` / `<?...>`
            if html[i..].starts_with("<!") || html[i..].starts_with("<?") {
                if let Some(end) = html[i + 2..].find('>') {
                    i += 2 + end + 1;
                } else {
                    break;
                }
                continue;
            }
            let Some(close_angle) = find_tag_end(&html[i + 1..]) else {
                // Unclosed `<`, treat as literal text
                let decoded = decode_entities_cow(&html[i..]);
                text.push_str(&decoded);
                break;
            };
            let raw_tag = html[i + 1..i + 1 + close_angle].trim();
            i += 1 + close_angle + 1;

            if raw_tag.is_empty() {
                continue;
            }
            let is_closing = raw_tag.starts_with('/');
            let body = if is_closing {
                raw_tag.trim_start_matches('/').trim_end_matches('/').trim()
            } else {
                raw_tag
            };
            let tag_end = body
                .find(|c: char| c.is_whitespace() || c == '/')
                .unwrap_or(body.len());
            let raw_name = &body[..tag_end];
            let known = KnownTag::from_ascii_ci(raw_name);
            let is_void = known.is_some_and(KnownTag::is_void);
            let raw_attrs = &body[tag_end..];
            let (attrs, has_trailing_slash) = if is_closing { (raw_attrs, false) } else { split_trailing_slash(raw_attrs) };
            let self_closing = is_void || has_trailing_slash;

            if !is_closing && let Some(pat) = known.and_then(KnownTag::rawtext_end) {
                if !self_closing {
                    // Skip until matching `</tag>` (case-insensitive) on raw bytes so multi-byte
                    // UTF-8 inside rawtext is never sliced mid-character, requiring a tag delimiter
                    // immediately after `pat` so `</scripture>` / `</stylex>` do not close early.
                    let limit = bytes.len().saturating_sub(pat.len());
                    let mut search = i;
                    let mut found = None;
                    while search < limit {
                        search += find_swar(&bytes[search..limit], |w| swar_eq(w, b'<'), |b| b == b'<');
                        if search >= limit { break; }
                        let after = search + pat.len();
                        if bytes[search..after].eq_ignore_ascii_case(pat)
                            && (matches!(bytes[after], b'>' | b'/') || bytes[after].is_ascii_whitespace())
                        {
                            // No `>` after this means none after any later match either.
                            let gt = find_swar(&bytes[after..], |w| swar_eq(w, b'>'), |b| b == b'>');
                            if after + gt < bytes.len() { found = Some(after + gt + 1); }
                            break;
                        }
                        search += 1;
                    }
                    i = found.unwrap_or(bytes.len());
                }
                continue;
            }

            if !is_closing && known == Some(KnownTag::Br) {
                if deferred_br == Some((text.len(), blocks.len())) {
                    push_br(&mut text, &mut blocks, &mut soft_breaks, &mut marks, in_pre);
                    line_has_block = true;
                    line_open = true;
                }
                deferred_br = None;
                if in_pre > 0 {
                    push_br(&mut text, &mut blocks, &mut soft_breaks, &mut marks, in_pre);
                    line_has_content = false;
                } else {
                    // A `<br>` only breaks the line when something follows it in the same block,
                    // as browsers draw it: `<p>A<br></p>` is one line, `<p><br></p>` one blank line.
                    deferred_br = Some((text.len(), blocks.len()));
                    line_has_block = true;
                    line_open = true;
                    line_has_content = true;
                }
                continue;
            }

            if !is_closing && known == Some(KnownTag::Img) {
                if in_pre == 0
                    && !marks.has_active_pill()
                    && let Some(cb) = import_image.as_deref_mut()
                    && let Some(raw_src) = extract_attr(attrs, "src")
                {
                    let src = raw_src.trim_ascii();
                    if !src.is_empty() {
                        let alt = extract_attr(attrs, "alt");
                        if let Some(pill) = cb(src, alt.as_deref()) {
                            let (id, label) = pill.into_parts();
                            if !line_open {
                                let blk = current_default_block(list_stack, in_pre, in_quote, in_li);
                                if !line_has_block {
                                    if let Some(last) = blocks.last_mut() {
                                        *last = blk;
                                    }
                                } else {
                                    start_new_paragraph(
                                        &mut text,
                                        &mut blocks,
                                        &mut marks,
                                        &mut line_has_block,
                                        &mut line_open,
                                        &mut line_has_content,
                                        blk,
                                        in_pre,
                                    );
                                }
                            }
                            if deferred_br == Some((text.len(), blocks.len())) {
                                push_br(&mut text, &mut blocks, &mut soft_breaks, &mut marks, in_pre);
                            }
                            deferred_br = None;
                            let start = text.len();
                            text.push_str(&label);
                            let end = text.len();
                            marks.push_pill(start, end, id);
                            line_has_block = true;
                            line_open = true;
                            line_has_content = true;
                        }
                    }
                }
                continue;
            }

            // Self-closing and void tags never push a closing frame, so skip block-counter changes
            // and `marks.open` (preserving `<hr>`/`<hr/>` outside `<pre>`; `<br>`, `<img>`,
            // `<script>`, `<style>`, and `<head>` already returned above).
            if !is_closing && self_closing {
                if known == Some(KnownTag::Hr) && in_pre == 0 {
                    deferred_br = None;
                    start_new_paragraph(
                        &mut text,
                        &mut blocks,
                        &mut marks,
                        &mut line_has_block,
                        &mut line_open,
                        &mut line_has_content,
                        Block::Rule,
                        in_pre,
                    );
                    line_has_block = true;
                    line_open = false;
                    line_has_content = true;
                }
                continue;
            }

            // Deeper nesting than any real document keeps its text but not its tags, so a flood of
            // opening tags can't grow the stack without bound.
            if !is_closing && stack.len() >= MAX_DEPTH {
                continue;
            }

            if !is_closing {
                let block = match known {
                    Some(k @ (KnownTag::Ul | KnownTag::Ol)) => {
                        list_stack.push(if k == KnownTag::Ul { ListKind::Bullet } else { ListKind::Numbered });
                        // The first item takes a line still waiting for content (`<li><ul>`), not a finished one.
                        if line_has_content { line_open = false; }
                        None
                    }
                    Some(KnownTag::Li) => { in_li += 1; Some(current_default_block(list_stack, in_pre, in_quote, in_li)) }
                    Some(KnownTag::Blockquote) => { in_quote += 1; Some(current_default_block(list_stack, in_pre, in_quote, in_li)) }
                    Some(KnownTag::Pre) => { in_pre += 1; Some(Block::Code) }
                    Some(KnownTag::Table) => { if line_has_content { line_open = false; } None }
                    Some(KnownTag::Tr) => {
                        row_stack.push(false);
                        Some(current_default_block(list_stack, in_pre, in_quote, in_li))
                    }
                    Some(KnownTag::Th | KnownTag::Td) => {
                        in_cell += 1;
                        if in_pre == 0 && let Some(has_cell) = row_stack.last_mut() {
                            if *has_cell {
                                deferred_br = None;
                                text.push('\t');
                                line_has_content = true;
                            } else {
                                *has_cell = true;
                            }
                            line_has_block = true;
                            line_open = true;
                        }
                        None
                    }
                    Some(KnownTag::P | KnownTag::Div) => Some(current_default_block(list_stack, in_pre, in_quote, in_li)),
                    Some(k @ (KnownTag::H1 | KnownTag::H2 | KnownTag::H3 | KnownTag::H4 | KnownTag::H5 | KnownTag::H6)) => {
                        Some(if in_pre > 0 { Block::Code } else { Block::Heading(k as u8 - KnownTag::H1 as u8 + 1) })
                    }
                    _ => None,
                };
                if let Some(block) = block {
                    start_new_paragraph(&mut text, &mut blocks, &mut marks, &mut line_has_block, &mut line_open, &mut line_has_content, block, in_pre);
                }
                let prev_ws = ws_mode;
                let (tag_marks, tag_ws) = if in_pre > 0 {
                    (TagMarks::EMPTY, None)
                } else {
                    marks.open(known, attrs, text.len(), keep_data_pills)
                };
                if let Some(next_ws) = tag_ws {
                    ws_mode = next_ws;
                }
                let tag = match known {
                    Some(k) => { known_open[k as usize] = known_open[k as usize].saturating_add(1); TagKey::Known(k) }
                    None => {
                        let tag_name = TagName::new_lower(raw_name);
                        let custom = custom_open_tags.get_or_insert_default();
                        if let Some(count) = custom.get_mut(&tag_name) { *count += 1; } else { custom.insert(tag_name.clone(), 1); }
                        TagKey::Custom(tag_name)
                    }
                };
                stack.push(TagFrame { tag, marks: tag_marks, prev_ws });
            } else {
                // Closing tag
                let pos = text.len();
                let frame_idx = match known {
                    Some(k) => (known_open[k as usize] > 0)
                        .then(|| stack.iter().rposition(|f| matches!(f.tag, TagKey::Known(t) if t == k)))
                        .flatten(),
                    None => custom_open_tags.as_ref().and_then(|custom| {
                        let (mut tag_buf, mut tag_owned) = ([0u8; 32], String::new());
                        let tag = lower_ascii(raw_name, &mut tag_buf, &mut tag_owned);
                        custom.get(tag).is_some_and(|&n| n > 0)
                            .then(|| stack.iter().rposition(|f| matches!(&f.tag, TagKey::Custom(n) if n.as_str() == tag)))
                            .flatten()
                    }),
                };
                if let Some(frame_idx) = frame_idx {
                    while stack.len() > frame_idx {
                        let Some(frame) = stack.pop() else { break };
                        ws_mode = frame.prev_ws;
                        match &frame.tag {
                            TagKey::Known(k) => known_open[*k as usize] = known_open[*k as usize].saturating_sub(1),
                            TagKey::Custom(name) => if let Some(n) = custom_open_tags.as_mut().and_then(|m| m.get_mut(name)) {
                                *n = n.saturating_sub(1);
                            },
                        }
                        if !frame.marks.is_empty() {
                            debug_assert_eq!(in_pre, 0);
                            marks.close(frame.marks, pos, in_pre);
                        }
                        if let TagKey::Known(k) = frame.tag {
                            match k {
                                KnownTag::Ul | KnownTag::Ol => { list_stack.pop(); line_open = false; }
                                KnownTag::Li => { in_li = in_li.saturating_sub(1); line_open = false; }
                                KnownTag::Blockquote => { in_quote = in_quote.saturating_sub(1); line_open = false; }
                                KnownTag::Pre => {
                                    in_pre = in_pre.saturating_sub(1);
                                    if in_pre == 0 { marks.restart(pos); }
                                    line_open = false;
                                }
                                KnownTag::Table => line_open = false,
                                KnownTag::Tr => { row_stack.pop(); line_open = false; }
                                KnownTag::Th | KnownTag::Td => in_cell = in_cell.saturating_sub(1),
                                KnownTag::P | KnownTag::Div | KnownTag::H1 | KnownTag::H2
                                | KnownTag::H3 | KnownTag::H4 | KnownTag::H5 | KnownTag::H6 => line_open = false,
                                _ => {}
                            }
                        }
                    }
                }
            }
        } else {
            // Plain text node up to next `<`
            let next_lt = html[i..].find('<').map_or(bytes.len(), |off| i + off);
            let raw_slice = &html[i..next_lt];
            i = next_lt;
            let decoded = decode_entities_cow(raw_slice);
            if in_pre > 0 {
                append_pre_text(&decoded, &mut text, &mut blocks, &mut line_has_block, &mut line_open, &mut line_has_content);
            } else {
                let dec_bytes = decoded.as_bytes();
                let ws_end = dec_bytes.iter().take_while(|&&b| is_ascii_flow_ws(b)).count();
                // Skip a full UTF-8 scan whenever the first non-whitespace byte is ASCII.
                let all_ws = dec_bytes.get(ws_end)
                    .is_none_or(|&b| b >= 0x80 && decoded[ws_end..].chars().all(char::is_whitespace));
                let preserve_ws = ws_mode != WhiteSpace::Normal;
                // Outside `<pre>`: ignore pure inter-block whitespace between closed blocks.
                if !line_open
                    && all_ws
                    && (!line_has_block || line_has_content)
                    && (!preserve_ws
                        || next_is_block_child(html, i)
                        || (line_has_block && dec_bytes.iter().any(|&b| matches!(b, b'\r' | b'\n'))))
                {
                    continue;
                }
                if all_ws && !row_stack.is_empty() && in_cell == 0 { continue; }
                if line_open && !line_has_content && all_ws && next_is_block_child(html, i) {
                    continue;
                }
                if !line_open && !decoded.is_empty() && (!line_has_block || line_has_content) {
                    let blk = current_default_block(list_stack, in_pre, in_quote, in_li);
                    if !line_has_block {
                        if let Some(last) = blocks.last_mut() {
                            *last = blk;
                        }
                        line_has_block = true;
                        line_open = true;
                    } else if !all_ws || preserve_ws {
                        // Loose text after a closed block (`<p>A</p>B`) starts its own line.
                        start_new_paragraph(
                            &mut text,
                            &mut blocks,
                            &mut marks,
                            &mut line_has_block,
                            &mut line_open,
                            &mut line_has_content,
                            blk,
                            in_pre,
                        );
                    }
                }
                // Collapse ASCII whitespace runs to single spaces unless CSS preserves them.
                if all_ws && !preserve_ws {
                    if deferred_br == Some((text.len(), blocks.len())) {
                        continue;
                    }
                } else {
                    if deferred_br == Some((text.len(), blocks.len())) {
                        push_br(&mut text, &mut blocks, &mut soft_breaks, &mut marks, in_pre);
                    }
                    deferred_br = None;
                }
                let wrote = if preserve_ws {
                    append_preserved_text(&decoded, ws_mode, &mut text, &mut blocks, &mut soft_breaks, &mut marks)
                } else {
                    append_flow_text(&decoded, ws_end, &mut text)
                };
                if wrote {
                    (line_has_block, line_open, line_has_content) = (true, true, true);
                }
            }
        }
    }

    let marks = marks.finish(text.len(), in_pre);

    // Strip a single trailing newline inside `<pre>` if it left an empty trailing line
    if blocks.len() > 1
        && blocks.last() == Some(&Block::Code)
        && text.ends_with('\n')
        && !soft_breaks.contains(&((blocks.len() - 1) as u32))
    {
        text.pop();
        blocks.pop();
    }

    (text, marks, blocks, soft_breaks)
}

/// Bulk-appends printable ASCII (`0x20..=0x7E`) and tab runs inside `<pre>`, splitting `\r`/`\n`
/// into `Block::Code` lines while ignoring a single leading `\n` (or `\r\n`) after `<pre>`.
fn append_pre_text(
    decoded: &str, text: &mut String, blocks: &mut Vec<Block>,
    line_has_block: &mut bool, line_open: &mut bool, line_has_content: &mut bool,
) {
    let bytes = decoded.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let run_len = find_swar(&bytes[pos..], swar_non_pre_bulk, |b| !matches!(b, 0x20..=0x7e | b'\t'));
        if run_len > 0 {
            text.push_str(&decoded[pos..pos + run_len]);
            (*line_has_block, *line_open, *line_has_content) = (true, false, true);
            pos += run_len;
            if pos >= bytes.len() { break; }
        }
        let b = bytes[pos];
        if b == b'\r' {
            if bytes.get(pos + 1) != Some(&b'\n') {
                text.push('\n');
                blocks.push(Block::Code);
                (*line_has_block, *line_open, *line_has_content) = (true, false, false);
            }
            pos += 1;
        } else if b == b'\n' {
            if *line_open && !*line_has_content { *line_open = false; } else {
                text.push('\n');
                blocks.push(Block::Code);
                (*line_has_block, *line_open, *line_has_content) = (true, false, false);
            }
            pos += 1;
        } else if b < 0x80 {
            pos += 1;
        } else {
            let Some(ch) = decoded[pos..].chars().next() else { break };
            if !ch.is_control() {
                text.push(ch);
                (*line_has_block, *line_open, *line_has_content) = (true, false, true);
            }
            pos += ch.len_utf8();
        }
    }
}

/// Bulk-appends printable non-space ASCII runs (`0x21..=0x7E`), collapses whitespace to `' '`,
/// preserves NBSP (`U+00A0`), and drops other controls. Returns `true` iff any scalar was written.
fn append_flow_text(decoded: &str, ws_end: usize, text: &mut String) -> bool {
    let bytes = decoded.as_bytes();
    let mut prev_space = text.is_empty() || text.ends_with('\n') || text.ends_with(' ') || text.ends_with('\t');
    let mut wrote = false;
    if ws_end > 0 && !prev_space { text.push(' '); prev_space = true; wrote = true; }
    let mut pos = ws_end;
    while pos < bytes.len() {
        let run_len = find_swar(&bytes[pos..], swar_non_print, |b| !b.is_ascii_graphic());
        if run_len > 0 {
            text.push_str(&decoded[pos..pos + run_len]);
            (prev_space, wrote) = (false, true);
            pos += run_len;
            if pos >= bytes.len() { break; }
        }
        let b = bytes[pos];
        if is_ascii_flow_ws(b) {
            if !prev_space { text.push(' '); prev_space = true; wrote = true; }
            while pos < bytes.len() && is_ascii_flow_ws(bytes[pos]) { pos += 1; }
        } else if b < 0x80 {
            pos += 1;
        } else {
            let Some(ch) = decoded[pos..].chars().next() else { break };
            if ch == '\u{00a0}' || (!ch.is_whitespace() && !ch.is_control()) {
                text.push(ch);
                (prev_space, wrote) = (false, true);
            } else if ch.is_whitespace() && !prev_space {
                text.push(' ');
                (prev_space, wrote) = (true, true);
            }
            pos += ch.len_utf8();
        }
    }
    wrote
}

/// Splits a trailing self-closing `/` (outside quoted or unquoted attribute values) from `attrs`.
/// Follows HTML5 §13.2.5.38: a `/` at the end of an unquoted attribute value (such as
/// `<a href=https://example.com/>`) stays part of the attribute value instead of closing the tag.
fn split_trailing_slash(attrs: &str) -> (&str, bool) {
    if !attrs.ends_with('/') {
        return (attrs, false);
    }
    let bytes = attrs.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut trailing_slash = None;
    while i < len {
        trailing_slash = None;
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        if bytes[i] == b'/' {
            let start = i;
            while i < len && bytes[i] == b'/' {
                i += 1;
            }
            if i == len {
                trailing_slash = Some(start);
            }
            continue;
        }
        while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'/' {
            i += 1;
        }
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            i += 1;
            while i < len && bytes[i] != quote {
                i += 1;
            }
            if i < len {
                i += 1;
            }
        } else {
            while i < len && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
        }
    }
    match trailing_slash {
        Some(start) => (attrs[..start].trim_end(), true),
        None => (attrs, false),
    }
}

#[cfg(test)]
mod fast_tests;
#[cfg(test)]
mod paste_fast_tests;
