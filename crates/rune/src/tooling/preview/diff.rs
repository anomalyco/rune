#![forbid(unsafe_code)]

//! Deterministic static HTML/CSS extraction, script-tag stripping, and per-viewport diff stats.

use std::collections::BTreeMap;

use super::manifest::ViewportDiffStats;

const MAX_SAMPLE_CHANGES: usize = 12;
const MAX_SAMPLE_CHARS: usize = 160;

/// Borrowed inputs for [`compute_viewport_diff`].
#[derive(Debug, Clone, Copy)]
pub struct ViewportDiffInput<'a> {
    pub width_px: u32,
    pub head_html: &'a str,
    pub head_css: &'a str,
    pub head_nodes: usize,
    pub baseline_html: Option<&'a str>,
    pub baseline_css: Option<&'a str>,
    pub baseline_nodes: Option<usize>,
}

/// Counts opening HTML elements inside `html`, skipping comments, doctypes, and closing tags.
pub fn count_html_elements(html: &str) -> usize {
    let bytes = html.as_bytes();
    let mut i = 0;
    let mut count = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if html[i..].starts_with("<!--") {
            if let Some(end) = html[i + 4..].find("-->") {
                i += 4 + end + 3;
                continue;
            }
            break;
        }
        let Some(&next) = bytes.get(i + 1) else {
            break;
        };
        if next.is_ascii_alphabetic() {
            count += 1;
        }
        if let Some(end) = find_tag_end(bytes, i + 1) {
            i = end + 1;
        } else {
            break;
        }
    }
    count
}

/// Strips `<script ...>...</script>` blocks (case-insensitive) from exported HTML fragments so
/// static snapshot frames remain pure markup even when read from arbitrary capture directories.
pub fn strip_script_tags(html: &str) -> String {
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len());
    let mut cursor = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' && starts_with_tag_ci(bytes, i + 1, b"script") {
            out.push_str(&html[cursor..i]);
            let search_from = find_tag_end(bytes, i + 1).map_or(bytes.len(), |end| end + 1);
            if let Some(close_end) = find_closing_tag_end_ci(bytes, search_from, b"script") {
                cursor = close_end;
                i = close_end;
            } else {
                // Unclosed `<script>` consumes the remainder defensively.
                cursor = bytes.len();
                break;
            }
        } else {
            i += 1;
        }
    }
    if cursor < html.len() {
        out.push_str(&html[cursor..]);
    }
    out
}

/// Splits a standalone exported HTML page (such as `rune --html` output) into `(body_html, css)`.
///
/// Extracts all `<style ...>...</style>` blocks into `css`, isolates `<body>...</body>` when
/// present, and strips `<script>` blocks from the resulting markup.
pub fn split_exported_html(raw_html: &str) -> (String, String) {
    let cleaned = strip_script_tags(raw_html);
    let bytes = cleaned.as_bytes();
    let mut css = String::new();
    let mut without_styles = String::with_capacity(cleaned.len());
    let mut cursor = 0;
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'<' && starts_with_tag_ci(bytes, i + 1, b"style") {
            without_styles.push_str(&cleaned[cursor..i]);
            let Some(open_end) = find_tag_end(bytes, i + 1) else {
                cursor = bytes.len();
                break;
            };
            let content_start = open_end + 1;
            if let Some((close_start, close_end)) =
                find_closing_tag_span_ci(bytes, content_start, b"style")
            {
                let block = cleaned[content_start..close_start].trim();
                if !block.is_empty() {
                    if !css.is_empty() {
                        css.push('\n');
                    }
                    css.push_str(block);
                }
                cursor = close_end;
                i = close_end;
            } else {
                cursor = bytes.len();
                break;
            }
        } else {
            i += 1;
        }
    }
    if cursor < cleaned.len() {
        without_styles.push_str(&cleaned[cursor..]);
    }

    let body =
        extract_body_inner(&without_styles).unwrap_or_else(|| without_styles.trim().to_owned());
    (strip_script_tags(&body), css)
}

/// Extracts trimmed, entity-decoded visible text runs from an HTML fragment.
pub fn extract_visible_text_tokens(html: &str) -> Vec<String> {
    let cleaned = strip_script_tags(html);
    let bytes = cleaned.as_bytes();
    let mut tokens = Vec::new();
    let mut buf = String::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            flush_text_token(&mut buf, &mut tokens);
            if cleaned[i..].starts_with("<!--") {
                if let Some(end) = cleaned[i + 4..].find("-->") {
                    i += 4 + end + 3;
                    continue;
                }
                break;
            }
            if starts_with_tag_ci(bytes, i + 1, b"style") {
                let after = find_tag_end(bytes, i + 1).map_or(bytes.len(), |end| end + 1);
                i = find_closing_tag_end_ci(bytes, after, b"style").unwrap_or(bytes.len());
                continue;
            }
            if let Some(end) = find_tag_end(bytes, i + 1) {
                i = end + 1;
                continue;
            }
            break;
        }
        if let Some(ch) = cleaned[i..].chars().next() {
            buf.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    flush_text_token(&mut buf, &mut tokens);
    tokens
}

/// Computes deterministic O(N log N) static diff statistics for a single viewport width.
pub fn compute_viewport_diff(input: ViewportDiffInput<'_>) -> ViewportDiffStats {
    let head_html_bytes = u64::try_from(input.head_html.len()).unwrap_or(u64::MAX);
    let head_css_bytes = u64::try_from(input.head_css.len()).unwrap_or(u64::MAX);

    let (base_html, base_css, base_nodes) = match (input.baseline_html, input.baseline_css) {
        (Some(bh), Some(bc)) => (
            bh,
            bc,
            input
                .baseline_nodes
                .unwrap_or_else(|| count_html_elements(bh)),
        ),
        (Some(bh), None) => (
            bh,
            "",
            input
                .baseline_nodes
                .unwrap_or_else(|| count_html_elements(bh)),
        ),
        (None, Some(bc)) => ("", bc, input.baseline_nodes.unwrap_or(0)),
        (None, None) => {
            return ViewportDiffStats {
                width_px: input.width_px,
                head_nodes: input.head_nodes,
                baseline_nodes: 0,
                node_delta: saturating_delta_usize(input.head_nodes, 0),
                head_html_bytes,
                baseline_html_bytes: 0,
                html_byte_delta: saturating_delta_u64(head_html_bytes, 0),
                head_css_bytes,
                baseline_css_bytes: 0,
                css_byte_delta: saturating_delta_u64(head_css_bytes, 0),
                html_identical: false,
                css_identical: false,
                added_lines: split_markup_units(input.head_html).len(),
                removed_lines: 0,
                text_added: extract_visible_text_tokens(input.head_html).len(),
                text_removed: 0,
                sample_changes: Vec::new(),
            };
        }
    };

    let baseline_html_bytes = u64::try_from(base_html.len()).unwrap_or(u64::MAX);
    let baseline_css_bytes = u64::try_from(base_css.len()).unwrap_or(u64::MAX);
    let html_identical = input.head_html == base_html;
    let css_identical = input.head_css == base_css;

    let (added_lines, removed_lines) = if html_identical {
        (0, 0)
    } else {
        multiset_delta(
            &split_markup_units(base_html),
            &split_markup_units(input.head_html),
        )
    };

    let base_text = extract_visible_text_tokens(base_html);
    let head_text = extract_visible_text_tokens(input.head_html);
    let (text_added, text_removed, sample_changes) = if html_identical {
        (0, 0, Vec::new())
    } else {
        diff_text_samples(&base_text, &head_text)
    };

    ViewportDiffStats {
        width_px: input.width_px,
        head_nodes: input.head_nodes,
        baseline_nodes: base_nodes,
        node_delta: saturating_delta_usize(input.head_nodes, base_nodes),
        head_html_bytes,
        baseline_html_bytes,
        html_byte_delta: saturating_delta_u64(head_html_bytes, baseline_html_bytes),
        head_css_bytes,
        baseline_css_bytes,
        css_byte_delta: saturating_delta_u64(head_css_bytes, baseline_css_bytes),
        html_identical,
        css_identical,
        added_lines,
        removed_lines,
        text_added,
        text_removed,
        sample_changes,
    }
}

fn saturating_delta_u64(head: u64, base: u64) -> i64 {
    if head >= base {
        i64::try_from(head - base).unwrap_or(i64::MAX)
    } else {
        let diff = base - head;
        i64::try_from(diff).map_or(i64::MIN, |d| -d)
    }
}

fn saturating_delta_usize(head: usize, base: usize) -> i64 {
    saturating_delta_u64(
        u64::try_from(head).unwrap_or(u64::MAX),
        u64::try_from(base).unwrap_or(u64::MAX),
    )
}

fn split_markup_units(html: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let bytes = html.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'>' || b == b'\n' {
            let piece = html[start..=idx].trim();
            if !piece.is_empty() {
                out.push(piece);
            }
            start = idx + 1;
        }
    }
    if start < html.len() {
        let tail = html[start..].trim();
        if !tail.is_empty() {
            out.push(tail);
        }
    }
    out
}

fn multiset_delta(base: &[&str], head: &[&str]) -> (usize, usize) {
    let mut counts: BTreeMap<&str, isize> = BTreeMap::new();
    for &item in base {
        *counts.entry(item).or_insert(0) -= 1;
    }
    for &item in head {
        *counts.entry(item).or_insert(0) += 1;
    }
    let mut added = 0usize;
    let mut removed = 0usize;
    for delta in counts.into_values() {
        if delta > 0 {
            added = added.saturating_add(delta.unsigned_abs());
        } else if delta < 0 {
            removed = removed.saturating_add(delta.unsigned_abs());
        }
    }
    (added, removed)
}

fn diff_text_samples(base: &[String], head: &[String]) -> (usize, usize, Vec<String>) {
    let mut counts: BTreeMap<&str, isize> = BTreeMap::new();
    for item in base {
        *counts.entry(item.as_str()).or_insert(0) -= 1;
    }
    for item in head {
        *counts.entry(item.as_str()).or_insert(0) += 1;
    }
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut samples = Vec::new();
    for (token, delta) in counts {
        if delta > 0 {
            added = added.saturating_add(delta.unsigned_abs());
            if samples.len() < MAX_SAMPLE_CHANGES {
                samples.push(format!("+ {}", truncate_chars(token, MAX_SAMPLE_CHARS)));
            }
        } else if delta < 0 {
            removed = removed.saturating_add(delta.unsigned_abs());
            if samples.len() < MAX_SAMPLE_CHANGES {
                samples.push(format!("- {}", truncate_chars(token, MAX_SAMPLE_CHARS)));
            }
        }
    }
    (added, removed, samples)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (count, ch) in s.chars().enumerate() {
        if count >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn flush_text_token(buf: &mut String, out: &mut Vec<String>) {
    let collapsed: String = buf.split_whitespace().collect::<Vec<_>>().join(" ");
    buf.clear();
    if collapsed.is_empty() {
        return;
    }
    let decoded = decode_basic_entities(&collapsed);
    if !decoded.is_empty() {
        out.push(decoded);
    }
}

fn decode_basic_entities(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn extract_body_inner(html: &str) -> Option<String> {
    let bytes = html.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' && starts_with_tag_ci(bytes, i + 1, b"body") {
            let open_end = find_tag_end(bytes, i + 1)?;
            let start = open_end + 1;
            let end = find_closing_tag_span_ci(bytes, start, b"body")
                .map_or(bytes.len(), |(close_start, _)| close_start);
            return Some(html[start..end].trim().to_owned());
        }
        i += 1;
    }
    None
}

fn starts_with_tag_ci(bytes: &[u8], start: usize, tag: &[u8]) -> bool {
    let Some(slice) = bytes.get(start..start + tag.len()) else {
        return false;
    };
    if !slice.eq_ignore_ascii_case(tag) {
        return false;
    }
    match bytes.get(start + tag.len()) {
        None => true,
        Some(&b) => b.is_ascii_whitespace() || matches!(b, b'>' | b'/'),
    }
}

fn find_tag_end(bytes: &[u8], mut i: usize) -> Option<usize> {
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(i),
            None => {}
        }
        i += 1;
    }
    None
}

fn find_closing_tag_end_ci(bytes: &[u8], start: usize, tag: &[u8]) -> Option<usize> {
    find_closing_tag_span_ci(bytes, start, tag).map(|(_, end)| end)
}

fn find_closing_tag_span_ci(bytes: &[u8], mut i: usize, tag: &[u8]) -> Option<(usize, usize)> {
    while i + 2 + tag.len() <= bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1] == b'/' && starts_with_tag_ci(bytes, i + 2, tag) {
            let end = find_tag_end(bytes, i + 2 + tag.len())?;
            return Some((i, end + 1));
        }
        i += 1;
    }
    None
}
