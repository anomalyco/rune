//! Pure-Rust Apple XML and binary `bplist00` top-level `Info.plist` string reader and key
//! validator (zero `unsafe`, zero subprocesses).

#![forbid(unsafe_code)]

use std::path::Path;

const MAX_PLIST_BYTES: usize = 2 * 1024 * 1024;

/// Default top-level `Info.plist` key read as the macOS bundle version.
pub const DEFAULT_VERSION_KEY: &str = "CFBundleShortVersionString";

/// Validates a top-level `Info.plist` key name before reading it or passing it to `PlistBuddy`.
///
/// Rejects empty or whitespace-only keys, leading or trailing whitespace, ASCII control
/// characters (`< 0x20` or `0x7f`), quotes (`'`, `"`), colons (`:`), and backslashes (`\`) so the
/// `/usr/libexec/PlistBuddy -c "Print :<key>"` fallback can never traverse nested paths or inject
/// commands.
pub fn validate_plist_key(key: &str) -> Result<&str, String> {
    if key.trim().is_empty() {
        return Err("Info.plist key must not be empty".to_owned());
    }
    if key.trim() != key {
        return Err(format!(
            "Info.plist key {key:?} must not have leading or trailing whitespace"
        ));
    }
    if key
        .bytes()
        .any(|b| b < 0x20 || b == 0x7f || matches!(b, b'\'' | b'"' | b':' | b'\\'))
    {
        return Err(format!(
            "Info.plist key {key:?} contains disallowed characters"
        ));
    }
    Ok(key)
}

/// Reads `(CFBundleIdentifier, CFBundleShortVersionString)` directly from an XML or binary
/// `bplist00` `Info.plist` natively in Rust without spawning `/usr/libexec/PlistBuddy`.
pub fn read_plist_identity(app: &Path) -> Result<(String, String), String> {
    read_plist_identity_with_key(app, DEFAULT_VERSION_KEY)
}

/// Reads `(CFBundleIdentifier, <version_key>)` directly from an XML or binary `bplist00`
/// `Info.plist` natively in Rust without spawning `/usr/libexec/PlistBuddy`.
pub fn read_plist_identity_with_key(
    app: &Path,
    version_key: &str,
) -> Result<(String, String), String> {
    let version_key = validate_plist_key(version_key)?;
    let plist = app.join("Contents/Info.plist");
    let bytes = std::fs::read(&plist).map_err(|e| format!("could not read Info.plist: {e}"))?;
    if bytes.len() > MAX_PLIST_BYTES {
        return Err("Info.plist exceeds 2 MiB safety limit".to_owned());
    }
    let id = extract_plist_string(&bytes, "CFBundleIdentifier")?
        .ok_or_else(|| "Info.plist has no CFBundleIdentifier".to_owned())?;
    let version = extract_plist_string(&bytes, version_key)?
        .ok_or_else(|| format!("Info.plist has no {version_key}"))?;
    Ok((id, version))
}

/// Reads a single top-level `<dict>` string key from an XML or binary `bplist00` `Info.plist`.
pub fn read_plist_string(plist: &Path, key: &str) -> Result<String, String> {
    let key = validate_plist_key(key)?;
    let bytes = std::fs::read(plist).map_err(|e| format!("could not read Info.plist: {e}"))?;
    if bytes.len() > MAX_PLIST_BYTES {
        return Err("Info.plist exceeds 2 MiB safety limit".to_owned());
    }
    extract_plist_string(&bytes, key)?.ok_or_else(|| format!("Info.plist has no {key}"))
}

fn extract_plist_string(bytes: &[u8], key: &str) -> Result<Option<String>, String> {
    if bytes.starts_with(b"bplist00") {
        return extract_bplist00_string(bytes, key);
    }
    if bytes.starts_with(b"bplist") {
        return Err("unsupported binary plist version".to_owned());
    }
    let text =
        std::str::from_utf8(bytes).map_err(|_| "Info.plist is not valid UTF-8 XML".to_owned())?;
    Ok(extract_xml_plist_string(text, key))
}

/// Pure-Rust Apple `bplist00` top-level dictionary string reader (zero `unsafe`, zero subprocess).
fn extract_bplist00_string(data: &[u8], wanted_key: &str) -> Result<Option<String>, String> {
    if data.len() < 40 {
        return Err("truncated bplist00 file".to_owned());
    }
    let trailer = &data[data.len() - 32..];
    let off_size = trailer[6] as usize;
    let ref_size = trailer[7] as usize;
    if !matches!(off_size, 1 | 2 | 4 | 8) || !matches!(ref_size, 1 | 2 | 4 | 8) {
        return Err("invalid bplist00 integer width".to_owned());
    }
    let num_objects = read_be_u64(&trailer[8..16]) as usize;
    let top_object = read_be_u64(&trailer[16..24]) as usize;
    let offset_table_off = read_be_u64(&trailer[24..32]) as usize;

    let table_bytes = num_objects
        .checked_mul(off_size)
        .ok_or_else(|| "bplist00 offset table overflow".to_owned())?;
    let table_end = offset_table_off
        .checked_add(table_bytes)
        .ok_or_else(|| "bplist00 offset table out of range".to_owned())?;
    if table_end > data.len() - 32 || top_object >= num_objects {
        return Err("bplist00 trailer out of bounds".to_owned());
    }

    let obj_offset = |idx: usize| -> Result<usize, String> {
        if idx >= num_objects {
            return Err("bplist00 object index out of range".to_owned());
        }
        let pos = offset_table_off + idx * off_size;
        let off = read_be_uint(&data[pos..pos + off_size]) as usize;
        if off >= offset_table_off {
            return Err("bplist00 object offset out of range".to_owned());
        }
        Ok(off)
    };

    let top_off = obj_offset(top_object)?;
    let marker = *data
        .get(top_off)
        .ok_or_else(|| "bplist00 top object out of range".to_owned())?;
    if (marker & 0xf0) != 0xd0 {
        return Err("bplist00 root is not a dictionary".to_owned());
    }
    let (pair_count, body_off) = read_bplist_count(data, top_off, marker)?;
    let keys_bytes = pair_count
        .checked_mul(ref_size)
        .ok_or_else(|| "bplist00 dict size overflow".to_owned())?;
    let vals_off = body_off
        .checked_add(keys_bytes)
        .ok_or_else(|| "bplist00 dict offset overflow".to_owned())?;
    let dict_end = vals_off
        .checked_add(keys_bytes)
        .ok_or_else(|| "bplist00 dict end overflow".to_owned())?;
    if dict_end > offset_table_off {
        return Err("bplist00 dict extends past object region".to_owned());
    }

    for i in 0..pair_count {
        let key_ref =
            read_be_uint(&data[body_off + i * ref_size..body_off + (i + 1) * ref_size]) as usize;
        let key_off = obj_offset(key_ref)?;
        if let Some(key_str) = read_bplist_string(data, key_off, offset_table_off)?
            && key_str == wanted_key
        {
            let val_ref =
                read_be_uint(&data[vals_off + i * ref_size..vals_off + (i + 1) * ref_size])
                    as usize;
            let val_off = obj_offset(val_ref)?;
            return read_bplist_string(data, val_off, offset_table_off);
        }
    }
    Ok(None)
}

fn read_be_u64(slice: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    buf.copy_from_slice(slice);
    u64::from_be_bytes(buf)
}

fn read_be_uint(slice: &[u8]) -> u64 {
    let mut val = 0u64;
    for &b in slice {
        val = (val << 8) | u64::from(b);
    }
    val
}

fn read_bplist_count(data: &[u8], off: usize, marker: u8) -> Result<(usize, usize), String> {
    let low = (marker & 0x0f) as usize;
    if low < 0x0f {
        return Ok((low, off + 1));
    }
    let int_marker = *data
        .get(off + 1)
        .ok_or_else(|| "truncated bplist00 length int".to_owned())?;
    if (int_marker & 0xf0) != 0x10 {
        return Err("invalid bplist00 length marker".to_owned());
    }
    let exp = (int_marker & 0x0f) as u32;
    if exp > 3 {
        return Err("oversized bplist00 length int".to_owned());
    }
    let width = 1usize << exp;
    let start = off + 2;
    let end = start + width;
    if end > data.len() {
        return Err("truncated bplist00 length bytes".to_owned());
    }
    let count = usize::try_from(read_be_uint(&data[start..end]))
        .map_err(|_| "bplist00 count overflow".to_owned())?;
    Ok((count, end))
}

fn read_bplist_string(data: &[u8], off: usize, limit: usize) -> Result<Option<String>, String> {
    let marker = *data
        .get(off)
        .ok_or_else(|| "bplist00 string marker out of bounds".to_owned())?;
    let kind = marker & 0xf0;
    if kind == 0x50 {
        let (len, start) = read_bplist_count(data, off, marker)?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| "bplist00 ascii string overflow".to_owned())?;
        if end > limit {
            return Err("bplist00 ascii string out of bounds".to_owned());
        }
        let s = std::str::from_utf8(&data[start..end])
            .map_err(|_| "bplist00 ascii string invalid UTF-8".to_owned())?;
        return Ok(Some(s.to_owned()));
    }
    if kind == 0x60 {
        let (chars, start) = read_bplist_count(data, off, marker)?;
        let byte_len = chars
            .checked_mul(2)
            .ok_or_else(|| "bplist00 utf16 string overflow".to_owned())?;
        let end = start
            .checked_add(byte_len)
            .ok_or_else(|| "bplist00 utf16 string overflow".to_owned())?;
        if end > limit {
            return Err("bplist00 utf16 string out of bounds".to_owned());
        }
        let units: Vec<u16> = data[start..end]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        let s =
            String::from_utf16(&units).map_err(|_| "bplist00 utf16 string invalid".to_owned())?;
        return Ok(Some(s));
    }
    Ok(None)
}

const MAX_DTD_BRACKET_DEPTH: usize = 64;

fn skip_xml_comment(xml: &str, start: usize) -> Option<usize> {
    let end = xml[start + 4..].find("-->")?;
    Some(start + 4 + end + 3)
}

fn skip_xml_cdata(xml: &str, start: usize) -> Option<usize> {
    let end = xml[start + 9..].find("]]>")?;
    Some(start + 9 + end + 3)
}

fn skip_xml_pi(xml: &str, start: usize) -> Option<usize> {
    let end = xml[start + 2..].find("?>")?;
    Some(start + 2 + end + 2)
}

fn skip_xml_decl(xml: &str, start: usize) -> Option<usize> {
    let bytes = xml.as_bytes();
    let mut i = start + 2;
    let mut quote: Option<u8> = None;
    let mut bracket_depth = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if bracket_depth > 0 && b == b'<' {
            if bytes[i..].starts_with(b"<!--") {
                i = skip_xml_comment(xml, i)?;
                continue;
            }
            if bytes[i..].starts_with(b"<?") {
                i = skip_xml_pi(xml, i)?;
                continue;
            }
        }
        if b == b'[' {
            bracket_depth += 1;
            if bracket_depth > MAX_DTD_BRACKET_DEPTH {
                return None;
            }
        } else if b == b']' {
            bracket_depth = bracket_depth.checked_sub(1)?;
        } else if b == b'>' && bracket_depth == 0 {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

fn find_xml_tag_end(xml: &str, start: usize) -> Option<usize> {
    let bytes = xml.as_bytes();
    let mut i = start + 1;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'<' {
            return None;
        } else if b == b'>' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn match_xml_closing_tag(xml: &str, start: usize, tag_name: &str) -> Option<usize> {
    let rest = xml[start..].strip_prefix("</")?;
    let after_name = rest.strip_prefix(tag_name)?;
    let trimmed = after_name.trim_start_matches([' ', '\t', '\r', '\n']);
    if !trimmed.starts_with('>') {
        return None;
    }
    let consumed = 2 + tag_name.len() + (after_name.len() - trimmed.len()) + 1;
    Some(start + consumed)
}

fn read_xml_leaf_text(xml: &str, start: usize, closing_tag: &str) -> Option<(String, usize)> {
    let mut i = start;
    let mut out = String::new();
    loop {
        let rel_lt = xml[i..].find('<')?;
        let lt = i + rel_lt;
        let chunk = &xml[i..lt];
        if chunk.contains('&') {
            out.push_str(&unescape_xml(chunk));
        } else {
            out.push_str(chunk);
        }
        if xml[lt..].starts_with("<!--") {
            i = skip_xml_comment(xml, lt)?;
            continue;
        }
        if xml[lt..].starts_with("<?") {
            i = skip_xml_pi(xml, lt)?;
            continue;
        }
        if let Some(after_cdata) = xml[lt..].strip_prefix("<![CDATA[") {
            let end = after_cdata.find("]]>")?;
            out.push_str(&after_cdata[..end]);
            i = lt + 9 + end + 3;
            continue;
        }
        if let Some(after) = match_xml_closing_tag(xml, lt, closing_tag) {
            return Some((out, after));
        }
        return None;
    }
}

/// Minimal top-level `<dict>` string reader for Apple XML property lists.
fn extract_xml_plist_string(xml: &str, wanted_key: &str) -> Option<String> {
    let bytes = xml.as_bytes();
    let mut i = 0usize;
    let mut dict_depth = 0usize;
    let mut container_depth = 0usize;
    let mut matched_key = false;

    while i < bytes.len() {
        let Some(rel_lt) = xml[i..].find('<') else {
            break;
        };
        i += rel_lt;
        if xml[i..].starts_with("<!--") {
            i = skip_xml_comment(xml, i)?;
            continue;
        }
        if xml[i..].starts_with("<![CDATA[") {
            i = skip_xml_cdata(xml, i)?;
            continue;
        }
        if xml[i..].starts_with("<?") {
            i = skip_xml_pi(xml, i)?;
            continue;
        }
        if xml[i..].starts_with("<!") {
            i = skip_xml_decl(xml, i)?;
            continue;
        }
        let close_gt = find_xml_tag_end(xml, i)?;
        let tag_raw = xml[i + 1..close_gt].trim();
        let after_tag = close_gt + 1;
        let self_closing = tag_raw.ends_with('/');
        let closing = tag_raw.starts_with('/');
        if closing && self_closing {
            return None;
        }
        let tag_name = tag_raw
            .trim_start_matches('/')
            .trim_end_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");

        if closing {
            match tag_name {
                "dict" => {
                    dict_depth = dict_depth.saturating_sub(1);
                    container_depth = container_depth.saturating_sub(1);
                    if container_depth == 0 {
                        matched_key = false;
                    }
                }
                "array" => container_depth = container_depth.saturating_sub(1),
                _ => {}
            }
            i = after_tag;
            continue;
        }

        if !self_closing && (tag_name == "dict" || tag_name == "array") {
            if container_depth == 1 && matched_key {
                matched_key = false;
            }
            if tag_name == "dict" {
                dict_depth += 1;
            }
            container_depth += 1;
            i = after_tag;
            continue;
        }

        if dict_depth == 1 && container_depth == 1 {
            if tag_name == "key" {
                if self_closing {
                    matched_key = false;
                    i = after_tag;
                    continue;
                }
                let (key_text, end) = read_xml_leaf_text(xml, after_tag, "key")?;
                matched_key = key_text.trim() == wanted_key;
                i = end;
                continue;
            }
            if matched_key {
                matched_key = false;
                if tag_name == "string" {
                    if self_closing {
                        return Some(String::new());
                    }
                    let (val, _) = read_xml_leaf_text(xml, after_tag, "string")?;
                    return Some(val.trim().to_owned());
                }
            }
            if !self_closing
                && matches!(tag_name, "string" | "data" | "date" | "integer" | "real")
            {
                let (_, end) = read_xml_leaf_text(xml, after_tag, tag_name)?;
                i = end;
                continue;
            }
        }
        i = after_tag;
    }
    None
}

fn unescape_xml(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp + 1..];
        let Some(semi) = tail.find(';') else {
            out.push_str(&rest[amp..]);
            return out;
        };
        let entity = &tail[..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                if let Some(ch) = u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
                {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            _ if entity.starts_with('#') => {
                if let Some(ch) = entity[1..].parse::<u32>().ok().and_then(char::from_u32) {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            _ => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &tail[semi + 1..];
    }
    out.push_str(rest);
    out
}
