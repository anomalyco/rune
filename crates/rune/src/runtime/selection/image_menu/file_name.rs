use super::SaveSource;

const KNOWN_IMAGE_EXTS: [&str; 12] = [
    "avif", "bmp", "gif", "icns", "ico", "jpeg", "jpg", "jxl", "png", "svg", "svgz", "webp",
];

const MAX_KNOWN_IMAGE_EXT_LEN: usize = 4;

const _: () = {
    let mut i = 0;
    while i < KNOWN_IMAGE_EXTS.len() {
        assert!(KNOWN_IMAGE_EXTS[i].len() <= MAX_KNOWN_IMAGE_EXT_LEN);
        if i > 0 {
            let a = KNOWN_IMAGE_EXTS[i - 1].as_bytes();
            let b = KNOWN_IMAGE_EXTS[i].as_bytes();
            let len = if a.len() < b.len() { a.len() } else { b.len() };
            let mut j = 0;
            let mut ordered = a.len() < b.len();
            while j < len {
                if a[j] != b[j] {
                    ordered = a[j] < b[j];
                    break;
                }
                j += 1;
            }
            assert!(ordered);
        }
        i += 1;
    }
};

/// ASCII bytes permitted in a sanitized filename (non-ASCII bytes `>= 0x80` are `false` so the
/// fast byte loop falls through to Unicode `char::is_control` handling).
const FILENAME_SAFE_ASCII: [bool; 256] = {
    let mut lut = [false; 256];
    let mut i = 0x20usize;
    while i < 0x7f {
        let b = i as u8;
        lut[i] = !matches!(
            b,
            b'/' | b'\\' | b':' | b'*' | b'?' | b'"' | b'<' | b'>' | b'|'
        );
        i += 1;
    }
    lut
};

/// Sanitizes a single filename component: drops directory prefixes, strips path separators,
/// control characters and `..`, and trims spaces/dots.
pub(crate) fn sanitize_file_name(raw: &str) -> Option<String> {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    if base.bytes().all(|b| FILENAME_SAFE_ASCII[b as usize]) {
        let trimmed = base.trim_matches(|c: char| c.is_whitespace() || c == '.');
        if trimmed.is_empty() || trimmed.contains("..") {
            return None;
        }
        return Some(trimmed.to_owned());
    }
    let mut cleaned = String::with_capacity(base.len());
    for c in base.chars() {
        let ok = if c.is_ascii() {
            FILENAME_SAFE_ASCII[c as usize]
        } else {
            !c.is_control()
        };
        if ok {
            cleaned.push(c);
        }
    }
    let trimmed = cleaned.trim_matches(|c: char| c.is_whitespace() || c == '.');
    if trimmed.is_empty() || trimmed.contains("..") {
        return None;
    }
    if trimmed.len() == cleaned.len() {
        Some(cleaned)
    } else {
        Some(trimmed.to_owned())
    }
}

fn known_ext_of(name: &str) -> Option<&'static str> {
    let (_, ext) = name.rsplit_once('.')?;
    let bytes = ext.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_KNOWN_IMAGE_EXT_LEN || !ext.is_ascii() {
        return None;
    }
    let mut buf = [0u8; MAX_KNOWN_IMAGE_EXT_LEN];
    for (dst, &b) in buf.iter_mut().zip(bytes) {
        *dst = b.to_ascii_lowercase();
    }
    let lower = std::str::from_utf8(&buf[..bytes.len()]).ok()?;
    KNOWN_IMAGE_EXTS
        .binary_search(&lower)
        .ok()
        .map(|i| KNOWN_IMAGE_EXTS[i])
}

/// Infers an image extension from magic bytes (falling back to `"png"`).
pub(crate) fn infer_image_ext(bytes: &[u8]) -> &'static str {
    if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        return "png";
    }
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return "jpg";
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "webp";
    }
    if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        return "gif";
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let head = &bytes[8..bytes.len().min(32)];
        if head.windows(4).any(|w| w == b"avif" || w == b"avis") {
            return "avif";
        }
    }
    if bytes.starts_with(&[0xFF, 0x0A])
        || bytes.starts_with(&[0x00, 0x00, 0x00, 0x0C, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A])
    {
        return "jxl";
    }
    if bytes.len() >= 2 && bytes[0] == 0x1F && bytes[1] == 0x8B {
        return "svgz";
    }
    if bytes.len() >= 2 && &bytes[..2] == b"BM" {
        return "bmp";
    }
    if bytes.len() >= 4 && bytes[..4] == [0x00, 0x00, 0x01, 0x00] {
        return "ico";
    }
    if bytes.len() >= 4 && &bytes[..4] == b"icns" {
        return "icns";
    }
    let cap = bytes.len().min(1024);
    let prefix = &bytes[..cap];
    let text = match std::str::from_utf8(prefix) {
        Ok(text) => Some(text),
        Err(e) if bytes.len() > cap && e.error_len().is_none() => {
            std::str::from_utf8(&prefix[..e.valid_up_to()]).ok()
        }
        Err(_) => None,
    };
    if let Some(text) = text {
        let trimmed = text.trim_start_matches('\u{feff}').trim_start().as_bytes();
        if trimmed.get(..4).is_some_and(|head| head.eq_ignore_ascii_case(b"<svg")) {
            return "svg";
        }
        if trimmed.get(..5).is_some_and(|head| head.eq_ignore_ascii_case(b"<?xml"))
            && trimmed.windows(4).any(|w| w.eq_ignore_ascii_case(b"<svg"))
        {
            return "svg";
        }
    }
    "png"
}

/// Suggested filename and extension for **Save Image As…**:
/// sanitized `file_name` -> `save_path.file_name()` -> sanitized last URL segment with a known
/// image extension -> `"image.<ext>"` inferred from magic bytes.
pub(crate) fn suggested_file_name(
    file_name: Option<&str>,
    save: Option<&SaveSource>,
    address: Option<&str>,
) -> (String, &'static str) {
    let magic_ext = match save {
        Some(SaveSource::Bytes(b)) => Some(infer_image_ext(b)),
        _ => None,
    };
    let path_name = match save {
        Some(SaveSource::Path(p)) => p.file_name().and_then(|n| n.to_str()).and_then(sanitize_file_name),
        _ => None,
    };
    let url_name = address.and_then(|url| {
        let without_q = url.split(['?', '#']).next()?;
        let seg = without_q.rsplit('/').next()?;
        let clean = sanitize_file_name(seg)?;
        known_ext_of(&clean).map(|_| clean)
    });
    if let Some(name) = file_name.and_then(sanitize_file_name) {
        let ext = known_ext_of(&name)
            .or_else(|| path_name.as_deref().and_then(known_ext_of))
            .or_else(|| url_name.as_deref().and_then(known_ext_of))
            .or(magic_ext)
            .unwrap_or("png");
        return (name, ext);
    }
    if let Some(name) = path_name {
        let ext = known_ext_of(&name)
            .or_else(|| url_name.as_deref().and_then(known_ext_of))
            .or(magic_ext)
            .unwrap_or("png");
        return (name, ext);
    }
    if let Some(name) = url_name {
        let ext = known_ext_of(&name).unwrap_or("png");
        return (name, ext);
    }
    let ext = magic_ext.unwrap_or("png");
    (format!("image.{ext}"), ext)
}

pub(crate) fn save_filter(ext: &'static str) -> (&'static str, &'static [&'static str]) {
    match ext {
        "png" => ("PNG Image", &["png"]),
        "jpg" | "jpeg" => ("JPEG Image", &["jpg", "jpeg"]),
        "webp" => ("WebP Image", &["webp"]),
        "gif" => ("GIF Image", &["gif"]),
        "avif" => ("AVIF Image", &["avif"]),
        "jxl" => ("JPEG XL Image", &["jxl"]),
        "svg" => ("SVG Image", &["svg"]),
        "svgz" => ("Compressed SVG Image", &["svgz"]),
        "bmp" => ("BMP Image", &["bmp"]),
        "ico" => ("Icon", &["ico"]),
        "icns" => ("Apple Icon", &["icns"]),
        _ => ("Image", &["png"]),
    }
}

#[cfg(test)]
#[path = "file_name_tests.rs"]
mod tests;
