//! Minimal `<details>` / `<summary>` HTML tag scanner for [`super::super::Dialect::details`].
//!
//! Only `<details>`, `</details>`, `<summary>`, and `</summary>` are recognised; all other raw
//! HTML continues to be dropped (or drawn literally when `html_as_text` is also enabled).

use super::builder::{Builder, Container, MAX_ELEMENT_DEPTH};
use super::map::{DetailsMeta, QuoteMeta};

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
/// carried a `<details>`/`<summary>` tag or fed an active `<summary>`.
pub(super) fn handle_html(b: &mut Builder, html: &str) -> bool {
    if b.in_summary.is_none() && !contains_details_or_summary_tag(html) {
        return false;
    }
    let mut pos = 0;
    while pos < html.len() {
        let Some(rel) = html[pos..].find('<') else {
            push_segment(b, &html[pos..]);
            break;
        };
        let lt = pos + rel;
        if lt > pos {
            push_segment(b, &html[pos..lt]);
        }
        let Some(gt) = find_tag_end(html, lt + 1) else {
            push_segment(b, &html[lt..]);
            break;
        };
        match classify_tag(&html[lt + 1..gt]) {
            TagKind::OpenDetails { open_attr } => {
                finish_summary(b);
                b.flush_inline();
                if b.depth() + 2 <= MAX_ELEMENT_DEPTH && b.layout_fits(2) {
                    let index = b.next_details;
                    b.next_details += 1;
                    let meta = QuoteMeta::Details(Box::new(DetailsMeta {
                        index,
                        summary: String::new(),
                        open_attr,
                        unclosed: false,
                    }));
                    b.stack.push((Container::Quote(meta), Vec::new(), Vec::new()));
                }
            }
            TagKind::OpenSummary => {
                let wants_summary = matches!(
                    b.stack.last(),
                    Some((Container::Quote(QuoteMeta::Details(d)), _, _)) if d.summary.is_empty()
                );
                if wants_summary {
                    b.flush_inline();
                    b.in_summary = Some(String::new());
                }
            }
            TagKind::CloseSummary => finish_summary(b),
            TagKind::CloseDetails => {
                finish_summary(b);
                b.flush_inline();
                if matches!(b.stack.last(), Some((Container::Quote(QuoteMeta::Details(_)), _, _))) {
                    b.pop_container();
                }
            }
            TagKind::Other => {}
        }
        pos = gt + 1;
    }
    true
}

fn push_segment(b: &mut Builder, seg: &str) {
    if let Some(buf) = b.in_summary.as_mut() {
        buf.push_str(seg);
        return;
    }
    let trimmed = seg.trim();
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

/// Flushes an active `<summary>` buffer into the enclosing `<details>` container, if any.
pub(super) fn finish_summary(b: &mut Builder) {
    if let Some(buf) = b.in_summary.take()
        && let Some((Container::Quote(QuoteMeta::Details(d)), _, _)) = b.stack.last_mut()
    {
        let s = buf.trim();
        if !s.is_empty() {
            d.summary = s.to_owned();
        }
    }
}

/// Closes any unclosed `<details>` containers sitting directly on top of `b.stack` before an
/// enclosing Markdown container (block quote, list item, or list) pops.
pub(super) fn close_open_details(b: &mut Builder) {
    finish_summary(b);
    while matches!(b.stack.last(), Some((Container::Quote(QuoteMeta::Details(_)), _, _))) {
        b.pop_container();
    }
}