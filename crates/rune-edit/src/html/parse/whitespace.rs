//! Whitespace-preserving HTML flow-text helpers for [`super::parse_html_with`].

use super::marks::InlineMarks;
use super::{KnownTag, MAX_KNOWN_TAG_LEN, find_swar, is_ascii_flow_ws, swar_non_pre_bulk};
use crate::Block;
use crate::html::WhiteSpace;

/// Returns `true` when `html[i..]` starts with an opening block-level tag (ignoring leading
/// whitespace after `<`), used to skip inter-block formatting whitespace.
pub(super) fn next_is_block_child(html: &str, i: usize) -> bool {
    if i >= html.len() || !html[i..].starts_with('<') {
        return false;
    }
    let rest_tag = html[i + 1..].trim_start();
    let name_end = rest_tag
        .as_bytes()
        .iter()
        .take(MAX_KNOWN_TAG_LEN)
        .position(|&b| b >= 0x80 || is_ascii_flow_ws(b) || b == b'>' || b == b'/')
        .unwrap_or(rest_tag.len().min(MAX_KNOWN_TAG_LEN));
    rest_tag[name_end..].starts_with(|c: char| c.is_whitespace() || c == '>' || c == '/')
        && KnownTag::from_ascii_ci(&rest_tag[..name_end]).is_some_and(KnownTag::is_block_child)
}

/// Appends text inside a CSS `white-space`-preserving element outside `<pre>`, keeping spaces
/// and tabs verbatim while preserving the current block kind and active inline marks.
pub(super) fn append_preserved_text(
    decoded: &str,
    mode: WhiteSpace,
    text: &mut String,
    blocks: &mut Vec<Block>,
    soft_breaks: &mut Vec<u32>,
    marks: &mut InlineMarks<'_>,
) -> bool {
    let bytes = decoded.as_bytes();
    let mut pos = 0usize;
    let mut wrote = false;
    while pos < bytes.len() {
        let run_len = find_swar(&bytes[pos..], swar_non_pre_bulk, |b| !matches!(b, 0x20..=0x7e | b'\t'));
        if run_len > 0 {
            text.push_str(&decoded[pos..pos + run_len]);
            wrote = true;
            pos += run_len;
            if pos >= bytes.len() {
                break;
            }
        }
        let b = bytes[pos];
        if b == b'\r' || b == b'\n' {
            if b == b'\r' && bytes.get(pos + 1) == Some(&b'\n') {
                pos += 1;
                continue;
            }
            if mode == WhiteSpace::Pre {
                marks.flush(text.len(), 0);
                let blk = blocks.last().copied().unwrap_or(Block::Paragraph);
                text.push('\n');
                blocks.push(blk);
                soft_breaks.push((blocks.len() - 1) as u32);
                marks.restart(text.len());
            } else {
                text.push(' ');
            }
            wrote = true;
            pos += 1;
        } else if b < 0x80 {
            pos += 1;
        } else {
            let Some(ch) = decoded[pos..].chars().next() else { break };
            if !ch.is_control() {
                text.push(ch);
                wrote = true;
            }
            pos += ch.len_utf8();
        }
    }
    wrote
}
