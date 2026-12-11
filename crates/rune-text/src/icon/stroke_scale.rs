//! Per-element SVG `stroke-width` scaling (`El::icon_stroke_scale`) shared by monochrome,
//! animated monochrome, and multi-colour (`resvg`) icon paths.

/// Fixed-point denominator for icon `stroke-width` scale quantization (1/256th steps).
pub(crate) const STROKE_SCALE_DENOM: f32 = 256.0;
/// Quantized key for the default `1.0` stroke-width scale.
pub(crate) const DEFAULT_STROKE_SCALE_Q: u16 = 256;
/// Upper bound on stroke-width scaling (64×), keeping caches bounded and stroker inputs safe.
const MAX_STROKE_SCALE: f32 = 64.0;
const MAX_STROKE_SCALE_Q: u16 = 64 * 256;

/// Sanitizes and quantizes `scale` into a bounded `u16` cache key and the exact dequantized
/// `f32` multiplier to rasterize with.
///
/// Non-finite and non-positive values fall back to `1.0` (`DEFAULT_STROKE_SCALE_Q`). Positive
/// values clamp to `[1/256, 64.0]` so tiny positive scales stay stroked and huge values stay
/// bounded.
#[inline]
pub(crate) fn quantize(scale: f32) -> (u16, f32) {
    if !scale.is_finite() || scale <= 0.0 || scale == 1.0 {
        return (DEFAULT_STROKE_SCALE_Q, 1.0);
    }
    let clamped = scale.min(MAX_STROKE_SCALE);
    let q = (clamped * STROKE_SCALE_DENOM).round().clamp(1.0, MAX_STROKE_SCALE_Q as f32) as u16;
    if q == DEFAULT_STROKE_SCALE_Q {
        (DEFAULT_STROKE_SCALE_Q, 1.0)
    } else {
        (q, q as f32 / STROKE_SCALE_DENOM)
    }
}

/// Rewrites an SVG document so every stroked element's effective `stroke-width` (explicit
/// presentation attribute, inline `style="..."`, `<style>` block, or SVG's default `1`) is
/// multiplied by `scale`, while leaving elements with `vector-effect="non-scaling-stroke"` at
/// their unscaled `stroke-width`.
#[cfg(feature = "svg")]
pub(super) fn scale_svg_strokes(doc: &str, scale: f32) -> String {
    if scale == 1.0 {
        return doc.to_owned();
    }
    let bytes = doc.as_bytes();
    let mut out = String::with_capacity(doc.len() + 64);
    let mut inherited_sw: Vec<Option<String>> = Vec::new();
    let mut seen_root_svg = false;
    let mut i = 0usize;

    while i < bytes.len() {
        let Some(rel) = doc[i..].find('<') else {
            out.push_str(&doc[i..]);
            break;
        };
        out.push_str(&doc[i..i + rel]);
        i += rel;
        let rem = &doc[i..];

        if let Some(after) = rem.strip_prefix("<!--") {
            let end = after.find("-->").map_or(bytes.len(), |p| i + 4 + p + 3);
            out.push_str(&doc[i..end]);
            i = end;
            continue;
        }
        if let Some(after) = rem.strip_prefix("<?") {
            let end = after.find("?>").map_or(bytes.len(), |p| i + 2 + p + 2);
            out.push_str(&doc[i..end]);
            i = end;
            continue;
        }
        if let Some(after) = rem.strip_prefix("<![CDATA[") {
            let end = after.find("]]>").map_or(bytes.len(), |p| i + 9 + p + 3);
            out.push_str(&doc[i..end]);
            i = end;
            continue;
        }
        if rem.starts_with("<!DOCTYPE") {
            let end = super::view_box::skip_doctype(doc, i).unwrap_or(bytes.len());
            out.push_str(&doc[i..end]);
            i = end;
            continue;
        }
        if rem.starts_with("<!") {
            let end = super::view_box::skip_markup_decl(bytes, i + 2).unwrap_or(bytes.len());
            out.push_str(&doc[i..end]);
            i = end;
            continue;
        }
        if rem.starts_with("</") {
            let end = rem.find('>').map_or(bytes.len(), |p| i + p + 1);
            inherited_sw.pop();
            out.push_str(&doc[i..end]);
            i = end;
            continue;
        }

        let Some((tag_end, self_closing, tag_name, attrs)) = parse_open_tag(doc, i) else {
            out.push('<');
            i += 1;
            continue;
        };

        let is_root_svg = !seen_root_svg && tag_name == "svg";
        if is_root_svg {
            seen_root_svg = true;
        }

        let mut attr_sw: Option<&str> = None;
        let mut style_sw: Option<String> = None;
        let mut non_scaling = false;
        for a in &attrs {
            if a.name == "stroke-width" {
                attr_sw = Some(a.value);
            } else if a.name == "vector-effect" {
                if a.value.trim() == "non-scaling-stroke" {
                    non_scaling = true;
                }
            } else if a.name == "style" {
                if let Some(v) = css_decl_value(a.value, "stroke-width") {
                    style_sw = Some(v);
                }
                if css_decl_value(a.value, "vector-effect").is_some_and(|v| v.trim() == "non-scaling-stroke") {
                    non_scaling = true;
                }
            }
        }

        let parent_raw = inherited_sw.last().and_then(|o| o.as_deref());
        let own_raw_ref = style_sw.as_deref().or(attr_sw);
        let own_explicit = own_raw_ref.is_some();
        let own_inherited_val = own_raw_ref.and_then(|v| {
            let t = v.trim();
            if t.eq_ignore_ascii_case("inherit") || t.eq_ignore_ascii_case("unset") {
                None
            } else if t.eq_ignore_ascii_case("initial") {
                Some("1")
            } else {
                Some(t)
            }
        });
        let effective_raw = own_inherited_val.or(parent_raw);

        // Emit tag up to closing `>` or `/>`, rewriting attributes as needed.
        let close_start = if self_closing { tag_end - 2 } else { tag_end - 1 };
        let mut cursor = i;
        for a in &attrs {
            if !non_scaling && a.name == "stroke-width" {
                if let Some(scaled) = scale_length_value(a.value, scale) {
                    out.push_str(&doc[cursor..a.val_start]);
                    out.push_str(&scaled);
                    cursor = a.val_end;
                }
            } else if !non_scaling && a.name == "style" {
                let rewritten = scale_css_declarations(a.value, scale);
                if rewritten != a.value {
                    out.push_str(&doc[cursor..a.val_start]);
                    out.push_str(&rewritten);
                    cursor = a.val_end;
                }
            }
        }
        out.push_str(&doc[cursor..close_start]);

        if non_scaling && !own_explicit {
            out.push_str(" stroke-width=\"");
            out.push_str(parent_raw.unwrap_or("1"));
            out.push('"');
        } else if is_root_svg && !non_scaling && !own_explicit {
            out.push_str(" stroke-width=\"");
            out.push_str(&fmt_f64(f64::from(scale)));
            out.push('"');
        }

        out.push_str(&doc[close_start..tag_end]);
        i = tag_end;

        if !self_closing {
            if tag_name.eq_ignore_ascii_case("style") {
                let close_pos = find_style_close(doc, i).unwrap_or(bytes.len());
                let body = &doc[i..close_pos];
                out.push_str(&scale_style_element_body(body, scale));
                i = close_pos;
                if i < bytes.len() {
                    let end = doc[i..].find('>').map_or(bytes.len(), |p| i + p + 1);
                    out.push_str(&doc[i..end]);
                    i = end;
                }
            } else {
                inherited_sw.push(effective_raw.map(str::to_owned));
            }
        }
    }

    out
}

#[cfg(feature = "svg")]
struct Attr<'a> {
    name: &'a str,
    value: &'a str,
    val_start: usize,
    val_end: usize,
}

#[cfg(feature = "svg")]
fn parse_open_tag(doc: &str, start: usize) -> Option<(usize, bool, &str, Vec<Attr<'_>>)> {
    let bytes = doc.as_bytes();
    let mut i = start + 1;
    let name_start = i;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/' {
        i += 1;
    }
    if i == name_start {
        return None;
    }
    let tag_name = &doc[name_start..i];
    let mut attrs = Vec::new();
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        if bytes[i] == b'>' {
            return Some((i + 1, false, tag_name, attrs));
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'>') {
            return Some((i + 2, true, tag_name, attrs));
        }
        let attr_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'=' | b'>' | b'/') {
            i += 1;
        }
        if i == attr_start {
            // Unexpected punctuation inside tag; advance safely.
            i += 1;
            continue;
        }
        let name = &doc[attr_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'=') {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let &quote = bytes.get(i).filter(|&&b| b == b'"' || b == b'\'')?;
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let val_end = i;
        let value = &doc[val_start..val_end];
        i += 1;
        attrs.push(Attr { name, value, val_start, val_end });
    }
}

#[cfg(feature = "svg")]
fn find_style_close(doc: &str, start: usize) -> Option<usize> {
    let bytes = doc.as_bytes();
    let mut i = start;
    while i + 8 <= bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1] == b'/' && bytes[i + 2..i + 7].eq_ignore_ascii_case(b"style") {
            let mut j = i + 7;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if bytes.get(j) == Some(&b'>') {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

#[cfg(feature = "svg")]
fn scale_style_element_body(body: &str, scale: f32) -> String {
    let trimmed = body.trim();
    if let Some(inner) = trimmed.strip_prefix("<![CDATA[").and_then(|s| s.strip_suffix("]]>")) {
        let mut out = String::with_capacity(body.len() + 16);
        out.push_str("<![CDATA[");
        out.push_str(&scale_css_stylesheet(inner, scale));
        out.push_str("]]>");
        out
    } else {
        scale_css_stylesheet(body, scale)
    }
}

#[cfg(feature = "svg")]
fn scale_css_stylesheet(css: &str, scale: f32) -> String {
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len() + 16);
    let mut i = 0usize;
    let mut copied = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = skip_css_comment(bytes, i);
            }
            b'"' | b'\'' => {
                i = skip_css_string(bytes, i);
            }
            b'{' => {
                let block_start = i + 1;
                let mut depth = 1usize;
                let mut nested = false;
                let mut j = block_start;
                while j < bytes.len() && depth > 0 {
                    match bytes[j] {
                        b'/' if bytes.get(j + 1) == Some(&b'*') => j = skip_css_comment(bytes, j),
                        b'"' | b'\'' => j = skip_css_string(bytes, j),
                        b'{' => {
                            depth += 1;
                            nested = true;
                            j += 1;
                        }
                        b'}' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                            j += 1;
                        }
                        _ => j += 1,
                    }
                }
                let inner = &css[block_start..j];
                out.push_str(&css[copied..block_start]);
                if nested {
                    out.push_str(&scale_css_stylesheet(inner, scale));
                } else {
                    out.push_str(&scale_css_declarations(inner, scale));
                }
                if j < bytes.len() {
                    out.push('}');
                    i = j + 1;
                } else {
                    i = j;
                }
                copied = i;
            }
            _ => i += 1,
        }
    }
    out.push_str(&css[copied..]);
    out
}

#[cfg(feature = "svg")]
fn scale_css_declarations(decls: &str, scale: f32) -> String {
    let bytes = decls.as_bytes();
    let mut out = String::with_capacity(decls.len() + 16);
    let mut start = 0usize;
    let mut i = 0usize;

    while i <= bytes.len() {
        let at_end = i == bytes.len();
        if !at_end {
            if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                i = skip_css_comment(bytes, i);
                continue;
            }
            if bytes[i] == b'"' || bytes[i] == b'\'' {
                i = skip_css_string(bytes, i);
                continue;
            }
            if bytes[i] != b';' {
                i += 1;
                continue;
            }
        }
        let decl = &decls[start..i];
        if let Some(colon) = find_css_colon(decl) {
            let prop = strip_css_comments(&decl[..colon]);
            if prop.trim().eq_ignore_ascii_case("stroke-width") {
                let val_slice = &decl[colon + 1..];
                let (val_core, important) = split_css_important(val_slice);
                if let Some(scaled) = scale_length_value(val_core, scale) {
                    out.push_str(&decl[..colon + 1]);
                    let lead_ws = val_slice.len() - val_slice.trim_start().len();
                    out.push_str(&val_slice[..lead_ws]);
                    out.push_str(&scaled);
                    if !important.is_empty() {
                        out.push(' ');
                        out.push_str(important);
                    }
                } else {
                    out.push_str(decl);
                }
            } else {
                out.push_str(decl);
            }
        } else {
            out.push_str(decl);
        }
        if !at_end {
            out.push(';');
            i += 1;
            start = i;
        } else {
            break;
        }
    }
    out
}

#[cfg(feature = "svg")]
fn css_decl_value(decls: &str, target: &str) -> Option<String> {
    let bytes = decls.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut found = None;

    while i <= bytes.len() {
        let at_end = i == bytes.len();
        if !at_end {
            if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                i = skip_css_comment(bytes, i);
                continue;
            }
            if bytes[i] == b'"' || bytes[i] == b'\'' {
                i = skip_css_string(bytes, i);
                continue;
            }
            if bytes[i] != b';' {
                i += 1;
                continue;
            }
        }
        let decl = &decls[start..i];
        if let Some(colon) = find_css_colon(decl) {
            let prop = strip_css_comments(&decl[..colon]);
            if prop.trim().eq_ignore_ascii_case(target) {
                let (val_core, _) = split_css_important(&decl[colon + 1..]);
                let val = strip_css_comments(val_core);
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    found = Some(trimmed.to_owned());
                }
            }
        }
        if !at_end {
            i += 1;
            start = i;
        } else {
            break;
        }
    }
    found
}

#[cfg(feature = "svg")]
fn find_css_colon(decl: &str) -> Option<usize> {
    let bytes = decl.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = skip_css_comment(bytes, i),
            b'"' | b'\'' => i = skip_css_string(bytes, i),
            b':' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

#[cfg(feature = "svg")]
fn strip_css_comments(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = skip_css_comment(bytes, i);
        } else {
            let start = i;
            i += 1;
            while i < bytes.len() && !(bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*')) {
                i += 1;
            }
            out.push_str(&s[start..i]);
        }
    }
    out
}

#[cfg(feature = "svg")]
fn split_css_important(val: &str) -> (&str, &str) {
    let trimmed = val.trim_end();
    if let Some(bang) = trimmed.rfind('!') {
        let after = trimmed[bang + 1..].trim();
        if after.eq_ignore_ascii_case("important") {
            return (trimmed[..bang].trim_end(), &trimmed[bang..]);
        }
    }
    (trimmed, "")
}

#[cfg(feature = "svg")]
fn skip_css_comment(bytes: &[u8], mut i: usize) -> usize {
    i += 2;
    while i + 1 < bytes.len() {
        if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            return i + 2;
        }
        i += 1;
    }
    bytes.len()
}

#[cfg(feature = "svg")]
fn skip_css_string(bytes: &[u8], mut i: usize) -> usize {
    let quote = bytes[i];
    i += 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

/// Multiplies a single SVG/CSS `stroke-width` length value by `scale`, preserving any unit
/// suffix (`px`, `pt`, `em`, `%`, ...). Returns `None` for `inherit`, `unset`, `0`, or
/// unrecognized values.
#[cfg(feature = "svg")]
fn scale_length_value(raw: &str, scale: f32) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("inherit") || s.eq_ignore_ascii_case("unset") {
        return None;
    }
    if s.eq_ignore_ascii_case("initial") {
        return Some(fmt_f64(f64::from(scale)));
    }
    let bytes = s.as_bytes();
    let mut i = 0usize;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let has_int = i > int_start;
    let mut has_frac = false;
    if i < bytes.len() && bytes[i] == b'.' {
        let frac_start = i + 1;
        let mut j = frac_start;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > frac_start {
            has_frac = true;
            i = j;
        } else if has_int {
            i += 1;
        }
    }
    if !has_int && !has_frac {
        return None;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut j = i + 1;
        if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
            j += 1;
        }
        let exp_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > exp_start {
            i = j;
        }
    }
    let num_str = &s[..i];
    let unit = &s[i..];
    if !unit.is_empty() && unit != "%" && !unit.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let val: f64 = num_str.parse().ok()?;
    if !val.is_finite() || val <= 0.0 {
        return None;
    }
    let scaled = val * f64::from(scale);
    if !scaled.is_finite() || scaled <= 0.0 {
        return None;
    }
    let mut out = fmt_f64(scaled);
    out.push_str(unit);
    Some(out)
}

#[cfg(feature = "svg")]
fn fmt_f64(v: f64) -> String {
    let mut s = format!("{v:.6}");
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    if s.is_empty() || s == "-0" {
        s.clear();
        s.push('0');
    }
    s
}
