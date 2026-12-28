//! Safe HTML subset import and export for [`TextEdit`](super::TextEdit).
//!
//! Supported elements:
//! - Inline: `<b>`, `<strong>`, `<i>`, `<em>`, `<u>`, `<ins>`, `<s>`, `<del>`, `<strike>`,
//!   `<a href="...">`, `<code>`, `<font color="...">`, CSS `style` attributes (`font-weight`,
//!   `font-style`, `text-decoration`, `text-decoration-line`, `color`, `white-space`,
//!   `white-space-collapse`), `<span data-pill="id">`
//!   for [`Mark::Pill`], and opt-in `<img src="..." alt="...">` mapping via [`HtmlOptions`].
//! - Block: `<p>`, `<div>`, `<br>`, `<ul>`, `<ol>`, `<li>`, `<blockquote>`, `<pre>`.
//! - Stripped with content: `<script>`, `<style>`, `<head>`.
//! - Unknown tags drop their wrapper and keep their text. Nothing is executed, dangerous link
//!   schemes (`javascript:`, `vbscript:`, `data:`) are rejected, and active-script image schemes
//!   (`javascript:`, `vbscript:`) are rejected on export.

use std::borrow::Cow;

use super::Mark;

pub(crate) mod color;
mod options;
mod parse;
mod serialize;

pub use options::{HtmlImage, HtmlOptions, HtmlPill, IMAGE_FALLBACK_LABEL};
pub(crate) use color::normalize_hex;
pub(crate) use parse::parse_html_with;
pub(crate) use serialize::serialize_html_with;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListKind {
    Bullet,
    Numbered,
}

/// Inline CSS whitespace-preservation mode inherited across HTML elements outside `<pre>`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WhiteSpace {
    #[default]
    Normal,
    /// Preserves spaces, tabs, and line breaks (`white-space: pre | pre-wrap | break-spaces`,
    /// `white-space-collapse: preserve | break-spaces`, or `<span class="Apple-tab-span">`).
    Pre,
    /// Preserves spaces and tabs while turning line breaks into spaces
    /// (`white-space-collapse: preserve-spaces`).
    PreserveSpaces,
}

/// Safe URL check for `<a href="...">`: allows `http:`, `https:`, `mailto:` and `tel:`, and
/// scheme-less URLs. Browsers drop ASCII tabs and newlines anywhere in a URL and leading
/// controls and spaces, so `java\tscript:` is checked as `javascript:`; anything else with a
/// scheme (`javascript:`, `data:`, `file:`, app-specific schemes) is rejected.
pub(crate) fn is_safe_href(url: &str) -> bool {
    // Max allowed scheme is 6 bytes (`mailto`); a 7-byte stack buffer captures any longer scheme
    // as a non-match with zero heap allocation.
    let mut scheme = [0u8; 7];
    let mut scheme_len = 0usize;
    let mut saw_any = false;
    for c in url.chars().filter(|c| !c.is_control() && !c.is_whitespace()).take(64) {
        saw_any = true;
        if c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.') {
            if scheme_len < scheme.len() {
                scheme[scheme_len] = (c as u8).to_ascii_lowercase();
                scheme_len += 1;
            }
        } else if c == ':' {
            return matches!(&scheme[..scheme_len], b"http" | b"https" | b"mailto" | b"tel");
        } else {
            // No scheme: a relative path, `www.example.com` or `#fragment`.
            return true;
        }
    }
    saw_any
}

const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
const SWAR_LT20_BIAS: u64 = SWAR_LO * 0x60;

/// Sets bit 7 of each byte lane iff that lane equals `b` (strictly carry-free).
#[inline]
const fn swar_eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ ((b as u64) * SWAR_LO);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

#[inline]
fn swar_find(bytes: &[u8], word_mask: impl Fn(u64) -> u64, byte_pred: impl Fn(u8) -> bool) -> Option<usize> {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let mask = word_mask(u64::from_le_bytes(*chunk));
        if mask != 0 {
            return Some(idx * 8 + (mask.trailing_zeros() >> 3) as usize);
        }
    }
    tail.iter().position(|&b| byte_pred(b)).map(|lane| chunks.len() * 8 + lane)
}

/// Returns the offset of the first `needle` byte in `bytes` using 8-byte carry-free SWAR.
#[inline]
fn find_byte(bytes: &[u8], needle: u8) -> Option<usize> {
    swar_find(bytes, |w| swar_eq_byte(w, needle), |b| b == needle)
}

/// Decodes HTML entities (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`, `&nbsp;`, `&#123;`, `&#x1F600;`),
/// borrowing `input` without allocating when it contains no `&`.
fn decode_entities_cow(input: &str) -> Cow<'_, str> {
    let Some(first) = find_byte(input.as_bytes(), b'&') else {
        return Cow::Borrowed(input);
    };
    let mut out = String::with_capacity(input.len());
    out.push_str(&input[..first]);
    let mut rest = &input[first + 1..];
    loop {
        // Entities are short: look for `;` in the next 33 bytes only, so a run of bare `&`s
        // stays linear.
        let window = &rest.as_bytes()[..rest.len().min(33)];
        let decoded = window.iter().position(|&b| b == b';').and_then(|semi| {
            let entity = &rest[..semi];
            if entity.is_empty() || entity.contains(char::is_whitespace) {
                return None;
            }
            let ch = if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(dec) = entity.strip_prefix('#') {
                dec.parse::<u32>().ok().and_then(char::from_u32)
            } else {
                match entity {
                    "amp" | "AMP" => Some('&'),
                    "lt" | "LT" => Some('<'),
                    "gt" | "GT" => Some('>'),
                    "quot" | "QUOT" => Some('"'),
                    "apos" | "#39" => Some('\''),
                    "nbsp" | "NBSP" => Some('\u{00a0}'),
                    "copy" => Some('©'),
                    "mdash" => Some('—'),
                    "ndash" => Some('–'),
                    "hellip" => Some('…'),
                    "lsquo" => Some('‘'),
                    "rsquo" => Some('’'),
                    "ldquo" => Some('“'),
                    "rdquo" => Some('”'),
                    "bull" => Some('•'),
                    // Browsers decode these in an `href` too, so `javascript&colon;` is still a scheme.
                    "colon" => Some(':'),
                    "Tab" => Some('\t'),
                    "NewLine" => Some('\n'),
                    _ => None,
                }
            };
            ch.map(|c| (c, semi))
        });
        if let Some((ch, semi)) = decoded {
            out.push(ch);
            rest = &rest[semi + 1..];
        } else {
            out.push('&');
        }
        let Some(amp) = find_byte(rest.as_bytes(), b'&') else {
            break;
        };
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Safe URL check for `<img src="...">` on export: rejects empty/whitespace-only sources and
/// active-script schemes (`javascript:`, `vbscript:`, case-insensitive after stripping control
/// and whitespace characters, matching [`is_safe_href`]), while allowing `https:`, `http:`,
/// `data:`, `blob:`, `cid:`, relative paths, and app-defined asset schemes.
fn is_safe_img_src(url: &str) -> bool {
    // Max rejected scheme is 10 bytes (`javascript`); an 11-byte stack buffer distinguishes longer
    // schemes without heap allocation.
    let mut scheme = [0u8; 11];
    let mut scheme_len = 0usize;
    let mut saw_any = false;
    for c in url.chars().filter(|c| !c.is_control() && !c.is_whitespace()).take(64) {
        saw_any = true;
        if c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.') {
            if scheme_len < scheme.len() {
                scheme[scheme_len] = (c as u8).to_ascii_lowercase();
                scheme_len += 1;
            }
        } else if c == ':' {
            return !matches!(&scheme[..scheme_len], b"javascript" | b"vbscript");
        } else {
            return true;
        }
    }
    saw_any
}

fn escape_html(s: &str, out: &mut String) {
    let bytes = s.as_bytes();
    let (mut pos, mut last) = (0usize, 0usize);
    while let Some(rel) = swar_find(
        &bytes[pos..],
        |w| swar_eq_byte(w, b'&') | swar_eq_byte(w, b'<') | swar_eq_byte(w, b'>') | swar_eq_byte(w, b'"'),
        |b| matches!(b, b'&' | b'<' | b'>' | b'"'),
    ) {
        let i = pos + rel;
        pos = i + 1;
        let esc = match bytes[i] {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            _ => continue,
        };
        out.push_str(&s[last..i]);
        out.push_str(esc);
        last = pos;
    }
    out.push_str(&s[last..]);
}

/// Escapes `s` for a double-quoted HTML attribute value: escapes `&`, `<`, `>`, `"`, and `'`,
/// strips `\0`, and encodes `\t`, `\r`, and `\n` as numeric character references.
fn escape_html_attr(s: &str, out: &mut String) {
    let bytes = s.as_bytes();
    let (mut pos, mut last) = (0usize, 0usize);
    while let Some(rel) = swar_find(
        &bytes[pos..],
        |w| {
            let lo = w & SWAR_LO7;
            let lt20 = !w & !lo.wrapping_add(SWAR_LT20_BIAS) & SWAR_HI;
            lt20 | swar_eq_byte(w, b'&') | swar_eq_byte(w, b'<') | swar_eq_byte(w, b'>') | swar_eq_byte(w, b'"') | swar_eq_byte(w, b'\'')
        },
        |b| matches!(b, b'&' | b'<' | b'>' | b'"' | b'\'' | b'\0' | b'\t' | b'\r' | b'\n'),
    ) {
        let i = pos + rel;
        pos = i + 1;
        let esc = match bytes[i] {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => "&#39;",
            b'\0' => "",
            b'\t' => "&#9;",
            b'\r' => "&#13;",
            b'\n' => "&#10;",
            _ => continue,
        };
        out.push_str(&s[last..i]);
        out.push_str(esc);
        last = pos;
    }
    out.push_str(&s[last..]);
}

/// Extracts an HTML attribute's value from a tag tail (`href="..."`, `style='...'`, `href=foo`).
fn extract_attr<'a>(attrs: &'a str, name: &str) -> Option<Cow<'a, str>> {
    if attrs.trim_ascii().is_empty() {
        return None;
    }
    let bytes = attrs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let key_start = i;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_' | b':')) {
            i += 1;
        }
        if i == key_start {
            i += 1;
            continue;
        }
        let key = &attrs[key_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let val = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            let v = &attrs[val_start..i];
            if i < bytes.len() {
                i += 1;
            }
            v
        } else {
            let val_start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && bytes[i] != b'>'
                && !(bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'>'))
            {
                i += 1;
            }
            &attrs[val_start..i]
        };
        if key.eq_ignore_ascii_case(name) {
            return Some(decode_entities_cow(val));
        }
    }
    None
}

const MARK_KIND_COUNT: usize = 8;

/// Parses inline CSS `style="..."` for `font-weight`, `font-style`, `text-decoration`, `color`,
/// and `white-space` / `white-space-collapse`.
fn parse_style_marks(
    style: &str,
    add: &mut [Option<Mark>; MARK_KIND_COUNT],
    remove: &mut u8,
    white_space: &mut Option<WhiteSpace>,
) {
    for decl in style.split(';') {
        let Some((prop, val)) = decl.split_once(':') else { continue };
        let prop = prop.trim();
        let val = val.trim();
        if prop.eq_ignore_ascii_case("font-weight") {
            let v = val.split_whitespace().next().unwrap_or("");
            // Parse a numeric weight once: `400` (common in pasted Docs/Word HTML) reached both arms.
            let weight = v.parse::<f32>().ok();
            if v.eq_ignore_ascii_case("bold")
                || v.eq_ignore_ascii_case("bolder")
                || weight.is_some_and(|w| w >= 600.0)
            {
                add[Mark::Bold.kind_order() as usize] = Some(Mark::Bold);
            } else if v.eq_ignore_ascii_case("normal")
                || v.eq_ignore_ascii_case("lighter")
                || weight.is_some_and(|w| w < 600.0)
            {
                *remove |= 1u8 << Mark::Bold.kind_order();
            }
        } else if prop.eq_ignore_ascii_case("font-style") {
            let v = val.split_whitespace().next().unwrap_or("");
            if v.eq_ignore_ascii_case("italic") || v.eq_ignore_ascii_case("oblique") {
                add[Mark::Italic.kind_order() as usize] = Some(Mark::Italic);
            } else if v.eq_ignore_ascii_case("normal") {
                *remove |= 1u8 << Mark::Italic.kind_order();
            }
        } else if prop.eq_ignore_ascii_case("text-decoration")
            || prop.eq_ignore_ascii_case("text-decoration-line")
        {
            for tok in val.split_whitespace() {
                if tok.eq_ignore_ascii_case("underline") {
                    add[Mark::Underline.kind_order() as usize] = Some(Mark::Underline);
                } else if tok.eq_ignore_ascii_case("line-through") {
                    add[Mark::Strike.kind_order() as usize] = Some(Mark::Strike);
                } else if tok.eq_ignore_ascii_case("none") {
                    *remove |= (1u8 << Mark::Underline.kind_order()) | (1u8 << Mark::Strike.kind_order());
                }
            }
        } else if prop.eq_ignore_ascii_case("color")
            && let Some(hex) = color::parse_css_color(val)
        {
            let mark = Mark::Color(hex);
            let slot = mark.kind_order() as usize;
            add[slot] = Some(mark);
        } else if prop.eq_ignore_ascii_case("white-space")
            || prop.eq_ignore_ascii_case("white-space-collapse")
        {
            let raw = val.split('!').next().unwrap_or("");
            let mut parsed = None;
            for v in raw.split_whitespace() {
                if v.eq_ignore_ascii_case("pre")
                    || v.eq_ignore_ascii_case("pre-wrap")
                    || v.eq_ignore_ascii_case("break-spaces")
                    || v.eq_ignore_ascii_case("preserve")
                {
                    parsed = Some(WhiteSpace::Pre);
                } else if v.eq_ignore_ascii_case("preserve-spaces") {
                    parsed = Some(WhiteSpace::PreserveSpaces);
                } else if v.eq_ignore_ascii_case("normal")
                    || v.eq_ignore_ascii_case("pre-line")
                    || v.eq_ignore_ascii_case("collapse")
                    || v.eq_ignore_ascii_case("preserve-breaks")
                {
                    parsed = Some(WhiteSpace::Normal);
                } else if v.eq_ignore_ascii_case("nowrap") && parsed.is_none() {
                    parsed = Some(WhiteSpace::Normal);
                }
            }
            if parsed.is_some() {
                *white_space = parsed;
            }
        }
    }
}
