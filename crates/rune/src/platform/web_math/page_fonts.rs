//! Zero-copy SFNT face-0 metadata extraction and CSS `FontFace` weight formatting for
//! `platform/web/page_fonts.rs`. Kept under `platform/web_math` so it compiles and runs in native
//! unit tests off `wasm32` without cloning font buffers or instantiating a temporary
//! `FontCollection`.

use std::fmt::Write as _;

const SFNT_TRUETYPE: [u8; 4] = [0x00, 0x01, 0x00, 0x00];
const SFNT_CFF: [u8; 4] = *b"OTTO";
const SFNT_APPLE_TRUE: [u8; 4] = *b"true";
const TTC_TAG: [u8; 4] = *b"ttcf";

const OS2_MIN_SIZE: usize = 78;
const HEAD_MIN_SIZE: usize = 54;
const FVAR_MIN_SIZE: usize = 16;

const NAME_ID_FAMILY: u16 = 1;
const NAME_ID_TYPOGRAPHIC_FAMILY: u16 = 16;

const OS2_SELECTION_ITALIC: u16 = 0x0001;
const OS2_SELECTION_OBLIQUE: u16 = 0x0200;

const HEAD_MAC_STYLE_BOLD: u16 = 0x0001;
const HEAD_MAC_STYLE_ITALIC: u16 = 0x0002;

/// CSS `font-style` classification for a shared page `FontFace`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PageFontStyle {
    Normal,
    Italic,
    Oblique,
}

impl PageFontStyle {
    pub(crate) const fn as_css(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Italic => "italic",
            Self::Oblique => "oblique",
        }
    }
}

/// Face-0 metadata extracted directly from a borrowed SFNT (TTF/OTF/TTC) slice.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PageFontMeta {
    pub family: String,
    pub weight: f32,
    pub wght_axis: Option<(f32, f32)>,
    pub style: PageFontStyle,
}

/// Formats the CSS `FontFace` `weight` descriptor into `out`, preferring an explicit
/// `FaceWeights` declaration, then a variable `wght` axis range, then the static face weight.
pub(crate) fn write_weight_descriptor(
    out: &mut String,
    weight: f32,
    wght_axis: Option<(f32, f32)>,
    declared: Option<(f32, f32)>,
) {
    out.clear();
    if let Some((min, max)) = declared {
        write!(out, "{min} {max}").ok();
    } else if let Some((min, max)) = wght_axis {
        write!(out, "{min} {max}").ok();
    } else {
        write!(out, "{weight}").ok();
    }
}

/// Extracts face-0 `(family, weight, wght_axis, style)` directly from `sfnt` (TTF, OTF, or TTC)
/// without allocating a copy of the font bytes, matching `FontCollection`'s face discovery rules.
pub(crate) fn extract_face0_meta(sfnt: &[u8]) -> Option<PageFontMeta> {
    let head_tag = sfnt.get(0..4)?;
    let dir_off = if head_tag == TTC_TAG {
        let num_fonts = read_u32(sfnt, 8)? as usize;
        if num_fonts == 0 {
            return None;
        }
        let offsets_end = 12usize.checked_add(num_fonts.checked_mul(4)?)?;
        if offsets_end > sfnt.len() {
            return None;
        }
        read_u32(sfnt, 12)? as usize
    } else {
        0
    };

    let sfnt_tag = sfnt.get(dir_off..dir_off.checked_add(4)?)?;
    if sfnt_tag != SFNT_TRUETYPE && sfnt_tag != SFNT_CFF && sfnt_tag != SFNT_APPLE_TRUE {
        return None;
    }

    let num_tables = usize::from(read_u16(sfnt, dir_off.checked_add(4)?)?);
    let records_start = dir_off.checked_add(12)?;
    let records_len = num_tables.checked_mul(16)?;
    let records = sfnt.get(records_start..records_start.checked_add(records_len)?)?;

    let mut cmap_table: Option<&[u8]> = None;
    let mut name_table: Option<&[u8]> = None;
    let mut os2_table: Option<&[u8]> = None;
    let mut head_table: Option<&[u8]> = None;
    let mut fvar_table: Option<&[u8]> = None;

    for rec in records.chunks_exact(16) {
        let tag = &rec[0..4];
        // Match `FontCollection`'s scan_font: reject HVGL fonts.
        if tag == b"hvgl" {
            return None;
        }
        let off = u32::from_be_bytes([rec[8], rec[9], rec[10], rec[11]]) as usize;
        let len = u32::from_be_bytes([rec[12], rec[13], rec[14], rec[15]]) as usize;
        if off == 0 {
            continue;
        }
        let Some(end) = off.checked_add(len) else {
            continue;
        };
        let Some(slice) = sfnt.get(off..end) else {
            continue;
        };
        match tag {
            b"cmap" => cmap_table = Some(slice),
            b"name" => name_table = Some(slice),
            b"OS/2" => os2_table = Some(slice),
            b"head" => head_table = Some(slice),
            b"fvar" => fvar_table = Some(slice),
            _ => {}
        }
    }

    if !cmap_table.is_some_and(has_usable_cmap) {
        return None;
    }
    let name_table = name_table?;
    // Match `FontCollection`'s register_scanned_font: when NameId(16) resolves to a record whose decoded
    // string is empty or undecodable, do not fall back to NameId(1).
    let family = match pick_name(name_table, NAME_ID_TYPOGRAPHIC_FAMILY) {
        NameLookup::Found(s) => s,
        NameLookup::EmptyOrInvalid => return None,
        NameLookup::Absent => match pick_name(name_table, NAME_ID_FAMILY) {
            NameLookup::Found(s) => s,
            NameLookup::Absent | NameLookup::EmptyOrInvalid => return None,
        },
    };

    let (weight, style) = read_weight_and_style(os2_table, head_table);
    let wght_axis = fvar_table.and_then(read_wght_axis);

    Some(PageFontMeta {
        family,
        weight,
        wght_axis,
        style,
    })
}

/// Checks that `cmap` holds at least one usable encoding record and in-bounds subtable matching
/// `CharmapIndex::new` / `read_fonts::tables::cmap::Cmap::best_subtable`.
fn has_usable_cmap(cmap: &[u8]) -> bool {
    let Some(num_tables) = read_u16(cmap, 2).map(usize::from) else {
        return false;
    };
    if num_tables == 0 {
        return false;
    }
    let Some(records_end) = num_tables
        .checked_mul(8)
        .and_then(|bytes| 4usize.checked_add(bytes))
    else {
        return false;
    };
    let Some(records) = cmap.get(4..records_end) else {
        return false;
    };

    for rec in records.chunks_exact(8) {
        let platform_id = u16::from_be_bytes([rec[0], rec[1]]);
        let encoding_id = u16::from_be_bytes([rec[2], rec[3]]);
        let supported = matches!(
            (platform_id, encoding_id),
            (3, 0 | 1 | 10) | (0, 0..=4 | 6) | (1, 0)
        );
        if !supported {
            continue;
        }
        let sub_off = u32::from_be_bytes([rec[4], rec[5], rec[6], rec[7]]) as usize;
        if sub_off == 0 || sub_off >= cmap.len() {
            continue;
        }
        let Some(format) = read_u16(cmap, sub_off) else {
            continue;
        };
        let valid_subtable = match format {
            0 => sub_off
                .checked_add(262)
                .is_some_and(|end| end <= cmap.len()),
            4 => sub_off
                .checked_add(2)
                .and_then(|o| read_u16(cmap, o))
                .is_some_and(|len| {
                    len >= 14
                        && sub_off
                            .checked_add(usize::from(len))
                            .is_some_and(|end| end <= cmap.len())
                }),
            6 => sub_off
                .checked_add(2)
                .and_then(|o| read_u16(cmap, o))
                .is_some_and(|len| {
                    len >= 10
                        && sub_off
                            .checked_add(usize::from(len))
                            .is_some_and(|end| end <= cmap.len())
                }),
            10 => sub_off
                .checked_add(4)
                .and_then(|o| read_u32(cmap, o))
                .is_some_and(|len| {
                    len >= 20
                        && sub_off
                            .checked_add(len as usize)
                            .is_some_and(|end| end <= cmap.len())
                }),
            12 | 13 => sub_off
                .checked_add(4)
                .and_then(|o| read_u32(cmap, o))
                .is_some_and(|len| {
                    len >= 16
                        && sub_off
                            .checked_add(len as usize)
                            .is_some_and(|end| end <= cmap.len())
                }),
            _ => false,
        };
        if valid_subtable {
            return true;
        }
    }
    false
}

#[derive(Clone, Copy)]
enum NameEncoding {
    Utf16Be,
    MacRoman,
}

impl NameEncoding {
    fn from_ids(platform_id: u16, encoding_id: u16) -> Option<Self> {
        match (platform_id, encoding_id) {
            (0, _) | (3, 0 | 1 | 10) => Some(Self::Utf16Be),
            (1, 0) => Some(Self::MacRoman),
            _ => None,
        }
    }
}

enum NameLookup {
    /// No matching English-or-first record existed for `target_id`.
    Absent,
    /// A matching record existed for `target_id`, but its string was empty or undecodable.
    EmptyOrInvalid,
    /// Decoded non-empty string for `target_id`.
    Found(String),
}

/// Picks the best English (`0x0409`), language-0, or first matching record string for `target_id`
/// from an OpenType `name` table, mirroring `scan::pick_english_or_first` 1:1 (filtering by
/// `name_id` before enumerating so the first matching non-English record still counts as index 0,
/// and reporting matched empty/undecodable records distinctly from absence).
fn pick_name(name: &[u8], target_id: u16) -> NameLookup {
    let Some(count) = read_u16(name, 2).map(usize::from) else {
        return NameLookup::Absent;
    };
    let Some(string_offset) = read_u16(name, 4).map(usize::from) else {
        return NameLookup::Absent;
    };
    let Some(records_end) = count
        .checked_mul(12)
        .and_then(|bytes| 6usize.checked_add(bytes))
    else {
        return NameLookup::Absent;
    };
    if records_end > name.len() || string_offset > name.len() {
        return NameLookup::Absent;
    }
    let string_data = &name[string_offset..];

    let mut best_rank: i8 = -1;
    let mut best: Option<&[u8]> = None;

    for (i, rec) in name[6..records_end]
        .chunks_exact(12)
        .filter(|rec| u16::from_be_bytes([rec[6], rec[7]]) == target_id)
        .enumerate()
    {
        let language_id = u16::from_be_bytes([rec[4], rec[5]]);
        let rank = match (i, language_id) {
            (_, 0x0409) => {
                best = Some(rec);
                break;
            }
            (_, 0) => 2,
            (0, _) => 1,
            _ => continue,
        };
        if rank > best_rank {
            best_rank = rank;
            best = Some(rec);
        }
    }

    let Some(rec) = best else {
        return NameLookup::Absent;
    };
    let platform_id = u16::from_be_bytes([rec[0], rec[1]]);
    let encoding_id = u16::from_be_bytes([rec[2], rec[3]]);
    let length = usize::from(u16::from_be_bytes([rec[8], rec[9]]));
    let offset = usize::from(u16::from_be_bytes([rec[10], rec[11]]));
    let Some(raw) = offset
        .checked_add(length)
        .and_then(|end| string_data.get(offset..end))
    else {
        return NameLookup::EmptyOrInvalid;
    };
    let Some(enc) = NameEncoding::from_ids(platform_id, encoding_id) else {
        return NameLookup::EmptyOrInvalid;
    };

    let mut out = String::new();
    match enc {
        NameEncoding::Utf16Be => {
            let units = raw
                .chunks_exact(2)
                .map(|b| u16::from_be_bytes([b[0], b[1]]));
            for ch in char::decode_utf16(units) {
                out.push(ch.unwrap_or(char::REPLACEMENT_CHARACTER));
            }
        }
        NameEncoding::MacRoman => {
            out.reserve(raw.len());
            for &b in raw {
                if b < 128 {
                    out.push(b as char);
                } else if let Some(ch) =
                    char::from_u32(u32::from(MAC_ROMAN_DECODE[(b - 128) as usize]))
                {
                    out.push(ch);
                }
            }
        }
    }
    if out.is_empty() {
        NameLookup::EmptyOrInvalid
    } else {
        NameLookup::Found(out)
    }
}

fn read_weight_and_style(os2: Option<&[u8]>, head: Option<&[u8]>) -> (f32, PageFontStyle) {
    if let Some(os2) = os2
        && os2.len() >= OS2_MIN_SIZE
        && let (Some(weight_class), Some(fs_selection)) = (read_u16(os2, 4), read_u16(os2, 62))
    {
        let style = if (fs_selection & OS2_SELECTION_ITALIC) != 0 {
            PageFontStyle::Italic
        } else if (fs_selection & OS2_SELECTION_OBLIQUE) != 0 {
            PageFontStyle::Oblique
        } else {
            PageFontStyle::Normal
        };
        return (f32::from(weight_class), style);
    }
    // Match `rune_font::Head::parse` (used by `FontCollection`): require non-zero `unitsPerEm`
    // and `indexToLocFormat` in `0..=1` before reading `head.macStyle`.
    if let Some(head) = head
        && head.len() >= HEAD_MIN_SIZE
        && let (Some(upem), Some(mac_style), Some(loc_fmt)) =
            (read_u16(head, 18), read_u16(head, 44), read_u16(head, 50))
        && upem != 0
        && loc_fmt <= 1
    {
        let weight = if (mac_style & HEAD_MAC_STYLE_BOLD) != 0 {
            700.0
        } else {
            400.0
        };
        let style = if (mac_style & HEAD_MAC_STYLE_ITALIC) != 0 {
            PageFontStyle::Italic
        } else {
            PageFontStyle::Normal
        };
        return (weight, style);
    }
    (400.0, PageFontStyle::Normal)
}

fn read_wght_axis(fvar: &[u8]) -> Option<(f32, f32)> {
    if fvar.len() < FVAR_MIN_SIZE {
        return None;
    }
    let axes_off = usize::from(read_u16(fvar, 4)?);
    let axis_count = usize::from(read_u16(fvar, 8)?);
    let axis_size = usize::from(read_u16(fvar, 10)?);
    if axes_off == 0 || axis_size < 20 {
        return None;
    }
    let min_axes_end = axes_off.checked_add(axis_count.checked_mul(20)?)?;
    let axes_end = axes_off.checked_add(axis_count.checked_mul(axis_size)?)?;
    if min_axes_end > fvar.len() || axes_end > fvar.len() {
        return None;
    }
    for i in 0..axis_count {
        let start = i
            .checked_mul(axis_size)
            .and_then(|o| axes_off.checked_add(o))?;
        let rec = fvar.get(start..start.checked_add(20)?)?;
        if &rec[0..4] == b"wght" {
            let min_raw = i32::from_be_bytes([rec[4], rec[5], rec[6], rec[7]]);
            let max_raw = i32::from_be_bytes([rec[12], rec[13], rec[14], rec[15]]);
            return Some((
                min_raw as f32 * (1.0f32 / 65536.0),
                max_raw as f32 * (1.0f32 / 65536.0),
            ));
        }
    }
    None
}

#[inline]
fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_be_bytes([slice[0], slice[1]]))
}

#[inline]
fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Mac OS Roman codepoints for bytes `0x80..=0xFF`, matching OpenType/read-fonts `MacRomanMapping`.
#[rustfmt::skip]
const MAC_ROMAN_DECODE: [u16; 128] = [
    196, 197, 199, 201, 209, 214, 220, 225, 224, 226, 228, 227, 229, 231, 233, 232,
    234, 235, 237, 236, 238, 239, 241, 243, 242, 244, 246, 245, 250, 249, 251, 252,
    8224, 176, 162, 163, 167, 8226, 182, 223, 174, 169, 8482, 180, 168, 8800, 198, 216,
    8734, 177, 8804, 8805, 165, 181, 8706, 8721, 8719, 960, 8747, 170, 186, 937, 230, 248,
    191, 161, 172, 8730, 402, 8776, 8710, 171, 187, 8230, 160, 192, 195, 213, 338, 339,
    8211, 8212, 8220, 8221, 8216, 8217, 247, 9674, 255, 376, 8260, 8364, 8249, 8250, 64257, 64258,
    8225, 183, 8218, 8222, 8240, 194, 202, 193, 203, 200, 205, 206, 207, 204, 211, 212,
    63743, 210, 218, 219, 217, 305, 710, 732, 175, 728, 729, 730, 184, 733, 731, 711,
];

#[cfg(test)]
#[path = "page_fonts_tests.rs"]
mod tests;
