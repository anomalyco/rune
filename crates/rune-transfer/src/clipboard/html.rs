#![forbid(unsafe_code)]

//! Strips active content from HTML that came from another app, and packs/unpacks Windows
//! `CF_HTML` (`HTML Format`).
//!
//! A small tokenizer, not a parser: it keeps text and ordinary tags and drops anything that
//! can run code or load something. Where it can't tell, it drops more, never less. What it
//! returns is still untrusted input to parse, not markup to hand to a web view as is.

use std::borrow::Cow;

/// Cap rich clipboard payloads so a multi-megabyte pasteboard never stalls the worker.
pub(crate) const MAX_RICH_BYTES: usize = 4 * 1024 * 1024;

const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;

/// Sets bit 7 of each byte lane iff that lane equals `b` (strictly carry-free across lanes).
#[inline]
const fn eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ ((b as u64) * SWAR_LO);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

/// Folds ASCII to lowercase and maps non-ASCII scalars to `0x80` (disjoint from ASCII tokens).
#[inline]
fn fold_ascii_byte(c: char) -> u8 { if c.is_ascii() { (c as u8).to_ascii_lowercase() } else { 0x80 } }

/// Elements dropped with everything inside them.
#[inline]
fn is_drop_with_content(name: &str) -> bool {
    matches!(name.as_bytes(),
        b"script" | b"iframe" | b"object" | b"applet" | b"noscript" | b"noembed" | b"noframes"
        | b"template" | b"frameset" | b"svg" | b"math" | b"xml" | b"portal" | b"fencedframe")
}
/// Elements dropped on their own; their content (if any) is sanitised as ordinary markup.
#[inline]
fn is_drop_tag(name: &str) -> bool {
    matches!(name.as_bytes(),
        b"base" | b"link" | b"meta" | b"embed" | b"frame" | b"param" | b"form"
        | b"title" | b"textarea" | b"xmp" | b"plaintext" | b"listing")
}
/// Attributes that hold a URL (or, for `srcset`, a list of them).
#[inline]
fn is_url_attribute(name: &str) -> bool {
    matches!(name.as_bytes(),
        b"href" | b"src" | b"xlink:href" | b"background" | b"poster" | b"cite" | b"longdesc"
        | b"lowsrc" | b"dynsrc" | b"data" | b"codebase" | b"ping" | b"srcset" | b"manifest"
        | b"icon" | b"profile" | b"classid" | b"archive")
}
#[inline]
fn is_drop_attribute(name: &str) -> bool {
    matches!(name.as_bytes(), b"srcdoc" | b"http-equiv" | b"action" | b"formaction")
}

/// HTML from outside the app with scripts, event handlers, frames, embeds, forms, raw-text
/// elements, `javascript:` and other non-web URLs, and CSS that imports or loads anything
/// removed. Comments, doctypes and processing instructions go too. Text and ordinary
/// formatting (tags, `class`, inline `style` and `<style>` that only style) stay.
pub fn sanitize_html(raw: &str) -> String {
    let capped = clamp_utf8(raw, MAX_RICH_BYTES);
    // Strip NULs before tokenizing so `<scr\0ipt>`, `on\0error` or `u\0rl(` can't reassemble after.
    let clean_cow: Cow<'_, str> = if capped.contains('\0') {
        Cow::Owned(capped.chars().filter(|&c| c != '\0').collect())
    } else {
        Cow::Borrowed(capped)
    };
    let html = clean_cow.as_ref();
    let mut out = String::with_capacity(html.len());
    let mut i = 0;
    while let Some(lt) = html[i..].find('<').map(|n| i + n) {
        out.push_str(&html[i..lt]);
        let rest = &html[lt..];
        let at = |n: usize| rest.as_bytes().get(n).copied().unwrap_or(0);
        if rest.starts_with("<!--") {
            let Some(end) = comment_end(rest) else { return out };
            i = lt + end;
        } else if rest.get(..9).is_some_and(|s| s.eq_ignore_ascii_case("<![cdata[")) {
            let Some(end) = rest[9..].find("]]>") else { return out };
            i = lt + 9 + end + 3;
        } else if rest.starts_with("<!") || rest.starts_with("<?") || (at(1) == b'/' && !at(2).is_ascii_alphabetic()) {
            let Some(end) = rest.find('>') else { return out };
            i = lt + end + 1;
        } else if at(1) == b'/' {
            let Some(tag) = Tag::parse(&rest[2..]) else { return out };
            i = lt + 2 + tag.len;
            if !dropped(&tag.name) && tag.name.as_ref() != "style" {
                out.push_str("</");
                out.push_str(&tag.name);
                out.push('>');
            }
        } else if at(1).is_ascii_alphabetic() {
            let Some(tag) = Tag::parse(&rest[1..]) else { return out };
            i = lt + 1 + tag.len;
            if is_drop_with_content(&tag.name) || tag.name.as_ref() == "style" {
                let Some((inner, close)) = until_close(&html[i..], &tag.name) else { return out };
                if tag.name.as_ref() == "style" && !tag.closed && css_is_inert(inner) {
                    let decoded = decode_entities(inner);
                    if matches!(decoded, Cow::Borrowed(_)) || css_is_inert(&decoded) {
                        tag.write(&mut out);
                        out.push_str(inner);
                        out.push_str("</style>");
                    }
                }
                i += close;
            } else if !is_drop_tag(&tag.name) {
                tag.write(&mut out);
            }
        } else {
            out.push_str("&lt;");
            i = lt + 1;
        }
    }
    out.push_str(&html[i..]);
    out
}

fn clamp_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max { return s; }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) { end -= 1; }
    &s[..end]
}

/// Byte length of an HTML5 comment starting with `<!--`, including abrupt `<!-->` / `<!--->`
/// and `--!>` closers.
fn comment_end(rest: &str) -> Option<usize> {
    if rest.starts_with("<!-->") { return Some(5); }
    if rest.starts_with("<!--->") { return Some(6); }
    let body = rest.get(4..)?;
    let bytes = body.as_bytes();
    let mut j = 0;
    while j + 2 < bytes.len() {
        if bytes[j] == b'-' && bytes[j + 1] == b'-' {
            if bytes[j + 2] == b'>' { return Some(4 + j + 3); }
            if bytes[j + 2] == b'!' && bytes.get(j + 3) == Some(&b'>') { return Some(4 + j + 4); }
        }
        j += 1;
    }
    None
}

fn dropped(name: &str) -> bool { is_drop_with_content(name) || is_drop_tag(name) }

/// The text before `</name`, and the byte length through that end tag's `>`. Scans in place
/// without allocating a lowercase copy of the remaining document.
fn until_close<'a>(html: &'a str, name: &str) -> Option<(&'a str, usize)> {
    let bytes = html.as_bytes();
    let needle = name.as_bytes();
    let mut i = 0;
    while let Some(rel) = bytes[i..].iter().position(|&b| b == b'<') {
        let at = i + rel;
        let after_name = at + 2 + needle.len();
        if bytes.get(at + 1) == Some(&b'/')
            && bytes.get(at + 2..after_name).is_some_and(|s| s.eq_ignore_ascii_case(needle))
        {
            let boundary = bytes.get(after_name).copied().unwrap_or(b'>');
            if !boundary.is_ascii_alphanumeric() && !matches!(boundary, b'-' | b':' | b'_') {
                let end = bytes[after_name..].iter().position(|&b| b == b'>')?;
                return Some((&html[..at], after_name + end + 1));
            }
        }
        i = at + 1;
    }
    None
}

fn to_ascii_lowercase_cow(s: &str) -> Cow<'_, str> {
    if s.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(s.to_ascii_lowercase())
    } else {
        Cow::Borrowed(s)
    }
}

struct Tag<'a> {
    name: Cow<'a, str>,
    attributes: Vec<(Cow<'a, str>, Option<&'a str>)>,
    closed: bool,
    /// Bytes from the tag name through `>`.
    len: usize,
}

impl<'a> Tag<'a> {
    /// A tag starting at its name; `None` when it never ends.
    fn parse(s: &'a str) -> Option<Tag<'a>> {
        let b = s.as_bytes();
        let name_len = b.iter().position(|c| !(c.is_ascii_alphanumeric() || matches!(c, b'-' | b':' | b'_'))).unwrap_or(b.len());
        let name = to_ascii_lowercase_cow(&s[..name_len]);
        let (mut i, mut attributes, mut closed) = (name_len, Vec::new(), false);
        loop {
            while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
                closed = b[i] == b'/';
                i += 1;
            }
            match b.get(i) {
                None => return None,
                Some(b'>') => return Some(Tag { name, attributes, closed, len: i + 1 }),
                _ => closed = false,
            }
            let start = i;
            while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b'/' | b'>' | b'=') { i += 1; }
            if i == start { i += 1; } // A stray `=`.
            let attr = to_ascii_lowercase_cow(&s[start..i]);
            while i < b.len() && b[i].is_ascii_whitespace() { i += 1; }
            let mut value = None;
            if b.get(i) == Some(&b'=') {
                i += 1;
                while i < b.len() && b[i].is_ascii_whitespace() { i += 1; }
                match b.get(i) {
                    Some(&q) if q == b'"' || q == b'\'' => {
                        let end = s[i + 1..].find(q as char)? + i + 1;
                        value = Some(&s[i + 1..end]);
                        i = end + 1;
                    }
                    _ => {
                        let start = i;
                        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' { i += 1; }
                        value = Some(&s[start..i]);
                    }
                }
            }
            if keep_attribute(&attr, value) { attributes.push((attr, value)); }
        }
    }

    fn write(&self, out: &mut String) {
        out.push('<');
        out.push_str(&self.name);
        for (name, value) in &self.attributes {
            out.push(' ');
            out.push_str(name);
            if let Some(value) = value {
                out.push_str("=\"");
                write_attr_value(value, out);
                out.push('"');
            }
        }
        if self.closed { out.push_str(" /"); }
        out.push('>');
    }
}

fn write_attr_value(value: &str, out: &mut String) {
    let escape = |b: u8| match b { b'"' => "&quot;", b'<' => "&lt;", _ => "&gt;" };
    let bytes = value.as_bytes();
    let mut last = 0usize;
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (ci, chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(*chunk);
        let mut mask = eq_byte(w, b'"') | eq_byte(w, b'<') | eq_byte(w, b'>');
        while mask != 0 {
            let i = ci * 8 + (mask.trailing_zeros() >> 3) as usize;
            out.push_str(&value[last..i]);
            out.push_str(escape(bytes[i]));
            last = i + 1;
            mask &= mask - 1;
        }
    }
    let base = chunks.len() * 8;
    for (ti, &b) in tail.iter().enumerate() {
        if matches!(b, b'"' | b'<' | b'>') {
            let i = base + ti;
            out.push_str(&value[last..i]);
            out.push_str(escape(b));
            last = i + 1;
        }
    }
    out.push_str(&value[last..]);
}

fn keep_attribute(name: &str, value: Option<&str>) -> bool {
    if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b':' | b'_' | b'.')) {
        return false;
    }
    if name.starts_with("on") || is_drop_attribute(name) { return false; }
    let value = value.unwrap_or("");
    if name == "style" {
        if !css_is_inert(value) {
            return false;
        }
        let decoded = decode_entities(value);
        return matches!(decoded, Cow::Borrowed(_)) || css_is_inert(&decoded);
    }
    if name == "srcset" { return srcset_is_safe(value); }
    if is_url_attribute(name) { return url_is_safe(value, name == "src"); }
    true
}

/// Validates an `img`/`source` `srcset` list following the WHATWG HTML `srcset` splitting rules
/// (used by Chromium's `HTMLSrcsetParser`): each candidate URL is a non-ASCII-whitespace token
/// (internal commas such as `data:image/png;base64,…` stay inside the URL, while trailing commas
/// end the candidate immediately), optionally followed by ASCII descriptors up to the next `,`.
fn srcset_is_safe(raw: &str) -> bool {
    let decoded = decode_entities(raw);
    let mut rest = decoded.as_ref();
    let mut saw_candidate = false;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
        if rest.is_empty() {
            return saw_candidate;
        }
        saw_candidate = true;
        let url_end = rest.find(|c: char| c.is_ascii_whitespace()).unwrap_or(rest.len());
        let raw_url = &rest[..url_end];
        rest = &rest[url_end..];
        let url = raw_url.trim_end_matches(',');
        let ended_with_comma = url.len() < raw_url.len();
        if url.is_empty() {
            return false;
        }
        match classify_url_decoded(url, true) {
            UrlSafety::Unsafe => return false,
            UrlSafety::Safe => {}
            UrlSafety::SafeRasterData => {
                // Require exactly one payload comma and no embedded whitespace/control characters
                // inside a `data:` candidate URL.
                let Some(comma) = url.find(',') else { return false };
                if url[comma + 1..].contains(',') || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
                    return false;
                }
            }
        }
        if ended_with_comma {
            continue;
        }
        let desc_end = rest.find(',').unwrap_or(rest.len());
        let desc = &rest[..desc_end];
        if !desc.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-') || b.is_ascii_whitespace()) {
            return false;
        }
        if desc_end < rest.len() {
            rest = &rest[desc_end + 1..];
        } else {
            return true;
        }
    }
}

/// No imports, loads, bindings or scripts; nothing a CSS comment or escape could hide.
/// Checked both before and after stripping `/* … */` comments so neither `ex/**/pression(`
/// nor a `"/*"` inside a CSS string literal can smuggle `@import` or `url(`.
fn css_is_inert(css: &str) -> bool {
    if !css.contains("/*") {
        return css_tokens_clean(css);
    }
    let mut stripped = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        stripped.push_str(&rest[..start]);
        let Some(end) = rest[start + 2..].find("*/") else { return false };
        rest = &rest[start + 2 + end + 2..];
    }
    stripped.push_str(rest);
    css_tokens_clean(css) && css_tokens_clean(&stripped)
}

fn css_tokens_clean(css: &str) -> bool {
    let (mut stack, mut len, mut heap) = ([0u8; 256], 0usize, Vec::new());
    for c in css.chars() {
        if c.is_whitespace() || c.is_control() { continue; }
        let b = fold_ascii_byte(c);
        // Rejecting `<` also covers `</`.
        if b == b'<' || b == b'\\' { return false; }
        if !heap.is_empty() {
            heap.push(b);
        } else if len < stack.len() {
            stack[len] = b; len += 1;
        } else {
            heap.reserve(css.len()); heap.extend_from_slice(&stack); heap.push(b);
        }
    }
    let plain = if heap.is_empty() { &stack[..len] } else { heap.as_slice() };
    for (i, &b) in plain.iter().enumerate() {
        let tail: &[u8] = match b {
            b'e' => b"xpression(", b'j' => b"avascript:", b'v' => b"bscript:",
            b'd' => b"ata:", b'@' => b"import", b'u' => b"rl(",
            b'i' => b"mage-set(", b'b' => b"ehavior:", b'-' => b"moz-binding",
            _ => continue,
        };
        if plain[i + 1..].starts_with(tail) { return false; }
    }
    true
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UrlSafety {
    Unsafe,
    Safe,
    SafeRasterData,
}

/// A relative URL, or one whose scheme is web, mail, phone or an attachment; `image` also
/// allows raster `data:` images.
fn url_is_safe(raw: &str, image: bool) -> bool {
    let decoded = decode_entities(raw);
    classify_url_decoded(&decoded, image) != UrlSafety::Unsafe
}

fn classify_url_decoded(decoded: &str, image: bool) -> UrlSafety {
    let mut chars = decoded.chars().filter(|c| !c.is_control() && !c.is_whitespace());
    let (mut prefix, mut total, mut saw_rel_delim, mut saw_colon) = ([0u8; 16], 0usize, false, false);
    for c in chars.by_ref() {
        let b = fold_ascii_byte(c);
        if b == b':' { saw_colon = true; break; }
        // Reject un-decoded `&` entities before `:`, or anywhere when there is no `:`.
        if b == b'&' { return UrlSafety::Unsafe; }
        if matches!(b, b'/' | b'?' | b'#') { saw_rel_delim = true; }
        if total < prefix.len() { prefix[total] = b; }
        total += 1;
    }
    if !saw_colon || saw_rel_delim {
        let is_slash = |b: u8| matches!(b, b'/' | b'\\');
        return if total >= 2 && is_slash(prefix[0]) && is_slash(prefix[1]) {
            UrlSafety::Unsafe
        } else {
            UrlSafety::Safe
        };
    }
    if total > prefix.len() { return UrlSafety::Unsafe; }
    match &prefix[..total] {
        b"http" | b"https" | b"mailto" | b"tel" | b"cid" => UrlSafety::Safe,
        b"data" if image => {
            let (mut rest, mut rlen) = ([0u8; 16], 0usize);
            for c in chars.take(rest.len()) { rest[rlen] = fold_ascii_byte(c); rlen += 1; }
            let Some(sub) = rest[..rlen].strip_prefix(b"image/") else { return UrlSafety::Unsafe };
            let after = sub.strip_prefix(b"png").or_else(|| sub.strip_prefix(b"jpg"))
                .or_else(|| sub.strip_prefix(b"gif")).or_else(|| sub.strip_prefix(b"jpeg"))
                .or_else(|| sub.strip_prefix(b"webp"));
            if after.is_some_and(|s| matches!(s.first(), Some(b';' | b','))) {
                UrlSafety::SafeRasterData
            } else {
                UrlSafety::Unsafe
            }
        }
        _ => UrlSafety::Unsafe,
    }
}

fn match_named_entity(body: &str) -> Option<char> {
    let bytes = body.as_bytes();
    if bytes.len() > 7 {
        return None;
    }
    let mut buf = [0u8; 7];
    for (dst, &b) in buf.iter_mut().zip(bytes) {
        *dst = b.to_ascii_lowercase();
    }
    match &buf[..bytes.len()] {
        b"colon" => Some(':'), b"tab" => Some('\t'), b"newline" => Some('\n'), b"lpar" => Some('('), b"rpar" => Some(')'),
        b"sol" => Some('/'), b"bsol" => Some('\\'), b"amp" => Some('&'), b"lt" | b"nvlt" => Some('<'), b"gt" | b"nvgt" => Some('>'),
        b"quot" => Some('"'), b"apos" => Some('\''), b"nbsp" => Some(' '), b"num" => Some('#'), b"period" => Some('.'),
        b"commat" => Some('@'), b"semi" => Some(';'), b"equals" => Some('='), b"grave" => Some('`'),
        b"plus" => Some('+'), b"comma" => Some(','), b"dollar" => Some('$'),
        _ => None,
    }
}

/// Numeric references (including arbitrarily many leading zeros) and the named ones that can
/// hide a scheme, delimiter or CSS function.
fn decode_entities(s: &str) -> Cow<'_, str> {
    let Some(first) = s.find('&') else {
        return Cow::Borrowed(s);
    };
    let mut out = String::with_capacity(s.len());
    out.push_str(&s[..first]);
    let mut rest = &s[first..];
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let body_len = rest[1..].bytes().take_while(|c| c.is_ascii_alphanumeric() || *c == b'#').count();
        let body = &rest[1..1 + body_len];
        let decoded = if let Some(num) = body.strip_prefix('#') {
            let (raw_digits, radix, prefix_len) = match num.strip_prefix(['x', 'X']) {
                Some(hex) => (hex, 16, 2),
                None => (num, 10, 1),
            };
            let digit_len = raw_digits.bytes().take_while(|&c| (c as char).is_digit(radix)).count();
            let digits = &raw_digits[..digit_len];
            if digits.is_empty() {
                None
            } else {
                let trimmed = digits.trim_start_matches('0');
                let n = if trimmed.is_empty() { Some(0) } else { u32::from_str_radix(trimmed, radix).ok() };
                let ch = n.and_then(char::from_u32).filter(|&c| c != '\0').unwrap_or('\u{fffd}');
                Some((ch, prefix_len + digit_len))
            }
        } else {
            match_named_entity(body).map(|c| (c, body.len()))
        };
        match decoded {
            Some((c, used)) => {
                out.push(c);
                rest = &rest[1 + used..];
                if rest.starts_with(';') { rest = &rest[1..]; }
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Returns whether `html` already begins with a valid Windows `CF_HTML` (`HTML Format`) header
/// using `\r\n` or `\n` line endings whose `StartHTML`, `EndHTML`, `StartFragment`, and
/// `EndFragment` values are non-decreasing UTF-8 byte offsets within `html.len()`.
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) fn is_cf_html(html: &str) -> bool {
    let mut lines = html.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return false;
    };
    if !matches!(first, "Version:0.9\r\n" | "Version:0.9\n" | "Version:1.0\r\n" | "Version:1.0\n") {
        return false;
    }

    let parse_offset = |val: &str| -> Option<usize> {
        let raw = val.trim();
        if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
            raw.parse::<usize>().ok()
        } else {
            None
        }
    };

    let (mut start_html, mut end_html, mut start_frag, mut end_frag) = (None, None, None, None);
    let mut header_end = first.len();
    for line in lines {
        let Some(trimmed) = line.strip_suffix("\r\n").or_else(|| line.strip_suffix('\n')) else {
            break;
        };
        if trimmed.is_empty() || trimmed.starts_with('<') {
            break;
        }
        let Some((key, val)) = trimmed.split_once(':') else {
            break;
        };
        match key {
            "StartHTML" => {
                let Some(offset) = parse_offset(val) else { return false };
                if start_html.replace(offset).is_some() { return false; }
            }
            "EndHTML" => {
                let Some(offset) = parse_offset(val) else { return false };
                if end_html.replace(offset).is_some() { return false; }
            }
            "StartFragment" => {
                let Some(offset) = parse_offset(val) else { return false };
                if start_frag.replace(offset).is_some() { return false; }
            }
            "EndFragment" => {
                let Some(offset) = parse_offset(val) else { return false };
                if end_frag.replace(offset).is_some() { return false; }
            }
            "StartSelection" | "EndSelection" | "SourceURL" => {}
            _ => break,
        }
        header_end += line.len();
    }

    let (Some(start_html), Some(end_html), Some(start_frag), Some(end_frag)) =
        (start_html, end_html, start_frag, end_frag)
    else {
        return false;
    };
    let len = html.len();
    header_end <= start_html
        && start_html <= start_frag
        && start_frag <= end_frag
        && end_frag <= end_html
        && end_html <= len
        && html.is_char_boundary(start_html)
        && html.is_char_boundary(start_frag)
        && html.is_char_boundary(end_frag)
        && html.is_char_boundary(end_html)
}

/// Packs an HTML fragment into a Windows `CF_HTML` (`HTML Format`) payload whose header
/// offsets (`StartHTML`, `EndHTML`, `StartFragment`, `EndFragment`) are UTF-8 byte offsets
/// from the start of the payload, including the header.
///
/// Inputs that already begin with a valid `CF_HTML` header (validated by [`is_cf_html`]) are
/// returned verbatim to avoid double-wrapping.
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) fn pack_cf_html(fragment: &str) -> String {
    if is_cf_html(fragment) {
        return fragment.to_owned();
    }
    use std::fmt::Write as _;
    const PREFIX: &str = "<html>\r\n<body>\r\n<!--StartFragment-->";
    const SUFFIX: &str = "<!--EndFragment-->\r\n</body>\r\n</html>";
    const START_HTML: usize = 105;
    let start_frag = START_HTML + PREFIX.len();
    let end_frag = start_frag + fragment.len();
    let end_html = end_frag + SUFFIX.len();
    let mut out = String::with_capacity(end_html);
    write!(
        out,
        "Version:0.9\r\nStartHTML:{START_HTML:010}\r\nEndHTML:{end_html:010}\r\nStartFragment:{start_frag:010}\r\nEndFragment:{end_frag:010}\r\n{PREFIX}{fragment}{SUFFIX}"
    )
    .ok();
    debug_assert_eq!(&out.as_bytes()[start_frag..end_frag], fragment.as_bytes());
    debug_assert_eq!(out.len(), end_html);
    out
}

/// Extracts the HTML fragment (or document) from a Windows `CF_HTML` (`HTML Format`) buffer.
/// Tolerates `-1` offsets (`StartHTML:-1`, `StartFragment:-1`, etc.), `0000000000` offsets,
/// trailing NUL padding, `<!--StartFragment-->` / `<!--EndFragment-->` comments, and
/// out-of-bounds offsets from other apps.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn unpack_cf_html(raw: &[u8]) -> Option<String> {
    const MAX_ENVELOPE_BYTES: usize = MAX_RICH_BYTES * 2;
    let scan_len = raw.len().min(MAX_ENVELOPE_BYTES + 1);
    let nul_or_end = raw[..scan_len].iter().position(|&b| b == 0).unwrap_or(scan_len);
    if nul_or_end == 0 { return None; }
    let text = if nul_or_end > MAX_ENVELOPE_BYTES {
        match std::str::from_utf8(&raw[..MAX_ENVELOPE_BYTES]) {
            Ok(text) => text,
            Err(err) if err.error_len().is_none() => {
                let valid = err.valid_up_to();
                let tail = &raw[valid..raw.len().min(valid + 4)];
                let starts_valid = match std::str::from_utf8(tail) {
                    Ok(_) => true,
                    Err(tail_err) => tail_err.valid_up_to() > 0,
                };
                if !starts_valid { return None; }
                std::str::from_utf8(&raw[..valid]).ok()?
            }
            Err(_) => return None,
        }
    } else {
        std::str::from_utf8(&raw[..nul_or_end]).ok()?
    };
    if text.is_empty() { return None; }

    let (mut start_html, mut end_html, mut start_frag, mut end_frag) = (None, None, None, None);
    let mut header_end = 0;
    let mut saw_header = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.starts_with('<') { break; }
        let Some((key, val)) = trimmed.split_once(':') else { break };
        saw_header = true;
        header_end += line.len();
        let offset = val.trim().parse::<i64>().ok().and_then(|n| usize::try_from(n).ok());
        match key.trim() {
            "StartHTML" => start_html = offset,
            "EndHTML" => end_html = offset,
            "StartFragment" => start_frag = offset,
            "EndFragment" => end_frag = offset,
            _ => {}
        }
    }

    let slice = |s: usize, e: usize| {
        (s >= header_end && s <= e && e <= text.len() && text.is_char_boundary(s) && text.is_char_boundary(e)).then(|| &text[s..e])
    };
    if let (Some(s), Some(e)) = (start_frag, end_frag) && let Some(frag) = slice(s, e) && !frag.is_empty() {
        return Some(clamp_utf8(frag, MAX_RICH_BYTES).to_owned());
    }
    const START_MARK: &str = "<!--StartFragment-->";
    const END_MARK: &str = "<!--EndFragment-->";
    if let Some(s) = text.find(START_MARK).map(|i| i + START_MARK.len())
        && let Some(e) = text[s..].find(END_MARK).map(|i| s + i)
    {
        return Some(clamp_utf8(&text[s..e], MAX_RICH_BYTES).to_owned());
    }
    if let (Some(s), Some(e)) = (start_html, end_html) && let Some(doc) = slice(s, e) && !doc.is_empty() {
        return Some(clamp_utf8(doc, MAX_RICH_BYTES).to_owned());
    }
    let body = if saw_header { &text[header_end..] } else { text }.trim();
    (!body.is_empty()).then(|| clamp_utf8(body, MAX_RICH_BYTES).to_owned())
}

/// Browsers and WebKit read pasteboard HTML without a charset declaration as Latin-1; prepend
/// `<meta charset="utf-8">` when absent in the first 1 KiB.
#[cfg_attr(not(any(test, target_os = "macos", target_os = "ios")), allow(dead_code))]
pub(crate) fn declare_utf8(html: &str) -> Cow<'_, str> {
    let head = &html.as_bytes()[..html.len().min(1024)];
    if head.windows(7).any(|w| w.eq_ignore_ascii_case(b"charset")) {
        return Cow::Borrowed(html);
    }
    const META: &str = "<meta charset=\"utf-8\">";
    let mut out = String::with_capacity(META.len() + html.len());
    out.push_str(META);
    out.push_str(html);
    Cow::Owned(out)
}

#[cfg(test)]
#[path = "html_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "html_fast_tests.rs"]
mod fast_tests;
