//! Bare GFM autolinks (`https://…`, `http://…`, `www.…`) found in inline text.

use super::*;

/// Scans `inl.text` for bare GFM autolinks in prose (`autolink_prose`) and HTTP(S) URLs inside
/// inline code spans (`autolink_code`), wiring matches into `inl.links` and `inl.spans`.
pub(super) fn autolink_inline(
    inl: &mut Inline,
    image_ranges: &[(usize, usize)],
    autolink_prose: bool,
    autolink_code: bool,
) {
    let has_scheme = inl.text.contains("://");
    if !has_scheme && (!autolink_prose || !inl.text.contains("www.")) {
        return;
    }

    let mut found: Vec<(usize, usize, String)> = Vec::new();
    if autolink_prose {
        let mut excluded: Vec<(usize, usize)> = inl
            .spans
            .iter()
            .filter(|(_, _, st)| matches!(st, Style::Code | Style::CodePad | Style::Link | Style::Math))
            .map(|&(a, b, _)| (a as usize, b as usize))
            .chain(image_ranges.iter().copied())
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut excluded, |a, b| a.0 < b.0);

        let mut cursor = 0;
        for (ex_a, ex_b) in excluded {
            if cursor < ex_a {
                scan_bare_urls(&inl.text, cursor, ex_a, &mut found);
            }
            cursor = cursor.max(ex_b);
        }
        if cursor < inl.text.len() {
            scan_bare_urls(&inl.text, cursor, inl.text.len(), &mut found);
        }
    }

    if autolink_code && has_scheme {
        let mut hard_excluded: Vec<(usize, usize)> = inl
            .spans
            .iter()
            .filter(|(_, _, st)| matches!(st, Style::Link | Style::Math))
            .map(|&(a, b, _)| (a as usize, b as usize))
            .chain(image_ranges.iter().copied())
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut hard_excluded, |a, b| a.0 < b.0);
        let mut merged_ex: Vec<(usize, usize)> = Vec::with_capacity(hard_excluded.len());
        for (ea, eb) in hard_excluded {
            match merged_ex.last_mut() {
                Some(last) if ea <= last.1 => last.1 = last.1.max(eb),
                _ => merged_ex.push((ea, eb)),
            }
        }

        for &(a32, b32, st) in &inl.spans {
            if st != Style::Code {
                continue;
            }
            let (a, b) = (a32 as usize, b32 as usize);
            if a >= b || b > inl.text.len() {
                continue;
            }
            let idx = merged_ex.partition_point(|&(ea, _)| ea < b);
            if idx > 0 && a < merged_ex[idx - 1].1 {
                continue;
            }
            if inl.text[a..b].contains("://") {
                scan_code_urls(&inl.text, a, b, &mut found);
            }
        }
    }

    if found.is_empty() {
        return;
    }
    let need_sort = !inl.links.is_empty() || found.len() > 1;
    for (start, end, dest) in found {
        if push_span(&mut inl.spans, start, end, Style::Link) {
            inl.links.push((start, end, dest));
        }
    }
    if need_sort {
        rune_core::sort::small_sort_unstable_by(&mut inl.links, |a, b| (a.0, a.1) < (b.0, b.1));
        // Keep `Style::Link` spans in `inl.spans` ordered by start byte to match `inl.links`.
        let mut k = 0;
        for sp in &mut inl.spans {
            if matches!(sp.2, Style::Link) && k < inl.links.len() {
                if let (Ok(a), Ok(b)) = (u32::try_from(inl.links[k].0), u32::try_from(inl.links[k].1)) {
                    (sp.0, sp.1) = (a, b);
                }
                k += 1;
            }
        }
    }
}

fn scan_bare_urls(text: &str, seg_start: usize, seg_end: usize, out: &mut Vec<(usize, usize, String)>) {
    let mut i = seg_start;
    while i < seg_end {
        let rest = &text[i..seg_end];
        let (prefix_len, is_www) = if rest.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://")) {
            (8, false)
        } else if rest.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://")) {
            (7, false)
        } else if rest.starts_with("www.") {
            (4, true)
        } else {
            i += rest.chars().next().map_or(1, char::len_utf8);
            continue;
        };
        if !valid_autolink_prev(&text[..i], is_www) {
            i += prefix_len;
            continue;
        }
        let raw_len = rest.find(is_url_terminator).unwrap_or(rest.len());
        let mut end = i + raw_len;
        trim_gfm_autolink(text, i, prefix_len, &mut end);
        let matched = &text[i..end];
        if valid_autolink_domain(&matched[prefix_len..], is_www) {
            let dest = if is_www { ["http://", matched].concat() } else { matched.to_owned() };
            out.push((i, end, dest));
            i = end;
        } else {
            i += prefix_len;
        }
    }
}

/// Whether `before` allows a bare autolink to start immediately after it.
///
/// Rejects incomplete Markdown inline link/image destinations (`](`, `](<`) so streaming prefixes
/// stay plain until their closing `)` arrives, rejects ASCII word prefixes before `http(s)://`,
/// and rejects identifier/domain/email/path prefixes before `www.`. Non-ASCII characters (including
/// CJK text, fullwidth brackets, and typographic quotes) and ASCII prose punctuation (`:`, `=`,
/// `"`, `'`, `(`, `[`, `{`, etc.) are allowed.
fn valid_autolink_prev(before: &str, is_www: bool) -> bool {
    if before.ends_with("](") || before.ends_with("](<") {
        return false;
    }
    let Some(&prev) = before.as_bytes().last() else {
        return true;
    };
    if is_www {
        !prev.is_ascii_alphanumeric() && !matches!(prev, b'_' | b'.' | b'@' | b'/')
    } else {
        !prev.is_ascii_alphanumeric()
    }
}

/// Characters that immediately end a bare URL scan: whitespace, control characters, `<`, `>`, `"`,
/// CJK sentence punctuation and brackets, fullwidth/halfwidth punctuation, typographic quotes,
/// guillemets, ellipsis, em dash, and zero-width space.
fn is_url_terminator(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || matches!(
            c,
            '<' | '>' | '"'
                // CJK Symbols and Punctuation (excluding iteration/ideograph marks U+3005..=U+3007
                // and Katakana middle dot U+30FB, which can appear inside IRI paths).
                | '\u{3001}'
                | '\u{3002}'
                | '\u{3008}'..='\u{3011}'
                | '\u{3014}'..='\u{301F}'
                // Fullwidth and halfwidth CJK punctuation and brackets.
                | '\u{FF01}'
                | '\u{FF02}'
                | '\u{FF07}'
                | '\u{FF08}'
                | '\u{FF09}'
                | '\u{FF0C}'
                | '\u{FF0E}'
                | '\u{FF1A}'
                | '\u{FF1B}'
                | '\u{FF1C}'
                | '\u{FF1E}'
                | '\u{FF1F}'
                | '\u{FF3B}'
                | '\u{FF3D}'
                | '\u{FF5B}'
                | '\u{FF5D}'
                | '\u{FF5E}'
                | '\u{FF5F}'
                | '\u{FF60}'
                | '\u{FF61}'..='\u{FF64}'
                // Typographic quotes, guillemets, ellipsis, em dash, and zero-width space.
                | '\u{00AB}'
                | '\u{00BB}'
                | '\u{200B}'
                | '\u{2014}'
                | '\u{2018}'
                | '\u{2019}'
                | '\u{201A}'
                | '\u{201C}'
                | '\u{201D}'
                | '\u{201E}'
                | '\u{2026}'
                | '\u{2039}'
                | '\u{203A}'
        )
}

/// GFM 6.9 extended autolink path trailing-punctuation trimming.
fn trim_gfm_autolink(text: &str, start: usize, prefix_len: usize, end: &mut usize) {
    loop {
        let slice = &text[start..*end];
        if slice.len() <= prefix_len {
            break;
        }
        let Some(last) = slice.chars().next_back() else { break };
        if matches!(last, '?' | '!' | '.' | ',' | ':' | '*' | '_' | '~' | '\'' | '"') {
            *end -= last.len_utf8();
            continue;
        }
        if let Some(open) = match last {
            ')' => Some(b'('),
            ']' => Some(b'['),
            '}' => Some(b'{'),
            _ => None,
        } {
            let close = last as u8;
            let body = &slice[prefix_len..];
            let opens = body.bytes().filter(|&b| b == open).count();
            let closes = body.bytes().filter(|&b| b == close).count();
            if closes > opens {
                *end -= 1;
                continue;
            }
            break;
        }
        if last == ';' {
            let before_semi = &slice[..slice.len() - 1];
            if let Some(amp) = before_semi.rfind('&') {
                let entity = &before_semi[amp + 1..];
                if !entity.is_empty() && entity.bytes().all(|b| b.is_ascii_alphanumeric()) && amp >= prefix_len {
                    *end = start + amp;
                    continue;
                }
            }
            *end -= 1;
            continue;
        }
        break;
    }
}

/// Scans an inline code span `text[seg_start..seg_end]` for explicit `https://` and `http://`
/// URLs (never bare `www.` or non-HTTP(S) schemes), supporting both whole-span URLs and URLs
/// embedded inside commands or snippets while rejecting placeholders and omission ellipses.
fn scan_code_urls(text: &str, seg_start: usize, seg_end: usize, out: &mut Vec<(usize, usize, String)>) {
    let mut i = seg_start;
    while i < seg_end {
        let rest = &text[i..seg_end];
        let prefix_len = if rest.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://")) {
            8
        } else if rest.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://")) {
            7
        } else {
            i += rest.chars().next().map_or(1, char::len_utf8);
            continue;
        };
        if !valid_code_url_prev(&text[seg_start..i]) {
            i += prefix_len;
            continue;
        }
        let single_quoted = i > seg_start && text.as_bytes()[i - 1] == b'\'';
        let raw_len = rest
            .find(|c: char| is_url_terminator(c) || c == '\\' || (single_quoted && c == '\''))
            .unwrap_or(rest.len());
        let raw_end = i + raw_len;
        let raw_slice = &text[i..raw_end];
        let after_raw = &text[raw_end..seg_end];
        if has_code_url_placeholder_suffix(raw_slice, after_raw) {
            i = raw_end.max(i + prefix_len);
            continue;
        }
        let mut end = raw_end;
        trim_code_url(text, i, prefix_len, &mut end);
        let matched = &text[i..end];
        if !matched.bytes().any(|b| matches!(b, b'{' | b'}' | b'$' | b'`'))
            && valid_code_autolink_domain(&matched[prefix_len..])
        {
            out.push((i, end, matched.to_owned()));
            i = end.max(i + prefix_len);
        } else {
            i = raw_end.max(i + prefix_len);
        }
    }
}

fn valid_code_url_prev(before: &str) -> bool {
    before.as_bytes().last().is_none_or(|&prev| !prev.is_ascii_alphanumeric() && prev != b'_')
}

fn has_code_url_placeholder_suffix(raw_slice: &str, after_raw: &str) -> bool {
    // Reject attached `<placeholder>` directly continuing the URL token (while still allowing
    // HTML closing tags like `</span>` immediately after a URL inside markup).
    if after_raw.starts_with('<') && !after_raw.starts_with("</") {
        let rem_end = after_raw.find(char::is_whitespace).unwrap_or(after_raw.len());
        if after_raw[..rem_end].contains('>') {
            return true;
        }
    }
    // Reject omission ellipses (`...` or Unicode `…`) at the end of the pre-trim URL token,
    // even when followed by trailing punctuation or closing delimiters (e.g. `https://example.com/...,`).
    if after_raw.starts_with('\u{2026}') {
        return true;
    }
    let core = raw_slice.trim_end_matches([',', ';', ':', '!', '?', '\'', '"', ')', ']', '}']);
    core.ends_with("...")
}

/// Trims trailing sentence/code delimiters (`.`, `,`, `;`, `:`, `!`, `?`, `'`, `"`, and
/// unbalanced `)`, `]`, `}`) from a candidate URL inside an inline code span, preserving a
/// colon directly on the authority host so empty ports (`http://[::1]:`, `http://localhost:`)
/// fail domain validation.
fn trim_code_url(text: &str, start: usize, prefix_len: usize, end: &mut usize) {
    loop {
        let slice = &text[start..*end];
        if slice.len() <= prefix_len {
            break;
        }
        let Some(last) = slice.chars().next_back() else { break };
        if last == ':' {
            let body_before_colon = &slice[prefix_len..slice.len() - 1];
            if !body_before_colon.contains(['/', '?', '#']) {
                break;
            }
            *end -= 1;
            continue;
        }
        if matches!(last, '.' | ',' | ';' | '!' | '?' | '\'' | '"') {
            *end -= last.len_utf8();
            continue;
        }
        if let Some(open) = match last {
            ')' => Some(b'('),
            ']' => Some(b'['),
            '}' => Some(b'{'),
            _ => None,
        } {
            let close = last as u8;
            let body = &slice[prefix_len..];
            let opens = body.bytes().filter(|&b| b == open).count();
            let closes = body.bytes().filter(|&b| b == close).count();
            if closes > opens {
                *end -= 1;
                continue;
            }
        }
        break;
    }
}

/// Validates the authority/domain portion of an inline-code HTTP(S) URL, extending
/// [`valid_autolink_domain`] with valid bracketed IPv6 literals (`[::1]`, `[2001:db8::1]:8080`)
/// while leaving ordinary prose autolinking unchanged.
fn valid_code_autolink_domain(after_prefix: &str) -> bool {
    let host_end = after_prefix.find(['/', '?', '#']).unwrap_or(after_prefix.len());
    let host = &after_prefix[..host_end];
    if host.starts_with('[') {
        let Some(close) = host.find(']') else {
            return false;
        };
        let inner = &host[1..close];
        let rest_after = &host[close + 1..];
        if !rest_after.is_empty() {
            let Some(port) = rest_after.strip_prefix(':') else {
                return false;
            };
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
        }
        return inner.parse::<std::net::Ipv6Addr>().is_ok();
    }
    valid_autolink_domain(after_prefix, false)
}

/// Validates the authority/domain portion of a bare URL after `https://`, `http://`, or `www.`.
fn valid_autolink_domain(after_prefix: &str, is_www: bool) -> bool {
    let host_end = after_prefix.find(['/', '?', '#']).unwrap_or(after_prefix.len());
    let mut host = &after_prefix[..host_end];
    if let Some((h, port)) = host.rsplit_once(':')
        && !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
    {
        host = h;
    }
    if host.is_empty()
        || !host.as_bytes()[0].is_ascii_alphanumeric()
        || host.ends_with('.')
        || host.ends_with('-')
        || !host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return false;
    }
    if is_www && !host.contains('.') {
        return false;
    }
    if host.contains("..") {
        return false;
    }
    // GFM 6.9: the last two domain segments must not contain underscores.
    if host.contains('.') && host.rsplit('.').take(2).any(|s| s.contains('_')) {
        return false;
    }
    true
}

#[cfg(test)]
#[path = "autolink_tests.rs"]
mod tests;
