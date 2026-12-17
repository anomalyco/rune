//! SVG `viewBox` resolution and `preserveAspectRatio="xMidYMid meet"` mapping for [`super::Icon`].
//!
//! Shared across all three icon paths (static monochrome, animated monochrome, and multi-colour
//! `rune-svg`) so non-square and non-zero-origin viewBoxes centre identically everywhere.

use rune_svg::Transform;

use super::anim::parse::MAX_VIEW_DIM;

const MAX_ROOT_ATTRS: usize = 64;

/// Parsed opening tag of a single root `<svg ...>` wrapper in an icon body.
pub(super) struct RootSvg<'a> {
    /// Parsed attributes on the opening `<svg>` tag.
    pub attrs: Vec<SvgAttr<'a>>,
}

pub(super) struct SvgAttr<'a> {
    pub name: &'a str,
    pub value: &'a str,
}

/// Resolves an icon's `[min_x, min_y, width, height]` viewBox: if `body` is a single root
/// `<svg ...>` carrying a `viewBox` attribute, that attribute is authoritative (an invalid or
/// zero-sized `viewBox` disables rendering and returns `None`); otherwise falls back to the square
/// `[0, 0, view, view]` box from `Icon::view`.
pub(super) fn resolve(body: &str, view: f32) -> Option<[f32; 4]> {
    if let Some(root) = parse_root_svg(body)
        && let Some(attr) = root.attrs.iter().find(|a| a.name == "viewBox")
    {
        return parse_view_box_attr(attr.value);
    }
    if view.is_finite() && view > 0.0 && view <= MAX_VIEW_DIM {
        Some([0.0, 0.0, view, view])
    } else {
        None
    }
}

/// Maps `viewBox = [min_x, min_y, width, height]` into a square `size × size` device-pixel box
/// following SVG's default `preserveAspectRatio="xMidYMid meet"`.
///
/// For the common square origin-zero box `[0, 0, v, v]`, returns `Transform::scale(size / v, size / v)`
/// directly so existing square icons produce bit-identical coverage.
pub(super) fn transform([vx, vy, vw, vh]: [f32; 4], size: f32) -> Transform {
    let (s, ox, oy) = if vw == vh {
        (size / vw, 0.0, 0.0)
    } else if vw > vh {
        let s = size / vw;
        (s, 0.0, (size - vh * s) * 0.5)
    } else {
        let s = size / vh;
        (s, (size - vw * s) * 0.5, 0.0)
    };
    let tx = if vx == 0.0 { ox } else { ox - vx * s };
    let ty = if vy == 0.0 { oy } else { oy - vy * s };
    if tx == 0.0 && ty == 0.0 {
        Transform::scale(s, s)
    } else {
        Transform::new(s, 0.0, 0.0, s, tx, ty)
    }
}

/// Parses an SVG `viewBox` attribute value: four finite numbers `min-x min-y width height`
/// separated by whitespace and/or at most one comma between adjacent numbers, with positive
/// `width` and `height` within `MAX_VIEW_DIM`.
pub(super) fn parse_view_box_attr(raw: &str) -> Option<[f32; 4]> {
    let bytes = raw.as_bytes();
    let mut i = 0;
    let mut nums = [0.0f32; 4];
    for (slot, num) in nums.iter_mut().enumerate() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if slot > 0 && i < bytes.len() && bytes[i] == b',' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b',' {
            i += 1;
        }
        if i == start {
            return None;
        }
        let v: f32 = raw[start..i].parse().ok()?;
        if !v.is_finite() {
            return None;
        }
        *num = v;
    }
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i != bytes.len() {
        return None;
    }
    let [vx, vy, vw, vh] = nums;
    if vw <= 0.0 || vh <= 0.0 || vw > MAX_VIEW_DIM || vh > MAX_VIEW_DIM {
        return None;
    }
    Some([vx, vy, vw, vh])
}

/// Given `bytes[start]` is `b'"'` or `b'\''`, returns the byte offset immediately after the
/// matching closing quote (always a UTF-8 char boundary), or `None` if unclosed.
pub(super) fn skip_quoted(bytes: &[u8], start: usize) -> Option<usize> {
    let quote = *bytes.get(start)?;
    debug_assert!(quote == b'"' || quote == b'\'');
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == quote {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

/// Starting immediately after `<!`, skips a single `<!...>` markup declaration (respecting quoted
/// strings and rejecting unexpected unquoted `<`) and returns the byte offset immediately after
/// `>` (always a UTF-8 char boundary), or `None` if unclosed or malformed.
pub(super) fn skip_markup_decl(bytes: &[u8], mut i: usize) -> Option<usize> {
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_quoted(bytes, i)?,
            b'>' => return Some(i + 1),
            b'<' => return None,
            _ => i += 1,
        }
    }
    None
}

/// Advances past a well-bracketed `<!DOCTYPE ...>` declaration starting at `start`, including
/// quoted strings and an optional `[...]` internal subset containing XML comments, processing
/// instructions, and `<!...>` markup declarations.
///
/// Returns the byte offset immediately after the closing `>` (always a UTF-8 char boundary), or
/// `None` if unclosed or malformed. Never expands XML entities or performs external lookups.
pub(super) fn skip_doctype(src: &str, start: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    if !bytes.get(start..)?.starts_with(b"<!DOCTYPE") {
        return None;
    }
    let mut i = start + 9;
    if !bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
        return None;
    }
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if matches!(bytes.get(i), None | Some(b'>' | b'[' | b']' | b'<' | b'"' | b'\'')) {
        return None;
    }
    let mut in_subset = false;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_quoted(bytes, i)?,
            b'[' => {
                in_subset = true;
                i += 1;
                break;
            }
            b'>' => return Some(i + 1),
            b'<' => return None,
            _ => i += 1,
        }
    }
    if !in_subset {
        return None;
    }
    while i < bytes.len() {
        match bytes[i] {
            b']' => {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                return (bytes.get(i) == Some(&b'>')).then_some(i + 1);
            }
            b'<' => {
                // `bytes[i] == b'<'` is ASCII, so `i` and ASCII prefix lengths are char boundaries.
                let rem = &src[i..];
                if let Some(after) = rem.strip_prefix("<!--") {
                    let end = after.find("-->")?;
                    i += 4 + end + 3;
                } else if let Some(after) = rem.strip_prefix("<?") {
                    let end = after.find("?>")?;
                    i += 2 + end + 2;
                } else if rem.starts_with("<!") {
                    i = skip_markup_decl(bytes, i + 2)?;
                } else {
                    return None;
                }
            }
            b'"' | b'\'' => i = skip_quoted(bytes, i)?,
            _ => i += 1,
        }
    }
    None
}

/// Advances past ASCII whitespace, XML comments (`<!--...-->`), processing instructions
/// (`<?...?>`), and — when `allow_doctype` is true — at most one `<!DOCTYPE ...>` declaration.
/// Returns `None` on an unclosed/malformed construct or any other `<!` declaration.
fn skip_misc(src: &str, mut pos: usize, allow_doctype: bool) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut seen_doctype = false;
    loop {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let rem = &src[pos..];
        if let Some(after) = rem.strip_prefix("<!--") {
            let end = after.find("-->")?;
            pos += 4 + end + 3;
            continue;
        }
        if let Some(after) = rem.strip_prefix("<?") {
            let end = after.find("?>")?;
            pos += 2 + end + 2;
            continue;
        }
        if allow_doctype && !seen_doctype && rem.starts_with("<!DOCTYPE") {
            pos = skip_doctype(src, pos)?;
            seen_doctype = true;
            continue;
        }
        if rem.starts_with("<!") {
            return None;
        }
        return Some(pos);
    }
}

/// Parses the opening tag of `body` if and only if `body` consists of a single root `<svg ...>`
/// element (with optional UTF-8 BOM, surrounding whitespace, XML declarations, comments, and a
/// prolog `<!DOCTYPE ...>`).
pub(super) fn parse_root_svg(body: &str) -> Option<RootSvg<'_>> {
    let start = if body.starts_with('\u{FEFF}') { '\u{FEFF}'.len_utf8() } else { 0 };
    let tag_start = skip_misc(body, start, true)?;
    let bytes = body.as_bytes();
    if !body[tag_start..].starts_with("<svg") {
        return None;
    }
    let mut i = tag_start + 4;
    let next = *bytes.get(i)?;
    if !next.is_ascii_whitespace() && next != b'>' && next != b'/' {
        return None;
    }

    let mut attrs = Vec::new();
    let (tag_end, self_closing) = loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        if bytes[i] == b'>' {
            break (i + 1, false);
        }
        if bytes[i] == b'/' {
            if bytes.get(i + 1) != Some(&b'>') {
                return None;
            }
            break (i + 2, true);
        }
        let attr_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'=' | b'>' | b'/') {
            i += 1;
        }
        let name = &body[attr_start..i];
        if name.is_empty() {
            return None;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'=') {
            return None;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if !matches!(bytes.get(i), Some(b'"' | b'\'')) {
            return None;
        }
        let val_start = i + 1;
        let after_q = skip_quoted(bytes, i)?;
        let value = &body[val_start..after_q - 1];
        i = after_q;
        if attrs.len() >= MAX_ROOT_ATTRS {
            return None;
        }
        attrs.push(SvgAttr { name, value });
    };

    // Confirm no sibling elements follow this root <svg>: walk nested <svg> tags if not self-closing.
    let after_root = if self_closing { tag_end } else { find_matching_svg_close(body, tag_end)? };
    let tail = skip_misc(body, after_root, false)?;
    if tail != body.len() {
        return None;
    }

    Some(RootSvg { attrs })
}

/// Returns `true` if `c` matches the XML 1.0 `NameStartChar` production.
#[inline]
fn is_xml_name_start(c: char) -> bool {
    matches!(
        c,
        'A'..='Z'
            | '_'
            | 'a'..='z'
            | ':'
            | '\u{C0}'..='\u{D6}'
            | '\u{D8}'..='\u{F6}'
            | '\u{F8}'..='\u{2FF}'
            | '\u{370}'..='\u{37D}'
            | '\u{37F}'..='\u{1FFF}'
            | '\u{200C}'..='\u{200D}'
            | '\u{2070}'..='\u{218F}'
            | '\u{2C00}'..='\u{2FEF}'
            | '\u{3001}'..='\u{D7FF}'
            | '\u{F900}'..='\u{FDCF}'
            | '\u{FDF0}'..='\u{FFFD}'
            | '\u{10000}'..='\u{EFFFF}'
    )
}

/// Starting immediately after an opening `<svg ...>`, finds the byte offset immediately after its
/// matching `</svg>`, respecting XML comments, CDATA sections, processing instructions, quoted
/// attribute values, and nested `<svg>` elements.
fn find_matching_svg_close(body: &str, mut pos: usize) -> Option<usize> {
    let bytes = body.as_bytes();
    let mut depth = 1usize;
    while pos < bytes.len() {
        let rel = body[pos..].find('<')?;
        pos += rel;
        let rem = &body[pos..];
        if let Some(after) = rem.strip_prefix("<!--") {
            let end = after.find("-->")?;
            pos += 4 + end + 3;
            continue;
        }
        if let Some(after) = rem.strip_prefix("<![CDATA[") {
            let end = after.find("]]>")?;
            pos += 9 + end + 3;
            continue;
        }
        if let Some(after) = rem.strip_prefix("<?") {
            let end = after.find("?>")?;
            pos += 2 + end + 2;
            continue;
        }
        if rem.starts_with("<!") {
            return None;
        }
        if rem.starts_with("</") {
            let close = rem.find('>')?;
            let tag = rem[2..close].trim();
            pos += close + 1;
            if tag == "svg" {
                depth -= 1;
                if depth == 0 {
                    return Some(pos);
                }
            }
            continue;
        }
        // Ignore a stray `<` not immediately followed by an XML 1.0 `NameStartChar` so malformed
        // text such as `<title>a < b</title>`, `1<2</svg>`, or `1<·2</svg>` does not swallow a
        // closing tag.
        let Some(first) = rem[1..].chars().next() else {
            return None;
        };
        if !is_xml_name_start(first) {
            pos += 1;
            continue;
        }
        // Opening or self-closing tag: scan tag name and skip quoted attribute values until `>`.
        let mut i = pos + 1;
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/' {
            i += 1;
        }
        let tag = &body[name_start..i];
        let mut self_closing = false;
        while i < bytes.len() {
            match bytes[i] {
                b'"' | b'\'' => i = skip_quoted(bytes, i)?,
                b'/' if bytes.get(i + 1) == Some(&b'>') => {
                    self_closing = true;
                    i += 2;
                    break;
                }
                b'>' => {
                    i += 1;
                    break;
                }
                _ => i += 1,
            }
        }
        if tag == "svg" && !self_closing {
            depth += 1;
        }
        pos = i;
    }
    None
}
