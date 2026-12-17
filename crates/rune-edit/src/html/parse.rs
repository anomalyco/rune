//! Safe HTML fragment parser into [`TextEdit`].

mod marks;
#[cfg(test)]
mod tests;

use super::{HtmlPill, ListKind, decode_entities, extract_attr};
use crate::{Block, MAX_LIST_LEVEL, TextEdit};
use marks::{InlineMarks, TagMarks};

const MAX_DEPTH: usize = 512;

struct TagFrame {
    tag: String,
    marks: TagMarks,
}

/// Finds the closing `>` of an HTML tag in `rest` (immediately after `<`), ignoring `>` inside
/// quoted attribute values (`"..."` / `'...'`).
///
/// If a quote is unclosed before EOF, falls back to the first `>` seen inside that unclosed quote
/// (or `None` if no `>` exists). Because an unclosed quote means that quote character never recurs
/// in the remainder of `rest`, this fallback can trigger at most twice per document (once per
/// quote character), keeping parsing strictly `O(N)`.
fn find_tag_end(rest: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    let mut expect_val = false;
    let mut fallback_gt: Option<usize> = None;
    for (idx, &b) in rest.as_bytes().iter().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
                expect_val = false;
                fallback_gt = None;
            } else if b == b'>' && fallback_gt.is_none() {
                fallback_gt = Some(idx);
            }
        } else if b == b'>' {
            return Some(idx);
        } else if b == b'=' {
            expect_val = true;
        } else if expect_val && (b == b'"' || b == b'\'') {
            quote = Some(b);
            expect_val = false;
        } else if !b.is_ascii_whitespace() {
            expect_val = false;
        }
    }
    fallback_gt
}

/// Reports whether a trailing `/` in `raw_tail` (the part of an opening tag after the tag name) is
/// a self-closing marker rather than part of an unquoted attribute value.
///
/// Matches `/` immediately after the tag name (`<b/>`), after ASCII whitespace (`<a href=x />`),
/// after a valueless attribute name (`<b class/>`, `<ul hidden/>`), or immediately after a closing
/// attribute quote (`<a href="x"/>`). Returns `false` when the `/` belongs to an unquoted or
/// unclosed-quote attribute value (`<a href=https://example.com/>`).
fn has_self_closing_slash(raw_tail: &str) -> bool {
    enum AttrState {
        ReadyOrName,
        BeforeVal,
        Quoted(u8),
        UnquotedVal,
    }

    let Some(before) = raw_tail.strip_suffix('/') else {
        return false;
    };
    let mut state = AttrState::ReadyOrName;
    for &b in before.as_bytes() {
        state = match state {
            AttrState::ReadyOrName => {
                if b == b'=' {
                    AttrState::BeforeVal
                } else {
                    AttrState::ReadyOrName
                }
            }
            AttrState::BeforeVal => {
                if b.is_ascii_whitespace() {
                    AttrState::BeforeVal
                } else if b == b'"' || b == b'\'' {
                    AttrState::Quoted(b)
                } else {
                    AttrState::UnquotedVal
                }
            }
            AttrState::Quoted(q) => {
                if b == q {
                    AttrState::ReadyOrName
                } else {
                    AttrState::Quoted(q)
                }
            }
            AttrState::UnquotedVal => {
                if b.is_ascii_whitespace() {
                    AttrState::ReadyOrName
                } else {
                    AttrState::UnquotedVal
                }
            }
        };
    }
    matches!(state, AttrState::ReadyOrName)
}

pub(crate) fn parse_html_with(
    html: &str,
    keep_data_pills: bool,
    mut import_image: Option<&mut dyn FnMut(&str, Option<&str>) -> Option<HtmlPill>>,
) -> TextEdit {
    let mut text = String::new();
    let mut marks = InlineMarks::default();
    let mut blocks: Vec<Block> = vec![Block::Paragraph];
    let mut soft_breaks: Vec<u32> = Vec::new();

    let mut stack: Vec<TagFrame> = Vec::new();
    // Open frames per tag name, so a stray closing tag never scans the whole stack.
    let mut open_tags: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut list_stack: Vec<ListKind> = Vec::new();
    let mut in_pre: usize = 0;
    let mut in_quote: usize = 0;
    let mut in_li: usize = 0;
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

    let start_new_paragraph = |text: &mut String,
                               blocks: &mut Vec<Block>,
                               marks: &mut InlineMarks,
                               line_has_block: &mut bool,
                               line_open: &mut bool,
                               line_has_content: &mut bool,
                               block: Block,
                               in_pre: usize| {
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
    };

    let push_br = |text: &mut String,
                   blocks: &mut Vec<Block>,
                   soft_breaks: &mut Vec<u32>,
                   marks: &mut InlineMarks,
                   in_pre: usize| {
        marks.flush(text.len(), in_pre);
        let blk = blocks.last().copied().unwrap_or(Block::Paragraph);
        text.push('\n');
        blocks.push(blk);
        if in_pre == 0 {
            soft_breaks.push((blocks.len() - 1) as u32);
        }
        marks.restart(text.len());
    };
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
                let decoded = decode_entities(&html[i..]);
                text.push_str(&decoded);
                break;
            };
            let raw_tag = html[i + 1..i + 1 + close_angle].trim();
            i += 1 + close_angle + 1;

            if raw_tag.is_empty() {
                continue;
            }
            let is_closing = raw_tag.starts_with('/');
            let open_body = raw_tag.trim_start_matches('/').trim_start();
            let tag_end = open_body
                .find(|c: char| c.is_whitespace() || c == '/')
                .unwrap_or(open_body.len());
            let raw_name = &open_body[..tag_end];
            let mut tag_buf = [0u8; 32];
            let tag_owned: String;
            let tag: &str = if !raw_name.bytes().any(|b| b.is_ascii_uppercase()) {
                raw_name
            } else if raw_name.is_ascii() && raw_name.len() <= tag_buf.len() {
                for (dst, &src) in tag_buf.iter_mut().zip(raw_name.as_bytes()) {
                    *dst = src.to_ascii_lowercase();
                }
                std::str::from_utf8(&tag_buf[..raw_name.len()]).unwrap_or(raw_name)
            } else {
                tag_owned = raw_name.to_ascii_lowercase();
                &tag_owned
            };
            let raw_tail = &open_body[tag_end..];
            let is_void = matches!(
                tag,
                "area"
                    | "base"
                    | "br"
                    | "col"
                    | "embed"
                    | "hr"
                    | "img"
                    | "input"
                    | "link"
                    | "meta"
                    | "source"
                    | "track"
                    | "wbr"
            );
            let trailing_self_close = !is_closing && has_self_closing_slash(raw_tail);
            let self_closing = is_void || trailing_self_close;
            let attrs = if trailing_self_close || is_void {
                raw_tail.strip_suffix('/').unwrap_or(raw_tail).trim()
            } else {
                raw_tail.trim()
            };

            if !is_closing
                && let Some(pat) = match tag {
                    "script" => Some(&b"</script"[..]),
                    "style" => Some(&b"</style"[..]),
                    "head" => Some(&b"</head"[..]),
                    _ => None,
                }
            {
                if !self_closing {
                    // Skip until matching `</tag>` (case-insensitive) on raw bytes so multi-byte
                    // UTF-8 inside rawtext is never sliced mid-character, requiring a tag delimiter
                    // immediately after `pat` so `</scripture>` / `</stylex>` do not close early.
                    let mut search = i;
                    let mut found = None;
                    while search + pat.len() < bytes.len() {
                        let after = search + pat.len();
                        if bytes[search..after].eq_ignore_ascii_case(pat)
                            && (matches!(bytes[after], b'>' | b'/') || bytes[after].is_ascii_whitespace())
                        {
                            // No `>` after this means none after any later match either.
                            found = bytes[after..].iter().position(|&b| b == b'>').map(|gt| after + gt + 1);
                            break;
                        }
                        search += 1;
                    }
                    i = found.unwrap_or(bytes.len());
                }
                continue;
            }

            if !is_closing && tag == "br" {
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

            if !is_closing && tag == "img" {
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
                                let blk = current_default_block(&list_stack, in_pre, in_quote, in_li);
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

            if !is_closing && tag == "hr" {
                if in_pre == 0 {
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

            // Self-closing and remaining void tags carry no children and never push onto `stack`,
            // so skip mutating nesting or inline mark state. A self-closing block tag still ends
            // the current line so following text starts a fresh paragraph (e.g. `a<p/>b`).
            if !is_closing && self_closing {
                if line_has_content
                    && matches!(
                        tag,
                        "ul" | "ol"
                            | "li"
                            | "blockquote"
                            | "pre"
                            | "p"
                            | "div"
                            | "h1"
                            | "h2"
                            | "h3"
                            | "h4"
                            | "h5"
                            | "h6"
                    )
                {
                    line_open = false;
                }
                continue;
            }

            // Deeper nesting than any real document keeps its text but not its tags, so a flood of
            // opening tags can't grow the stack without bound.
            if !is_closing && stack.len() >= MAX_DEPTH {
                continue;
            }

            if !is_closing {
                let block = match tag {
                    "ul" | "ol" => {
                        list_stack.push(if tag == "ul" {
                            ListKind::Bullet
                        } else {
                            ListKind::Numbered
                        });
                        // The first item takes a line still waiting for content (`<li><ul>`), but
                        // never a finished one, even if it was blank (`<p></p><ul>`).
                        if line_has_content {
                            line_open = false;
                        }
                        None
                    }
                    "li" => {
                        in_li += 1;
                        Some(current_default_block(&list_stack, in_pre, in_quote, in_li))
                    }
                    "blockquote" => {
                        in_quote += 1;
                        Some(current_default_block(&list_stack, in_pre, in_quote, in_li))
                    }
                    "pre" => {
                        in_pre += 1;
                        Some(Block::Code)
                    }
                    "p" | "div" => Some(current_default_block(&list_stack, in_pre, in_quote, in_li)),
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        let level = tag.as_bytes()[1] - b'0';
                        Some(if in_pre > 0 { Block::Code } else { Block::Heading(level) })
                    }
                    _ => None,
                };
                if let Some(block) = block {
                    start_new_paragraph(
                        &mut text,
                        &mut blocks,
                        &mut marks,
                        &mut line_has_block,
                        &mut line_open,
                        &mut line_has_content,
                        block,
                        in_pre,
                    );
                }

                let tag_marks = marks.open(tag, attrs, text.len(), in_pre, keep_data_pills);
                if let Some(count) = open_tags.get_mut(tag) {
                    *count += 1;
                } else {
                    open_tags.insert(tag.to_owned(), 1);
                }
                stack.push(TagFrame {
                    tag: tag.to_owned(),
                    marks: tag_marks,
                });
            } else {
                // Closing tag
                let pos = text.len();
                let open = open_tags.get(tag).is_some_and(|&n| n > 0);
                if let Some(frame_idx) = open.then(|| stack.iter().rposition(|f| f.tag == tag)).flatten() {
                    while stack.len() > frame_idx {
                        let frame = stack.pop().unwrap();
                        if let Some(n) = open_tags.get_mut(&frame.tag) {
                            *n -= 1;
                        }
                        marks.close(frame.marks, pos, in_pre);
                        match frame.tag.as_str() {
                            "ul" | "ol" => {
                                list_stack.pop();
                                line_open = false;
                            }
                            "li" => {
                                in_li = in_li.saturating_sub(1);
                                line_open = false;
                            }
                            "blockquote" => {
                                in_quote = in_quote.saturating_sub(1);
                                line_open = false;
                            }
                            "pre" => {
                                in_pre = in_pre.saturating_sub(1);
                                line_open = false;
                            }
                            "p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                                line_open = false;
                            }
                            _ => {}
                        }
                    }
                }
            }
        } else {
            // Plain text node up to next `<`
            let next_lt = html[i..].find('<').map_or(bytes.len(), |off| i + off);
            let raw_slice = &html[i..next_lt];
            i = next_lt;
            let decoded = decode_entities(raw_slice);
            if in_pre > 0 {
                // Inside `<pre>`, preserve whitespace and split newlines into `Block::Code` paragraphs.
                let mut chars = decoded.chars().peekable();
                while let Some(c) = chars.next() {
                    if c == '\r' {
                        if chars.peek() == Some(&'\n') {
                            continue;
                        }
                        text.push('\n');
                        blocks.push(Block::Code);
                        line_has_block = true;
                        line_open = false;
                        line_has_content = false;
                    } else if c == '\n' {
                        // Ignore a single leading newline immediately after `<pre>`
                        if line_open && !line_has_content {
                            line_open = false;
                            continue;
                        }
                        text.push('\n');
                        blocks.push(Block::Code);
                        line_has_block = true;
                        line_open = false;
                        line_has_content = false;
                    } else if c == '\t' || !c.is_control() {
                        text.push(c);
                        line_has_block = true;
                        line_open = false;
                        line_has_content = true;
                    }
                }
            } else {
                // `decoded` does not change below: scan it for non-whitespace once, not up to four times.
                let all_ws = decoded.chars().all(char::is_whitespace);
                // Outside `<pre>`: ignore pure inter-block whitespace if we're between closed blocks and a `<` follows
                if !line_open && all_ws && (!line_has_block || line_has_content) {
                    continue;
                }
                if line_open && !line_has_content && all_ws && i < bytes.len() && html[i..].starts_with('<') {
                    // Check if the next tag is a block child like `<p>` or `<li>` inside `<blockquote>` or `<ul>`
                    let rest_tag = html[i + 1..].trim_start();
                    let next_is_block = ["p", "div", "ul", "ol", "li", "blockquote", "pre", "h1", "h2", "h3", "h4", "h5", "h6", "hr"]
                        .iter()
                        .any(|b| {
                            rest_tag.len() >= b.len()
                                && rest_tag.is_char_boundary(b.len())
                                && rest_tag[..b.len()].eq_ignore_ascii_case(b)
                                && rest_tag[b.len()..].starts_with(|c: char| c.is_whitespace() || c == '>' || c == '/')
                        });
                    if next_is_block {
                        continue;
                    }
                }
                if !line_open && !decoded.is_empty() && (!line_has_block || line_has_content) {
                    let blk = current_default_block(&list_stack, in_pre, in_quote, in_li);
                    if !line_has_block {
                        if let Some(last) = blocks.last_mut() {
                            *last = blk;
                        }
                        line_has_block = true;
                        line_open = true;
                    } else if !all_ws {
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
                // Collapse ASCII whitespace runs (newlines/tabs/spaces) to single spaces in HTML flow
                if all_ws {
                    if deferred_br == Some((text.len(), blocks.len())) {
                        continue;
                    }
                } else {
                    if deferred_br == Some((text.len(), blocks.len())) {
                        push_br(&mut text, &mut blocks, &mut soft_breaks, &mut marks, in_pre);
                    }
                    deferred_br = None;
                }
                let mut prev_space = text.is_empty() || text.ends_with('\n') || text.ends_with(' ');
                for ch in decoded.chars() {
                    if ch == '\u{00a0}' {
                        text.push('\u{00a0}');
                        prev_space = false;
                        line_has_block = true;
                        line_open = true;
                        line_has_content = true;
                    } else if ch.is_whitespace() {
                        if !prev_space {
                            text.push(' ');
                            prev_space = true;
                            line_has_block = true;
                            line_open = true;
                            line_has_content = true;
                        }
                    } else if !ch.is_control() {
                        text.push(ch);
                        prev_space = false;
                        line_has_block = true;
                        line_open = true;
                        line_has_content = true;
                    }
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

    TextEdit::from_parsed_html(text, marks, blocks, soft_breaks)
}
