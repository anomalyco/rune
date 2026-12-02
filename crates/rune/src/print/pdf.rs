//! Pure-Rust, zero-external-dependency multi-page PDF 1.4 encoder for raster RGBA8 pages.
//!
//! Each page is composited onto opaque white paper, encoded as 8-bit `/DeviceRGB` (using PDF 1.4
//! `/RunLengthDecode` when it shrinks the stream, or raw RGB otherwise), and placed aspect-ratio
//! preserved and centered inside the printable area defined by [`PrintOptions`].

use std::fmt::Write as _;

use super::{PrintError, PrintOptions, PrintPage};

/// Minimum valid PDF header prefix.
const PDF_HEADER: &[u8] = b"%PDF-";

/// Validates that `bytes` looks like a PDF document (`%PDF-` prefix and non-trivial length).
pub(crate) fn validate_pdf(bytes: &[u8]) -> Result<(), PrintError> {
    if bytes.is_empty() {
        return Err(PrintError::Invalid("PDF document is empty".into()));
    }
    if bytes.len() < 8 || !bytes.starts_with(PDF_HEADER) {
        return Err(PrintError::Invalid("PDF document must start with %PDF-".into()));
    }
    Ok(())
}

/// Encodes `pages` into a valid multi-page PDF 1.4 byte vector.
pub(crate) fn encode_pages(
    pages: &[PrintPage],
    options: &PrintOptions,
) -> Result<Vec<u8>, PrintError> {
    if pages.is_empty() {
        return Err(PrintError::Invalid("cannot encode PDF with zero pages".into()));
    }

    let (page_w, page_h) = options.effective_page_points();
    let (bounds_x, bounds_y, bounds_w, bounds_h) = options.printable_rect_points();
    let page_count = pages.len();

    // Object numbering (1-based):
    //   1: Catalog
    //   2: Pages
    //   3: Info
    //   For page i in 0..page_count:
    //     4 + i * 3: Page
    //     5 + i * 3: Contents stream
    //     6 + i * 3: Image XObject stream
    let total_objects = 3 + page_count * 3;
    let mut offsets: Vec<usize> = vec![0; total_objects + 1];

    let mut out = Vec::with_capacity(4096);
    // Binary comment right after header per PDF 1.4 §3.4.1.
    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    // 1: Catalog
    offsets[1] = out.len();
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    // 2: Pages
    offsets[2] = out.len();
    let mut kids = String::new();
    for i in 0..page_count {
        let page_obj = 4 + i * 3;
        if i > 0 {
            kids.push(' ');
        }
        let _ = write!(kids, "{page_obj} 0 R");
    }
    let pages_dict =
        format!("2 0 obj\n<< /Type /Pages /Kids [{kids}] /Count {page_count} >>\nendobj\n");
    out.extend_from_slice(pages_dict.as_bytes());

    // 3: Info dictionary
    offsets[3] = out.len();
    let encoded_title = encode_pdf_text_string(options.job_name_str());
    let info_dict = format!("3 0 obj\n<< /Title {encoded_title} /Producer (Rune) >>\nendobj\n");
    out.extend_from_slice(info_dict.as_bytes());

    // Per-page objects
    let w_str = fmt_pt(page_w);
    let h_str = fmt_pt(page_h);

    for (i, page) in pages.iter().enumerate() {
        let page_id = 4 + i * 3;
        let content_id = 5 + i * 3;
        let image_id = 6 + i * 3;

        // Page dictionary
        offsets[page_id] = out.len();
        let page_dict = format!(
            "{page_id} 0 obj\n\
             << /Type /Page /Parent 2 0 R /MediaBox [0 0 {w_str} {h_str}] \
             /Resources << /XObject << /Im0 {image_id} 0 R >> >> \
             /Contents {content_id} 0 R >>\n\
             endobj\n"
        );
        out.extend_from_slice(page_dict.as_bytes());

        // Content stream: aspect-preserving centered fit inside printable rect.
        let (draw_x, draw_y, draw_w, draw_h) = fit_rect_in_bounds(
            page.width() as f32,
            page.height() as f32,
            bounds_x,
            bounds_y,
            bounds_w,
            bounds_h,
        );
        let content = format!(
            "q\n{} 0 0 {} {} {} cm\n/Im0 Do\nQ\n",
            fmt_pt(draw_w),
            fmt_pt(draw_h),
            fmt_pt(draw_x),
            fmt_pt(draw_y),
        );
        offsets[content_id] = out.len();
        let content_obj = format!(
            "{content_id} 0 obj\n<< /Length {} >>\nstream\n{content}endstream\nendobj\n",
            content.len()
        );
        out.extend_from_slice(content_obj.as_bytes());

        // Image XObject stream
        let rgb = rgba_to_rgb_on_white(page.rgba());
        let rle = rle_encode(&rgb);
        let (use_rle, stream_bytes) = if rle.len() < rgb.len() {
            (true, rle.as_slice())
        } else {
            (false, rgb.as_slice())
        };
        let filter = if use_rle { " /Filter /RunLengthDecode" } else { "" };

        offsets[image_id] = out.len();
        let img_header = format!(
            "{image_id} 0 obj\n\
             << /Type /XObject /Subtype /Image /Width {} /Height {} \
             /ColorSpace /DeviceRGB /BitsPerComponent 8{filter} /Length {} >>\n\
             stream\n",
            page.width(),
            page.height(),
            stream_bytes.len(),
        );
        out.extend_from_slice(img_header.as_bytes());
        out.extend_from_slice(stream_bytes);
        out.extend_from_slice(b"\nendstream\nendobj\n");
    }

    // Cross-reference table (PDF 1.4 §3.4.3: each entry is exactly 20 bytes).
    let xref_offset = out.len();
    let xref_header = format!("xref\n0 {}\n0000000000 65535 f\r\n", total_objects + 1);
    out.extend_from_slice(xref_header.as_bytes());
    for &offset in &offsets[1..] {
        let entry = format!("{offset:010} 00000 n\r\n");
        out.extend_from_slice(entry.as_bytes());
    }

    // Trailer
    let trailer = format!(
        "trailer\n<< /Size {} /Root 1 0 R /Info 3 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
        total_objects + 1
    );
    out.extend_from_slice(trailer.as_bytes());

    Ok(out)
}

/// Computes an aspect-preserving centered placement `(x, y, w, h)` for a source rectangle
/// `(src_w, src_h)` inside `(bounds_x, bounds_y, bounds_w, bounds_h)`.
pub(crate) fn fit_rect_in_bounds(
    src_w: f32,
    src_h: f32,
    bounds_x: f32,
    bounds_y: f32,
    bounds_w: f32,
    bounds_h: f32,
) -> (f32, f32, f32, f32) {
    let sw = src_w.max(1.0);
    let sh = src_h.max(1.0);
    let bw = bounds_w.max(1.0);
    let bh = bounds_h.max(1.0);
    let scale = (bw / sw).min(bh / sh);
    let draw_w = sw * scale;
    let draw_h = sh * scale;
    let draw_x = bounds_x + (bw - draw_w) * 0.5;
    let draw_y = bounds_y + (bh - draw_h) * 0.5;
    (draw_x, draw_y, draw_w, draw_h)
}

/// Composites straight-alpha RGBA8 pixels onto opaque white `(255, 255, 255)` paper and emits
/// tightly packed RGB24 bytes.
pub(crate) fn rgba_to_rgb_on_white(rgba: &[u8]) -> Vec<u8> {
    let pixel_count = rgba.len() / 4;
    let mut rgb = Vec::with_capacity(pixel_count * 3);
    for px in rgba.chunks_exact(4) {
        let a = px[3];
        if a == 255 {
            rgb.push(px[0]);
            rgb.push(px[1]);
            rgb.push(px[2]);
        } else if a == 0 {
            rgb.extend_from_slice(&[255, 255, 255]);
        } else {
            let alpha = u16::from(a);
            let inv = 255 - alpha;
            let r = ((u16::from(px[0]) * alpha + 255 * inv + 127) / 255) as u8;
            let g = ((u16::from(px[1]) * alpha + 255 * inv + 127) / 255) as u8;
            let b = ((u16::from(px[2]) * alpha + 255 * inv + 127) / 255) as u8;
            rgb.push(r);
            rgb.push(g);
            rgb.push(b);
        }
    }
    rgb
}

/// Encodes `input` using the PDF 1.4 `/RunLengthDecode` (PackBits) filter (PDF 1.4 §3.3.4),
/// terminated by the `128` EOD byte.
///
/// - Length byte `0..=127`: copy the following `length + 1` literal bytes.
/// - Length byte `129..=255`: repeat the single following byte `257 - length` times (2..=128).
/// - Length byte `128`: end of data.
pub(crate) fn rle_encode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() / 2 + 16);
    let mut i = 0;
    let len = input.len();

    while i < len {
        // Count consecutive identical bytes starting at i (capped at 128).
        let byte = input[i];
        let mut run = 1usize;
        while i + run < len && run < 128 && input[i + run] == byte {
            run += 1;
        }

        if run >= 3 {
            out.push((257 - run) as u8);
            out.push(byte);
            i += run;
            continue;
        }

        // Accumulate a literal run (up to 128 bytes), stopping before a >= 3 repeat run.
        let lit_start = i;
        i += run;
        while i < len && (i - lit_start) < 128 {
            if i + 2 < len && input[i] == input[i + 1] && input[i] == input[i + 2] {
                break;
            }
            i += 1;
        }
        let lit_len = i - lit_start;
        out.push((lit_len - 1) as u8);
        out.extend_from_slice(&input[lit_start..i]);
    }

    out.push(128); // EOD marker
    out
}

/// Decodes a PDF 1.4 `/RunLengthDecode` stream back to raw bytes (used by tests to verify
/// lossless round-tripping).
#[cfg(test)]
pub(crate) fn rle_decode(input: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < input.len() {
        let control = input[i];
        i += 1;
        if control == 128 {
            return Ok(out);
        }
        if control < 128 {
            let count = usize::from(control) + 1;
            if i + count > input.len() {
                return Err("truncated literal run".into());
            }
            out.extend_from_slice(&input[i..i + count]);
            i += count;
        } else {
            let count = 257 - usize::from(control);
            if i >= input.len() {
                return Err("truncated repeat run".into());
            }
            let byte = input[i];
            i += 1;
            out.resize(out.len() + count, byte);
        }
    }
    Err("missing EOD marker (128)".into())
}

/// Encodes a PDF text string for `/Title`: printable ASCII uses an escaped literal `(...)`;
/// strings with non-ASCII characters use a UTF-16BE hex string with BOM `<FEFF...>` per PDF 1.4
/// §3.8.1.
pub(crate) fn encode_pdf_text_string(text: &str) -> String {
    if text.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        let mut s = String::with_capacity(text.len() + 2);
        s.push('(');
        for ch in text.chars() {
            match ch {
                '\\' => s.push_str("\\\\"),
                '(' => s.push_str("\\("),
                ')' => s.push_str("\\)"),
                _ => s.push(ch),
            }
        }
        s.push(')');
        s
    } else {
        let mut s = String::with_capacity(text.len() * 4 + 6);
        s.push_str("<FEFF");
        for unit in text.encode_utf16() {
            let _ = write!(s, "{unit:04X}");
        }
        s.push('>');
        s
    }
}

/// Formats a PostScript point coordinate cleanly (stripping redundant trailing zeros).
fn fmt_pt(v: f32) -> String {
    let rounded = (v * 100.0).round() / 100.0;
    if (rounded - rounded.round()).abs() < 1e-4 {
        format!("{}", rounded.round() as i64)
    } else {
        let s = format!("{rounded:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}
