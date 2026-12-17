//! Windows multi-MIME clipboard helpers (pure format mapping + UTF-16/`CF_HDROP` codecs) and
//! Win32 atomic multi-format write, format enumeration, and typed reads.

use std::path::PathBuf;

use super::html;
use super::mime;
use super::offer::{MIME_HTML, MIME_PNG, MIME_RTF, MIME_TEXT_PLAIN, MIME_URI_LIST};
use super::uri_list;

/// Registered Windows clipboard format name for `text/html` (`CF_HTML`).
pub(crate) const WIN_FORMAT_HTML: &str = "HTML Format";
/// Registered Windows clipboard format name for `text/rtf` and `application/rtf`.
pub(crate) const WIN_FORMAT_RTF: &str = "Rich Text Format";
/// Registered Windows clipboard format name for `image/png`.
pub(crate) const WIN_FORMAT_PNG: &str = "PNG";
/// Registered Windows clipboard format name for Unicode URLs (`CFSTR_INETURLW`).
pub(crate) const WIN_FORMAT_URL_W: &str = "UniformResourceLocatorW";
/// Registered Windows clipboard format name for ANSI/ASCII URLs (`CFSTR_INETURLA`).
pub(crate) const WIN_FORMAT_URL_A: &str = "UniformResourceLocator";

/// Standard Windows clipboard format IDs (`WinUser.h`).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) const CF_DIB: u32 = 8;
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) const CF_UNICODETEXT: u32 = 13;
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) const CF_HDROP: u32 = 15;
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) const CF_DIBV5: u32 = 17;

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
const BI_ALPHABITFIELDS: u32 = 6;
const PROFILE_LINKED: u32 = 0x4C49_4E4B;
const PROFILE_EMBEDDED: u32 = 0x4D42_4544;
const MASK_R_BGRA: u32 = 0x00FF_0000;
const MASK_G_BGRA: u32 = 0x0000_FF00;
const MASK_B_BGRA: u32 = 0x0000_00FF;
const MASK_A_BGRA: u32 = 0xFF00_0000;

/// Mapping of a MIME type onto its canonical Windows clipboard format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WinFormatKind<'a> {
    UnicodeText,
    HtmlFormat,
    Rtf,
    Png,
    HDrop,
    Registered(&'a str),
}

/// Maps a MIME type to its Windows clipboard format representation, ignoring ASCII case and
/// RFC 2045 `; ...` parameters (for example `text/html; charset=utf-8` -> [`WinFormatKind::HtmlFormat`]).
///
/// A `text/plain` type advertising a non-UTF-8 charset (such as `text/plain; charset=iso-8859-1`)
/// stays [`WinFormatKind::Registered`] so non-UTF-8 bytes are not misinterpreted as UTF-8.
pub(crate) fn mime_to_win_format(mime: &str) -> WinFormatKind<'_> {
    let base = mime::media_type(mime);
    let utf8_or_unspecified =
        mime::charset(mime).is_none_or(|cs| cs.eq_ignore_ascii_case("utf-8"));
    if base.eq_ignore_ascii_case(MIME_TEXT_PLAIN) && utf8_or_unspecified {
        WinFormatKind::UnicodeText
    } else if base.eq_ignore_ascii_case(MIME_HTML) {
        WinFormatKind::HtmlFormat
    } else if base.eq_ignore_ascii_case(MIME_RTF) || base.eq_ignore_ascii_case("application/rtf") {
        WinFormatKind::Rtf
    } else if base.eq_ignore_ascii_case(MIME_PNG) {
        WinFormatKind::Png
    } else if base.eq_ignore_ascii_case(MIME_URI_LIST) {
        WinFormatKind::HDrop
    } else {
        WinFormatKind::Registered(mime)
    }
}

/// Maps a registered Windows clipboard format name back to its canonical MIME type (passing
/// custom MIME names registered verbatim through unchanged).
pub(crate) fn win_format_name_to_mime(name: &str) -> String {
    if name == WIN_FORMAT_HTML {
        MIME_HTML.to_owned()
    } else if name == WIN_FORMAT_RTF {
        MIME_RTF.to_owned()
    } else if name == WIN_FORMAT_PNG {
        MIME_PNG.to_owned()
    } else if name == WIN_FORMAT_URL_W || name == WIN_FORMAT_URL_A {
        MIME_URI_LIST.to_owned()
    } else {
        name.to_owned()
    }
}

/// Encodes a non-file URL as NUL-terminated UTF-16LE bytes for Windows
/// `UniformResourceLocatorW` (`CFSTR_INETURLW`).
pub(crate) fn encode_url_w(url: &str) -> Option<Vec<u8>> {
    let clean = uri_list::sanitize_url(url)?;
    Some(encode_utf16_nul(clean))
}

/// Encodes a pure-ASCII non-file URL as NUL-terminated ASCII bytes for Windows
/// `UniformResourceLocator` (`CFSTR_INETURLA`). Returns `None` for non-ASCII URLs so ANSI
/// consumers do not misdecode raw UTF-8 bytes under the active Windows code page.
pub(crate) fn encode_url_a(url: &str) -> Option<Vec<u8>> {
    let clean = uri_list::sanitize_url(url)?;
    if !clean.is_ascii() {
        return None;
    }
    let mut out = Vec::with_capacity(clean.len() + 1);
    out.extend_from_slice(clean.as_bytes());
    out.push(0);
    Some(out)
}

/// Decodes a Windows `UniformResourceLocatorW` (NUL-terminated UTF-16LE) payload into a
/// validated non-file URL.
pub(crate) fn decode_url_w(raw: &[u8]) -> Option<String> {
    let text = decode_utf16_nul(raw)?;
    uri_list::sanitize_url(&text).map(str::to_owned)
}

/// Decodes a Windows `UniformResourceLocator` (NUL-terminated ASCII/UTF-8) payload into a
/// validated non-file URL.
pub(crate) fn decode_url_a(raw: &[u8]) -> Option<String> {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let text = std::str::from_utf8(&raw[..end]).ok()?;
    uri_list::sanitize_url(text).map(str::to_owned)
}

/// Encodes UTF-8 HTML bytes as a NUL-terminated Windows `CF_HTML` (`HTML Format`) buffer,
/// avoiding double-wrapping when the payload already begins with a `CF_HTML` header.
pub(crate) fn encode_cf_html(bytes: &[u8]) -> Option<Vec<u8>> {
    let html_str = std::str::from_utf8(bytes).ok()?;
    let trimmed = html_str.trim_end_matches('\0');
    let mut cf = html::pack_cf_html(trimmed).into_bytes();
    cf.push(0);
    Some(cf)
}

/// Target Windows clipboard format identifier for an encoded drag-out MIME payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WinClipboardTarget<'a> {
    /// Standard Win32 `CF_UNICODETEXT` (`13`).
    UnicodeText,
    /// Registered `"HTML Format"` (`CF_HTML`).
    HtmlFormat,
    /// Registered `"Rich Text Format"`.
    Rtf,
    /// Registered `"PNG"`.
    Png,
    /// Registered `"UniformResourceLocatorW"` (UTF-16LE NUL-terminated URL).
    UrlW,
    /// Registered `"UniformResourceLocator"` (ANSI/ASCII NUL-terminated URL).
    UrlA,
    /// Custom clipboard format registered verbatim via `RegisterClipboardFormatW`.
    Custom(&'a str),
}

impl WinClipboardTarget<'_> {
    /// Registered Windows clipboard format name for this target, or `None` for standard
    /// predefined numeric formats (`CF_UNICODETEXT`).
    #[cfg(test)]
    pub(crate) fn registered_name(&self) -> Option<&str> {
        match *self {
            Self::UnicodeText => None,
            Self::HtmlFormat => Some(WIN_FORMAT_HTML),
            Self::Rtf => Some(WIN_FORMAT_RTF),
            Self::Png => Some(WIN_FORMAT_PNG),
            Self::UrlW => Some(WIN_FORMAT_URL_W),
            Self::UrlA => Some(WIN_FORMAT_URL_A),
            Self::Custom(name) => Some(name),
        }
    }
}

/// Encoded Windows clipboard format entry produced for a drag-out `(mime, bytes)` pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EncodedWinFormat<'a> {
    pub(crate) target: WinClipboardTarget<'a>,
    pub(crate) bytes: Vec<u8>,
}

/// Encodes a non-file URL into Windows OLE / clipboard URL formats:
/// `UniformResourceLocatorW` (UTF-16LE NUL-terminated) and, when ASCII,
/// `UniformResourceLocator` (ANSI/ASCII NUL-terminated).
pub(crate) fn encode_drag_url(url: &str) -> Vec<EncodedWinFormat<'static>> {
    let mut out = Vec::with_capacity(2);
    if let Some(wide) = encode_url_w(url) {
        out.push(EncodedWinFormat {
            target: WinClipboardTarget::UrlW,
            bytes: wide,
        });
    }
    if let Some(ansi) = encode_url_a(url) {
        out.push(EncodedWinFormat {
            target: WinClipboardTarget::UrlA,
            bytes: ansi,
        });
    }
    out
}

/// Maps a drag-out `(mime, bytes)` entry onto its Windows clipboard format and wire payload,
/// sharing [`mime_to_win_format`], [`encode_cf_html`], and [`encode_utf16_nul`] with clipboard
/// copy.
///
/// - `"text/html"` (case-insensitive, stripping `; ...` params) -> `"HTML Format"` with `CF_HTML`
///   framing (avoiding double-wrapping if already prefixed with a `CF_HTML` header).
/// - `"text/rtf"` / `"application/rtf"` -> `"Rich Text Format"` with raw bytes.
/// - `"text/plain"` (UTF-8 or unspecified charset) -> `CF_UNICODETEXT` (UTF-16LE NUL-terminated),
///   skipped when plain text was already provided.
/// - `"image/png"` -> `"PNG"`, skipped when PNG data was already provided or bytes are empty.
/// - `"text/uri-list"` and non-standard MIME types -> registered verbatim under their MIME name.
pub(crate) fn encode_drag_mime<'a>(
    mime: &'a str,
    bytes: &[u8],
    has_text: bool,
    has_html: bool,
    has_rtf: bool,
    has_png: bool,
) -> Option<EncodedWinFormat<'a>> {
    match mime_to_win_format(mime) {
        WinFormatKind::UnicodeText => {
            if has_text {
                return None;
            }
            let text = std::str::from_utf8(bytes).ok()?;
            Some(EncodedWinFormat {
                target: WinClipboardTarget::UnicodeText,
                bytes: encode_utf16_nul(text),
            })
        }
        WinFormatKind::HtmlFormat => {
            if has_html {
                return None;
            }
            Some(EncodedWinFormat {
                target: WinClipboardTarget::HtmlFormat,
                bytes: encode_cf_html(bytes)?,
            })
        }
        WinFormatKind::Rtf => {
            if has_rtf || bytes.is_empty() {
                return None;
            }
            Some(EncodedWinFormat {
                target: WinClipboardTarget::Rtf,
                bytes: bytes.to_vec(),
            })
        }
        WinFormatKind::Png => {
            if has_png || bytes.is_empty() {
                return None;
            }
            Some(EncodedWinFormat {
                target: WinClipboardTarget::Png,
                bytes: bytes.to_vec(),
            })
        }
        WinFormatKind::HDrop | WinFormatKind::Registered(_) => Some(EncodedWinFormat {
            target: WinClipboardTarget::Custom(mime),
            bytes: bytes.to_vec(),
        }),
    }
}

/// Encodes a UTF-8 string as NUL-terminated UTF-16LE bytes for `CF_UNICODETEXT`.
pub(crate) fn encode_utf16_nul(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity((text.len() + 1) * 2);
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// Decodes NUL-terminated UTF-16LE bytes (`CF_UNICODETEXT`) into a UTF-8 string.
pub fn decode_utf16_nul(raw: &[u8]) -> Option<String> {
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&u| u != 0)
        .collect();
    Some(String::from_utf16_lossy(&units))
}

/// Packs absolute paths into a Win32 `CF_HDROP` (`DROPFILES` header + double-NUL UTF-16LE list).
pub(crate) fn pack_hdrop(paths: &[PathBuf]) -> Option<Vec<u8>> {
    const DROPFILES_HEADER: usize = 20;
    let estimated_body: usize = paths
        .iter()
        .filter_map(|p| p.to_str())
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .map(|s| (s.len() + 1) * 2)
        .sum();
    if estimated_body == 0 {
        return None;
    }
    let mut out = Vec::with_capacity(DROPFILES_HEADER + estimated_body + 2);
    out.extend_from_slice(&(DROPFILES_HEADER as u32).to_le_bytes()); // pFiles
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    out.extend_from_slice(&0u32.to_le_bytes()); // fNC
    out.extend_from_slice(&1u32.to_le_bytes()); // fWide = TRUE
    for path in paths {
        let Some(s) = path.to_str() else { continue };
        if s.is_empty() || s.contains('\0') {
            continue;
        }
        for unit in s.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    Some(out)
}

/// Unpacks a Win32 `CF_HDROP` buffer (`fWide != 0` UTF-16LE or ANSI) into [`PathBuf`]s.
#[cfg(test)]
pub(crate) fn unpack_hdrop(raw: &[u8]) -> Vec<PathBuf> {
    if raw.len() < 20 {
        return Vec::new();
    }
    let offset = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    let f_wide = u32::from_le_bytes([raw[16], raw[17], raw[18], raw[19]]) != 0;
    if offset >= raw.len() {
        return Vec::new();
    }
    let body = &raw[offset..];
    let mut out = Vec::new();
    if f_wide {
        let units: Vec<u16> = body.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).collect();
        for slice in units.split(|&u| u == 0) {
            if slice.is_empty() {
                break;
            }
            #[cfg(windows)]
            {
                use std::os::windows::ffi::OsStringExt;
                out.push(PathBuf::from(std::ffi::OsString::from_wide(slice)));
            }
            #[cfg(not(windows))]
            {
                out.push(PathBuf::from(String::from_utf16_lossy(slice)));
            }
        }
    } else {
        for slice in body.split(|&b| b == 0) {
            if slice.is_empty() {
                break;
            }
            out.push(PathBuf::from(String::from_utf8_lossy(slice).into_owned()));
        }
    }
    out
}

/// Packs straight-alpha sRGB RGBA8 into a bottom-up 32-bit `CF_DIBV5` (`BITMAPV5HEADER` + BGRA
/// pixels, `BI_BITFIELDS`, `LCS_sRGB`) so legacy Windows apps (Paint, Word) paste it cleanly
/// alongside the registered `"PNG"` format.
pub(crate) fn pack_dibv5(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    const HEADER: usize = 124;
    const LCS_SRGB: u32 = 0x7352_4742;
    const LCS_GM_IMAGES: u32 = 4;
    if width == 0 || height == 0 {
        return None;
    }
    let w_i32 = i32::try_from(width).ok()?;
    let h_i32 = i32::try_from(height).ok()?;
    let row_bytes = usize::try_from(width).ok()?.checked_mul(4)?;
    let pixel_bytes = row_bytes.checked_mul(usize::try_from(height).ok()?)?;
    if rgba.len() != pixel_bytes {
        return None;
    }
    let size_image = u32::try_from(pixel_bytes).ok()?;
    let total = HEADER.checked_add(pixel_bytes)?;
    let mut out = vec![0u8; total];
    out[0..4].copy_from_slice(&(HEADER as u32).to_le_bytes());
    out[4..8].copy_from_slice(&w_i32.to_le_bytes());
    out[8..12].copy_from_slice(&h_i32.to_le_bytes());
    out[12..14].copy_from_slice(&1u16.to_le_bytes());
    out[14..16].copy_from_slice(&32u16.to_le_bytes());
    out[16..20].copy_from_slice(&BI_BITFIELDS.to_le_bytes());
    out[20..24].copy_from_slice(&size_image.to_le_bytes());
    out[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
    out[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
    out[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
    out[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
    out[56..60].copy_from_slice(&LCS_SRGB.to_le_bytes());
    out[108..112].copy_from_slice(&LCS_GM_IMAGES.to_le_bytes());
    for y in 0..height as usize {
        let src_row = &rgba[(height as usize - 1 - y) * row_bytes..][..row_bytes];
        let dst_row = &mut out[HEADER + y * row_bytes..][..row_bytes];
        for (src, dst) in src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<4>().0.iter_mut()) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
    }
    Some(out)
}

#[inline]
fn read_u16_le(raw: &[u8], at: usize) -> u16 { u16::from_le_bytes([raw[at], raw[at + 1]]) }
#[inline]
fn read_u32_le(raw: &[u8], at: usize) -> u32 { u32::from_le_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]]) }
#[inline]
fn read_i32_le(raw: &[u8], at: usize) -> i32 { i32::from_le_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]]) }

#[derive(Clone, Copy)]
struct MaskChannel { mask: u32, shift: u32, max: u32 }

impl MaskChannel {
    fn from_mask(mask: u32, allowed: u32) -> Option<Self> {
        if mask == 0 { return Some(Self { mask: 0, shift: 0, max: 0 }); }
        if mask & !allowed != 0 { return None; }
        let shift = mask.trailing_zeros();
        let max = mask >> shift;
        (max & max.wrapping_add(1) == 0).then_some(Self { mask, shift, max })
    }
    #[inline]
    fn extract(self, pixel: u32) -> u8 {
        if self.max == 0 { return 0; }
        let v = (pixel & self.mask) >> self.shift;
        if self.max == 0xFF { v as u8 } else { ((u64::from(v) * 255 + u64::from(self.max) / 2) / u64::from(self.max)) as u8 }
    }
}

fn parse_dib_masks(raw: &[u8], header_size: usize, bpp: u16, comp: u32) -> Option<([u32; 4], usize)> {
    match (bpp, comp) {
        (24, BI_RGB) => Some(([MASK_R_BGRA, MASK_G_BGRA, MASK_B_BGRA, 0], 0)),
        (16, BI_RGB) => Some(([0x7C00, 0x03E0, 0x001F, 0], 0)),
        // Chromium/Electron write BI_RGB V4/V5 headers with bV5AlphaMask = 0xFF00_0000 and real alpha bytes.
        (32, BI_RGB) => Some(([
            MASK_R_BGRA, MASK_G_BGRA, MASK_B_BGRA,
            if header_size >= 56 && read_u32_le(raw, 52) == MASK_A_BGRA { MASK_A_BGRA } else { 0 },
        ], 0)),
        (16 | 32, BI_BITFIELDS) if raw.len() >= 52 => Some(([
            read_u32_le(raw, 40), read_u32_le(raw, 44), read_u32_le(raw, 48),
            if header_size >= 56 { read_u32_le(raw, 52) } else { 0 },
        ], usize::from(header_size == 40) * 12)),
        (16 | 32, BI_ALPHABITFIELDS) if (header_size == 40 || header_size >= 56) && raw.len() >= 56 => Some(([
            read_u32_le(raw, 40), read_u32_le(raw, 44), read_u32_le(raw, 48), read_u32_le(raw, 52),
        ], usize::from(header_size == 40) * 16)),
        _ => None,
    }
}

fn resolve_dib_pixel_offset(raw: &[u8], header_size: usize, comp: u32, base: usize, pixel_bytes: usize) -> Option<usize> {
    let profile = if header_size == 124 && matches!(read_u32_le(raw, 56), PROFILE_EMBEDDED | PROFILE_LINKED) {
        let (p_start, p_size) = (usize::try_from(read_u32_le(raw, 112)).ok()?, usize::try_from(read_u32_le(raw, 116)).ok()?);
        if p_size > 0 {
            let p_end = p_start.checked_add(p_size)?;
            if p_start < header_size || p_end > raw.len() { return None; }
            Some((p_start, p_end))
        } else { None }
    } else { None };
    // GDI duplicates the 3 RGB DWORD masks after synthesized V4/V5 BI_BITFIELDS headers; packed writers omit them.
    let dup_masks = header_size >= 108
        && comp == BI_BITFIELDS
        && raw.get(header_size..header_size + 12).is_some_and(|m| m == &raw[40..52]);
    let fits = |off: usize, limit: usize| off.checked_add(pixel_bytes).is_some_and(|e| e <= limit);
    match profile {
        None => {
            if dup_masks && let Some(dup) = base.checked_add(12) && fits(dup, raw.len()) { Some(dup) }
            else { fits(base, raw.len()).then_some(base) }
        }
        Some((p_start, _)) if p_start < base => None,
        Some((p_start, p_end)) => {
            if dup_masks && let Some(dup) = base.checked_add(12) {
                if p_start == dup {
                    return if fits(p_end, raw.len()) {
                        Some(p_end)
                    } else if pixel_bytes == 12 {
                        Some(base)
                    } else {
                        None
                    };
                }
                if fits(dup, p_start) { return Some(dup); }
            }
            if fits(base, p_start) { Some(base) } else { fits(p_end, raw.len()).then_some(p_end) }
        }
    }
}

/// Unpacks a Windows `CF_DIBV5` or `CF_DIB` payload (`BITMAPINFOHEADER` through `BITMAPV5HEADER`,
/// 16/24/32 bpp `BI_RGB`, `BI_BITFIELDS`, or `BI_ALPHABITFIELDS`, bottom-up or top-down) into
/// top-down straight-alpha RGBA8 `(width, height, bytes)`, enforcing [`super::valid_image_size`].
pub(crate) fn unpack_dib(raw: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if raw.len() < 40 { return None; }
    let header_size = usize::try_from(read_u32_le(raw, 0)).ok()?;
    if !matches!(header_size, 40 | 52 | 56 | 108 | 124) || raw.len() < header_size { return None; }
    let width_i32 = read_i32_le(raw, 4);
    let height_i32 = read_i32_le(raw, 8);
    if width_i32 <= 0 || height_i32 == 0 { return None; }
    let (width, height, top_down) = (width_i32 as u32, height_i32.unsigned_abs(), height_i32 < 0);
    if !super::valid_image_size(width, height) || read_u16_le(raw, 12) != 1 { return None; }
    let bpp = read_u16_le(raw, 14);
    let comp = read_u32_le(raw, 16);
    let palette_bytes = usize::try_from(read_u32_le(raw, 32)).ok()?.checked_mul(4)?;
    let ([rm, gm, bm, am], extra_masks) = parse_dib_masks(raw, header_size, bpp, comp)?;
    if comp != BI_RGB
        && (rm == 0 || gm == 0 || bm == 0
            || (rm & gm) != 0 || (rm & bm) != 0 || (gm & bm) != 0 || ((rm | gm | bm) & am) != 0)
    {
        return None;
    }
    let allowed = if bpp == 16 { 0xFFFF } else { u32::MAX };
    let (r_ch, g_ch, b_ch, a_ch) = (
        MaskChannel::from_mask(rm, allowed)?, MaskChannel::from_mask(gm, allowed)?,
        MaskChannel::from_mask(bm, allowed)?, MaskChannel::from_mask(am, allowed)?,
    );
    let row_bits = u64::from(width).checked_mul(u64::from(bpp))?;
    let stride = usize::try_from((row_bits.checked_add(31)? / 32).checked_mul(4)?).ok()?;
    let (w, h) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
    let pixel_bytes = stride.checked_mul(h)?;
    let base = header_size.checked_add(extra_masks)?.checked_add(palette_bytes)?;
    let offset = resolve_dib_pixel_offset(raw, header_size, comp, base, pixel_bytes)?;
    let pixels = raw.get(offset..offset.checked_add(pixel_bytes)?)?;
    let out_row = w.checked_mul(4)?;
    let mut rgba = vec![0u8; out_row.checked_mul(h)?];
    let fast_bgra = bpp == 32 && rm == MASK_R_BGRA && gm == MASK_G_BGRA && bm == MASK_B_BGRA
        && (am == MASK_A_BGRA || am == 0);
    let has_alpha = a_ch.max != 0;
    for y in 0..h {
        let src_row = &pixels[(if top_down { y } else { h - 1 - y }) * stride..][..stride];
        let dst_row = &mut rgba[y * out_row..][..out_row];
        match bpp {
            32 if fast_bgra => for (s, d) in src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<4>().0.iter_mut()) {
                *d = [s[2], s[1], s[0], if has_alpha { s[3] } else { 255 }];
            },
            32 => for (s, d) in src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<4>().0.iter_mut()) {
                let px = u32::from_le_bytes(*s);
                *d = [r_ch.extract(px), g_ch.extract(px), b_ch.extract(px), if has_alpha { a_ch.extract(px) } else { 255 }];
            },
            24 => for (s, d) in src_row[..w * 3].as_chunks::<3>().0.iter().zip(dst_row.as_chunks_mut::<4>().0.iter_mut()) {
                *d = [s[2], s[1], s[0], 255];
            },
            16 => for (s, d) in src_row[..w * 2].as_chunks::<2>().0.iter().zip(dst_row.as_chunks_mut::<4>().0.iter_mut()) {
                let px = u32::from(u16::from_le_bytes(*s));
                *d = [r_ch.extract(px), g_ch.extract(px), b_ch.extract(px), if has_alpha { a_ch.extract(px) } else { 255 }];
            },
            _ => return None,
        }
    }
    Some((width, height, rgba))
}

/// Returns `true` only for dimension-valid legacy DIBs (1/4/8 bpp, RLE, or 12-byte
/// `BITMAPCOREHEADER`) outside [`unpack_dib`]'s uncompressed 16/24/32 bpp fast path, blocking
/// oversized bombs before legacy decoding.
pub(crate) fn dib_allows_fallback(raw: &[u8]) -> bool {
    if raw.len() < 12 { return false; }
    let header_size = read_u32_le(raw, 0);
    if header_size == 12 {
        return super::valid_image_size(u32::from(read_u16_le(raw, 4)), u32::from(read_u16_le(raw, 6)));
    }
    if raw.len() < 40 || !matches!(header_size, 40 | 52 | 56 | 108 | 124) { return false; }
    let (w, h) = (read_i32_le(raw, 4), read_i32_le(raw, 8));
    if w <= 0 || h == 0 || !super::valid_image_size(w as u32, h.unsigned_abs()) { return false; }
    !matches!(read_u16_le(raw, 14), 16 | 24 | 32)
        || !matches!(read_u32_le(raw, 16), BI_RGB | BI_BITFIELDS | BI_ALPHABITFIELDS)
}

#[cfg(target_os = "windows")]
pub(crate) mod formats;
mod legacy;
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) use legacy::unpack_legacy_dib;

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub(super) mod win32;
