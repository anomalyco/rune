//! Zero-copy SFNT and TrueType Collection (`.ttc`) face scanner over `rune_font`.

use std::sync::Arc;

use rune_font::{Cmap, FontRef, Head, Name, Tag, face_count, name_id, tags};

use super::{AxisInfo, FaceInfo, FontInfoOverride, SourceId};
use crate::fonts::blob::FontBlob;
use crate::fonts::locale::{FontStyle, FontWeight, FontWidth};

const COLOR_TAGS: [Tag; 3] = [tags::COLR, tags::CBDT, tags::SBIX];
#[cfg(not(all(target_vendor = "apple", not(target_family = "wasm"))))]
const HVGL_TAG: Tag = Tag::new(*b"hvgl");

/// Whether `font` carries an `hvgl` table without a fallback outline format supported here.
///
/// Apple targets rasterize `hvgl`-only faces via CoreText; all other targets require `glyf`,
/// `CFF `, or `CFF2`.
fn has_unsupported_hvgl(font: &FontRef<'_>) -> bool {
    #[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
    {
        let _ = font;
        false
    }
    #[cfg(not(all(target_vendor = "apple", not(target_family = "wasm"))))]
    {
        font.table_data(HVGL_TAG).is_some()
            && [tags::GLYF, tags::CFF, tags::CFF2]
                .iter()
                .all(|&tag| font.table_data(tag).is_none())
    }
}
const MAC_STYLE_BOLD: u16 = 1 << 0;
const MAC_STYLE_ITALIC: u16 = 1 << 1;
const MAX_TTC_FACES: u32 = 1024;
const MAX_FVAR_AXES: usize = 256;
const MAX_FAMILY_NAME_BYTES: usize = 256;

/// Iterates over face indices in `data` up to `MAX_TTC_FACES`, skipping duplicate `.ttc`
/// `tableDirectoryOffset` entries so crafted collections cannot amplify one embedded face.
pub(crate) fn unique_face_indices(data: &[u8], count: u32) -> impl Iterator<Item = u32> + '_ {
    let is_ttc = data.starts_with(b"ttcf");
    let capped = count.min(MAX_TTC_FACES);
    let mut seen: Vec<u32> = Vec::new();
    (0..capped).filter(move |&i| {
        if !is_ttc {
            return i == 0;
        }
        let Some(off) = 12usize
            .checked_add((i as usize) * 4)
            .and_then(|pos| data.get(pos..pos + 4))
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        else {
            return false;
        };
        match seen.binary_search(&off) {
            Ok(_) => false,
            Err(pos) => {
                seen.insert(pos, off);
                true
            }
        }
    })
}

/// Precomputed `cmap` subtable offset and encoding flags for fast codepoint-to-glyph lookups.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CharmapIndex {
    pub subtable_offset: u32,
    pub is_symbol: bool,
    pub is_mac_roman: bool,
}

impl CharmapIndex {
    /// Locates the best Unicode/symbol/MacRoman `cmap` subtable inside `font`.
    pub fn new(font: &FontRef<'_>) -> Option<Self> {
        let cmap = font.cmap().ok()?;
        let cmap_offset = font.table_record(tags::CMAP)?.offset;
        let (subtable_offset, encoding) = cmap.primary_subtable_index(cmap_offset)?;
        Some(Self {
            subtable_offset,
            is_symbol: encoding.is_symbol(),
            is_mac_roman: encoding.is_mac_roman(),
        })
    }

    /// Borrows a [`Charmap`] view into `font_data` at this subtable's precomputed offset.
    pub fn charmap<'a>(self, font_data: &'a [u8]) -> Option<Charmap<'a>> {
        if crate::fonts::WEB_PLATFORM_TEXT {
            return Some(Charmap { subtable: &[], is_symbol: false, is_mac_roman: false });
        }
        let subtable = font_data.get(self.subtable_offset as usize..)?;
        let format = u16::from_be_bytes([*subtable.first()?, *subtable.get(1)?]);
        let (declared_len, min_len) = match format {
            0 => (usize::from(u16::from_be_bytes([*subtable.get(2)?, *subtable.get(3)?])), 262),
            4 => (usize::from(u16::from_be_bytes([*subtable.get(2)?, *subtable.get(3)?])), 16),
            6 => (usize::from(u16::from_be_bytes([*subtable.get(2)?, *subtable.get(3)?])), 10),
            10 => (u32::from_be_bytes(subtable.get(4..8)?.try_into().ok()?) as usize, 20),
            12 | 13 => (u32::from_be_bytes(subtable.get(4..8)?.try_into().ok()?) as usize, 16),
            _ => return None,
        };
        if declared_len < min_len || declared_len > subtable.len() {
            return None;
        }
        Some(Charmap {
            subtable: &subtable[..declared_len],
            is_symbol: self.is_symbol,
            is_mac_roman: self.is_mac_roman,
        })
    }
}

/// Zero-copy `cmap` subtable reader mapping Unicode codepoints to nominal glyph IDs.
#[derive(Clone)]
pub struct Charmap<'a> {
    subtable: &'a [u8],
    is_symbol: bool,
    is_mac_roman: bool,
}

impl Charmap<'_> {
    /// Maps a Unicode codepoint (or `char`) to its nominal glyph ID (`Some(0)` is `.notdef`).
    pub fn map(&self, codepoint: impl Into<u32>) -> Option<u32> {
        let mut c = codepoint.into();
        if crate::fonts::WEB_PLATFORM_TEXT {
            return crate::fonts::web_fallback::platform_covers_codepoint(c).then_some(1);
        }
        if self.is_mac_roman {
            c = u32::from(unicode_to_mac_roman(c)?);
        }
        let result = Cmap::map_subtable(self.subtable, c);
        if result.is_none() && self.is_symbol && c <= 0x00FF {
            return Cmap::map_subtable(self.subtable, 0xF000 + c)
                .map(|gid| u32::from(gid.to_u16()));
        }
        result.map(|gid| u32::from(gid.to_u16()))
    }
}

#[rustfmt::skip]
static UNICODE_TO_MAC_ROMAN: [u16; 128] = [
    0x00C4, 0x00C5, 0x00C7, 0x00C9, 0x00D1, 0x00D6, 0x00DC, 0x00E1,
    0x00E0, 0x00E2, 0x00E4, 0x00E3, 0x00E5, 0x00E7, 0x00E9, 0x00E8,
    0x00EA, 0x00EB, 0x00ED, 0x00EC, 0x00EE, 0x00EF, 0x00F1, 0x00F3,
    0x00F2, 0x00F4, 0x00F6, 0x00F5, 0x00FA, 0x00F9, 0x00FB, 0x00FC,
    0x2020, 0x00B0, 0x00A2, 0x00A3, 0x00A7, 0x2022, 0x00B6, 0x00DF,
    0x00AE, 0x00A9, 0x2122, 0x00B4, 0x00A8, 0x2260, 0x00C6, 0x00D8,
    0x221E, 0x00B1, 0x2264, 0x2265, 0x00A5, 0x00B5, 0x2202, 0x2211,
    0x220F, 0x03C0, 0x222B, 0x00AA, 0x00BA, 0x03A9, 0x00E6, 0x00F8,
    0x00BF, 0x00A1, 0x00AC, 0x221A, 0x0192, 0x2248, 0x2206, 0x00AB,
    0x00BB, 0x2026, 0x00A0, 0x00C0, 0x00C3, 0x00D5, 0x0152, 0x0153,
    0x2013, 0x2014, 0x201C, 0x201D, 0x2018, 0x2019, 0x00F7, 0x25CA,
    0x00FF, 0x0178, 0x2044, 0x20AC, 0x2039, 0x203A, 0xFB01, 0xFB02,
    0x2021, 0x00B7, 0x201A, 0x201E, 0x2030, 0x00C2, 0x00CA, 0x00C1,
    0x00CB, 0x00C8, 0x00CD, 0x00CE, 0x00CF, 0x00CC, 0x00D3, 0x00D4,
    0xF8FF, 0x00D2, 0x00DA, 0x00DB, 0x00D9, 0x0131, 0x02C6, 0x02DC,
    0x00AF, 0x02D8, 0x02D9, 0x02DA, 0x00B8, 0x02DD, 0x02DB, 0x02C7,
];

fn unicode_to_mac_roman(c: u32) -> Option<u8> {
    if c < 0x80 {
        return Some(c as u8);
    }
    let u = u16::try_from(c).ok()?;
    UNICODE_TO_MAC_ROMAN
        .iter()
        .position(|&m| m == u)
        .map(|index| (0x80 + index) as u8)
}

enum NameLookup {
    Absent,
    EmptyOrInvalid,
    Found(String),
}

/// Picks the best English (`0x0409`), language-0, or first matching record string for `id`,
/// filtering to `id` before indexing so a non-English, nonzero-language `NameId(16)` record that
/// decodes empty still rejects the face without falling back to `NameId(1)`.
fn pick_english_or_first(names: &Name<'_>, id: u16) -> NameLookup {
    let mut best_rank = -1i8;
    let mut best_record = None;
    for (i, record) in names.records().filter(|r| r.name_id == id).enumerate() {
        let rank = match (i, record.language_id) {
            (_, 0x0409) => {
                best_record = Some(record);
                break;
            }
            (_, 0) => 2,
            (0, _) => 1,
            _ => continue,
        };
        if rank > best_rank {
            best_rank = rank;
            best_record = Some(record);
        }
    }
    let Some(record) = best_record else {
        return NameLookup::Absent;
    };
    if record.length as usize > MAX_FAMILY_NAME_BYTES * 2 {
        return NameLookup::EmptyOrInvalid;
    }
    let Some(s) = names.decode_record(&record) else {
        return NameLookup::EmptyOrInvalid;
    };
    if s.is_empty() || s.len() > MAX_FAMILY_NAME_BYTES {
        NameLookup::EmptyOrInvalid
    } else {
        NameLookup::Found(s)
    }
}

fn width_from_width_class(width_class: u16) -> FontWidth {
    FontWidth::from_ratio(match width_class {
        0..=1 => 0.5,
        2 => 0.625,
        3 => 0.75,
        4 => 0.875,
        5 => 1.0,
        6 => 1.125,
        7 => 1.25,
        8 => 1.5,
        _ => 2.0,
    })
}

pub fn read_attributes(font: &FontRef<'_>) -> (FontWidth, FontStyle, FontWeight) {
    if let Ok(os2) = font.os2() {
        let width = width_from_width_class(os2.width_class);
        let style = if os2.is_italic() {
            FontStyle::Italic
        } else if os2.is_oblique() {
            let angle = font.post().ok().map(|p| {
                let raw = -((p.italic_angle.to_raw() as f64 / 65536.0) as f32);
                if raw == 0.0 { 0.0 } else { raw }
            });
            FontStyle::Oblique(angle)
        } else {
            FontStyle::Normal
        };
        let weight = FontWeight::new(f32::from(os2.weight_class));
        (width, style, weight)
    } else if let Ok(head) = font.head() {
        read_head_attributes(&head)
    } else {
        (FontWidth::NORMAL, FontStyle::Normal, FontWeight::NORMAL)
    }
}

fn read_head_attributes(head: &Head) -> (FontWidth, FontStyle, FontWeight) {
    let style = if (head.mac_style & MAC_STYLE_ITALIC) != 0 {
        FontStyle::Italic
    } else {
        FontStyle::Normal
    };
    let weight = if (head.mac_style & MAC_STYLE_BOLD) != 0 {
        FontWeight::BOLD
    } else {
        FontWeight::NORMAL
    };
    (FontWidth::NORMAL, style, weight)
}

fn read_axes(font: &FontRef<'_>) -> Option<Arc<[AxisInfo]>> {
    let fvar = font.fvar().ok()??;
    if fvar.axis_count() == 0 {
        return None;
    }
    let out: Vec<AxisInfo> = fvar
        .axes()
        .take(MAX_FVAR_AXES)
        .map(|a| AxisInfo {
            tag: a.tag.to_bytes(),
            min: (a.min_value.to_raw() as f64 / 65536.0) as f32,
            default: (a.default_value.to_raw() as f64 / 65536.0) as f32,
            max: (a.max_value.to_raw() as f64 / 65536.0) as f32,
        })
        .collect();
    if out.is_empty() {
        return None;
    }
    Some(Arc::from(out))
}

fn has_color_table(font: &FontRef<'_>) -> bool {
    COLOR_TAGS.iter().any(|&tag| font.table_data(tag).is_some())
}

/// Maps macOS 15+ hidden `.PingFang {SC,TC,HK,MO}` variable faces (`wght 100..=900`, identical
/// outlines/metrics to visible `PingFang *` across `100..=600`) into their visible family so
/// explicit `"PingFang *"` selections unlock native Bold/Heavy/Black (`> 600`) while keeping
/// visible `100..=600` faces first in registration order. Leaves `.PingFang UI *` and
/// `.PingFang Watch *` untouched.
fn public_pingfang_family(name: &str) -> Option<&'static str> {
    if name.eq_ignore_ascii_case(".PingFang SC") {
        Some("PingFang SC")
    } else if name.eq_ignore_ascii_case(".PingFang TC") {
        Some("PingFang TC")
    } else if name.eq_ignore_ascii_case(".PingFang HK") {
        Some("PingFang HK")
    } else if name.eq_ignore_ascii_case(".PingFang MO") {
        Some("PingFang MO")
    } else {
        None
    }
}

fn raw_family_name_from_table(name_table: &Name<'_>) -> Option<String> {
    match pick_english_or_first(name_table, name_id::TYPO_FAMILY) {
        NameLookup::Found(s) => Some(s),
        NameLookup::EmptyOrInvalid => None,
        NameLookup::Absent => match pick_english_or_first(name_table, name_id::FAMILY) {
            NameLookup::Found(s) => Some(s),
            NameLookup::Absent | NameLookup::EmptyOrInvalid => None,
        },
    }
}

fn resolve_family_name_from_table(name_table: &Name<'_>) -> Option<String> {
    let resolved = raw_family_name_from_table(name_table)?;
    Some(public_pingfang_family(&resolved).map_or(resolved, str::to_owned))
}

/// Returns the first non-hidden (not `.`-prefixed) raw family name across the unique SFNT faces in
/// `data` without expanding variable-font named instances.
///
/// Returns `None` when `data` cannot be parsed as a non-empty SFNT/TTC (so callers can fall back
/// to the platform font manager), and `Some(None)` when every readable face is hidden or nameless.
#[cfg(any(target_vendor = "apple", test))]
pub(crate) fn first_public_family_name(data: &[u8]) -> Option<Option<String>> {
    let count = face_count(data).ok()?;
    if count == 0 {
        return None;
    }
    let mut saw_face = false;
    for index in unique_face_indices(data, count) {
        let font = FontRef::from_index(data, index).ok()?;
        saw_face = true;
        if let Ok(name_table) = font.name()
            && let Some(name) = raw_family_name_from_table(&name_table)
            && !name.starts_with('.')
        {
            return Some(Some(name));
        }
    }
    saw_face.then_some(None)
}

fn resolve_family_name(font: &FontRef<'_>, override_name: Option<&str>) -> Option<String> {
    if let Some(name) = override_name {
        return (!name.is_empty()).then(|| name.to_owned());
    }
    let name_table = font.name().ok()?;
    resolve_family_name_from_table(&name_table)
}

/// One scanned face ready for insertion into [`super::FontCollection`].
pub struct ScannedFace {
    pub family_name: String,
    pub face: FaceInfo,
}

fn scan_single_face(
    font: &FontRef<'_>,
    blob: &FontBlob,
    index: u32,
    source_id: SourceId,
    override_info: Option<&FontInfoOverride>,
) -> Option<ScannedFace> {
    if has_unsupported_hvgl(font) {
        return None;
    }
    let family_name = resolve_family_name(
        font,
        override_info.and_then(|o| o.family_name.as_deref()),
    )?;
    let charmap_index = CharmapIndex::new(font)?;
    let (mut width, mut style, mut weight) = read_attributes(font);
    if let Some(ov) = override_info {
        if let Some(w) = ov.width {
            width = w;
        }
        if let Some(s) = ov.style {
            style = s;
        }
        if let Some(w) = ov.weight {
            weight = w;
        }
    }
    let axes = read_axes(font);
    let is_color = has_color_table(font);
    let face = FaceInfo::new(
        blob.clone(),
        index,
        source_id,
        width,
        style,
        weight,
        axes,
        charmap_index,
        is_color,
    );
    Some(ScannedFace { family_name, face })
}

/// Scans every registerable face in `blob` (single SFNT or `.ttc` collection).
pub fn scan_blob(
    blob: &FontBlob,
    source_id: SourceId,
    override_info: Option<&FontInfoOverride>,
) -> Vec<ScannedFace> {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
    if crate::fonts::WEB_PLATFORM_TEXT {
        if !crate::fonts::platform_face::is_blob(blob.id()) {
            return Vec::new();
        }
        let axes: Arc<[AxisInfo]> = Arc::from([AxisInfo {
            tag: *b"wght",
            min: 100.0,
            default: 400.0,
            max: 900.0,
        }]);
        let face = FaceInfo::new(
            blob.clone(),
            0,
            source_id,
            FontWidth::NORMAL,
            FontStyle::Normal,
            FontWeight::NORMAL,
            Some(axes),
            CharmapIndex { subtable_offset: 0, is_symbol: false, is_mac_roman: false },
            false,
        );
        return vec![ScannedFace {
            family_name: crate::fonts::web_fallback::PLATFORM_FAMILY_NAME.to_owned(),
            face,
        }];
    }
    let data = blob.data();
    let Ok(count) = face_count(data) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for i in unique_face_indices(data, count) {
        if let Ok(font) = FontRef::from_index(data, i)
            && let Some(scanned) = scan_single_face(&font, blob, i, source_id, override_info)
        {
            out.push(scanned);
        }
    }
    out
}

/// Probes `(family_name, width, style, native_weight)` for every registerable face in `data`.
pub fn probe_faces_meta(data: &[u8]) -> Option<Vec<(String, FontWidth, FontStyle, FontWeight)>> {
    if crate::fonts::WEB_PLATFORM_TEXT {
        return None;
    }
    let count = face_count(data).ok()?;
    let mut out = Vec::new();
    for i in unique_face_indices(data, count) {
        let Ok(face) = FontRef::from_index(data, i) else {
            continue;
        };
        if has_unsupported_hvgl(&face) {
            continue;
        }
        let Some(family) = resolve_family_name(&face, None) else {
            continue;
        };
        if CharmapIndex::new(&face).is_none() {
            continue;
        }
        let (width, style, weight) = read_attributes(&face);
        out.push((family, width, style, weight));
    }
    (!out.is_empty()).then_some(out)
}

/// Fast single-face probe stopping at the second valid face in a `.ttc`.
/// Returns `None` if zero valid faces exist, `Some(Some((family, weight)))` for a single valid
/// face, or `Some(None)` for multi-face collections.
pub fn probe_single_face_meta(data: &[u8]) -> Option<Option<(String, FontWeight)>> {
    if crate::fonts::WEB_PLATFORM_TEXT {
        return None;
    }
    let count = face_count(data).ok()?;
    let mut first: Option<(String, FontWeight)> = None;
    for i in unique_face_indices(data, count) {
        let Ok(face) = FontRef::from_index(data, i) else {
            continue;
        };
        if has_unsupported_hvgl(&face) {
            continue;
        }
        let Some(family) = resolve_family_name(&face, None) else {
            continue;
        };
        if CharmapIndex::new(&face).is_none() {
            continue;
        }
        if first.is_some() {
            return Some(None);
        }
        let (_, _, weight) = read_attributes(&face);
        first = Some((family, weight));
    }
    first.map(Some)
}

/// Extracts lowercased, deduplicated family names (canonical plus `FamilyAliases`-visible
/// alternates from `name` IDs 16, 21, and 1) for every face in `data` (single SFNT or `.ttc`).
///
/// Reads only the container header, table directory, and `name` table — never `cmap`, `OS/2`,
/// `fvar`, outlines (`glyf`/`CFF`), or layout tables (`GSUB`/`GPOS`), and never hashes `data`.
/// Returns an empty list for non-SFNT bytes (such as WOFF2) or faces without a valid `name` table.
pub fn peek_family_names(data: &[u8]) -> Vec<String> {
    if crate::fonts::WEB_PLATFORM_TEXT {
        return Vec::new();
    }
    let Ok(count) = face_count(data) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    let mut scratch = String::new();
    for i in unique_face_indices(data, count) {
        let Ok(face) = FontRef::from_index(data, i) else {
            continue;
        };
        if has_unsupported_hvgl(&face) {
            continue;
        }
        let Ok(names) = face.name() else {
            continue;
        };
        let Some(canonical) = resolve_family_name_from_table(&names) else {
            continue;
        };
        let canonical_lower = crate::fonts::aliases::to_lowercase_owned(&canonical);
        crate::fonts::aliases::for_each_face_family_name(
            &names,
            &canonical_lower,
            &mut scratch,
            |alias| {
                if alias.len() > MAX_FAMILY_NAME_BYTES {
                    return;
                }
                crate::fonts::aliases::with_lowercase(alias, |lower| {
                    if !out.iter().any(|existing| existing.as_str() == lower) {
                        out.push(lower.to_owned());
                    }
                });
            },
        );
        if !out.contains(&canonical_lower) {
            out.push(canonical_lower);
        }
    }
    out
}

#[cfg(test)]
#[path = "scan_tests.rs"]
mod scan_tests;