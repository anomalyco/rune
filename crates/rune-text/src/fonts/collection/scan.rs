//! Zero-copy SFNT and TrueType Collection (`.ttc`) face scanner over `skrifa::raw::FileRef`.

use std::sync::Arc;

use skrifa::raw::{
    FileRef, FontData as RawFontData, FontRead, FontRef, TableProvider as _, TopLevelTable as _,
    tables::{
        cmap::{Cmap, CmapSubtable},
        head::{Head, MacStyle},
        name::Name,
        os2::SelectionFlags,
    },
    types::{GlyphId, NameId, Tag},
};

use super::{AxisInfo, FaceInfo, FontInfoOverride, SourceId};
use crate::fonts::blob::FontBlob;
use crate::fonts::locale::{FontStyle, FontWeight, FontWidth};

const COLOR_TAGS: [Tag; 3] = [Tag::new(b"COLR"), Tag::new(b"CBDT"), Tag::new(b"sbix")];
const HVGL_TAG: Tag = Tag::new(b"hvgl");

/// Precomputed `cmap` subtable offset and encoding flags for fast codepoint-to-glyph lookups.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CharmapIndex {
    pub(crate) subtable_offset: u32,
    pub(crate) is_symbol: bool,
    pub(crate) is_mac_roman: bool,
}

impl CharmapIndex {
    /// Locates the best Unicode/symbol/MacRoman `cmap` subtable inside `font`.
    pub(crate) fn new(font: &FontRef<'_>) -> Option<Self> {
        let cmap = font.cmap().ok()?;
        let cmap_offset = font
            .table_directory()
            .table_records()
            .iter()
            .find(|rec| rec.tag() == Cmap::TAG)
            .map(|rec| rec.offset())?;
        let (_, rec, _) = cmap.best_subtable()?;
        let subtable_offset = cmap_offset.checked_add(rec.subtable_offset().to_u32())?;
        Some(Self {
            subtable_offset,
            is_symbol: rec.is_symbol(),
            is_mac_roman: rec.is_mac_roman(),
        })
    }

    /// Borrows a [`Charmap`] view into `font_data` at this subtable's precomputed offset.
    pub fn charmap<'a>(self, font_data: &'a [u8]) -> Option<Charmap<'a>> {
        let subtable_data = font_data.get(self.subtable_offset as usize..)?;
        let subtable = CmapSubtable::read(RawFontData::new(subtable_data)).ok()?;
        Some(Charmap {
            subtable,
            is_symbol: self.is_symbol,
            is_mac_roman: self.is_mac_roman,
        })
    }
}

/// Zero-copy `cmap` subtable reader mapping Unicode codepoints to nominal glyph IDs.
#[derive(Clone)]
pub struct Charmap<'a> {
    subtable: CmapSubtable<'a>,
    is_symbol: bool,
    is_mac_roman: bool,
}

impl Charmap<'_> {
    /// Maps a Unicode codepoint (or `char`) to its nominal glyph ID (`Some(0)` is `.notdef`).
    pub fn map(&self, codepoint: impl Into<u32>) -> Option<u32> {
        let mut c = codepoint.into();
        if self.is_mac_roman && c > 0x7F {
            c = unicode_to_mac_roman(c);
        }
        let result = match &self.subtable {
            CmapSubtable::Format0(table) => table.map_codepoint(c),
            CmapSubtable::Format4(table) => table.map_codepoint(c),
            CmapSubtable::Format6(table) => table.map_codepoint(c),
            CmapSubtable::Format10(table) => c
                .checked_sub(table.start_char_code())
                .and_then(|idx| table.glyph_id_array().get(idx as usize))
                .map(|gid| GlyphId::from(gid.get())),
            CmapSubtable::Format12(table) => table.map_codepoint(c),
            CmapSubtable::Format13(table) => table.map_codepoint(c),
            _ => None,
        };
        if result.is_none() && self.is_symbol && c <= 0x00FF {
            return self.map(0xF000 + c);
        }
        result.map(|gid| gid.to_u32())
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

fn unicode_to_mac_roman(c: u32) -> u32 {
    let Ok(u) = u16::try_from(c) else {
        return 0;
    };
    UNICODE_TO_MAC_ROMAN
        .iter()
        .position(|&m| m == u)
        .map_or(0, |index| (0x80 + index) as u32)
}

enum NameLookup {
    Absent,
    EmptyOrInvalid,
    Found(String),
}

/// Picks the best English (`0x0409`), language-0, or first matching record string for `id`,
/// filtering to `id` before indexing so a non-English, nonzero-language `NameId(16)` record that
/// decodes empty still rejects the face without falling back to `NameId(1)`.
fn pick_english_or_first(names: &Name<'_>, id: NameId) -> NameLookup {
    let mut best_rank = -1i8;
    let mut best_record = None;
    for (i, record) in names.name_record().iter().filter(|r| r.name_id() == id).enumerate() {
        let rank = match (i, record.language_id()) {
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
    let Ok(name_str) = record.string(names.string_data()) else {
        return NameLookup::EmptyOrInvalid;
    };
    let s: String = name_str.chars().collect();
    if s.is_empty() {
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

fn read_attributes(font: &FontRef<'_>) -> (FontWidth, FontStyle, FontWeight) {
    if let Ok(os2) = font.os2() {
        let width = width_from_width_class(os2.us_width_class());
        let fs_selection = os2.fs_selection();
        let style = if fs_selection.contains(SelectionFlags::ITALIC) {
            FontStyle::Italic
        } else if fs_selection.contains(SelectionFlags::OBLIQUE) {
            let angle = font.post().ok().map(|p| {
                let raw = -(p.italic_angle().to_f64() as f32);
                if raw == 0.0 { 0.0 } else { raw }
            });
            FontStyle::Oblique(angle)
        } else {
            FontStyle::Normal
        };
        let weight = FontWeight::new(f32::from(os2.us_weight_class()));
        (width, style, weight)
    } else if let Ok(head) = font.head() {
        read_head_attributes(&head)
    } else {
        (FontWidth::NORMAL, FontStyle::Normal, FontWeight::NORMAL)
    }
}

fn read_head_attributes(head: &Head<'_>) -> (FontWidth, FontStyle, FontWeight) {
    let mac = head.mac_style();
    let style = if mac.contains(MacStyle::ITALIC) {
        FontStyle::Italic
    } else {
        FontStyle::Normal
    };
    let weight = if mac.contains(MacStyle::BOLD) {
        FontWeight::BOLD
    } else {
        FontWeight::NORMAL
    };
    (FontWidth::NORMAL, style, weight)
}

fn read_axes(font: &FontRef<'_>) -> Option<Arc<[AxisInfo]>> {
    let fvar = font.fvar().ok()?;
    let axes = fvar.axes().ok()?;
    if axes.is_empty() {
        return None;
    }
    let out: Vec<AxisInfo> = axes
        .iter()
        .map(|a| AxisInfo {
            tag: a.axis_tag().to_be_bytes(),
            min: a.min_value().to_f64() as f32,
            default: a.default_value().to_f64() as f32,
            max: a.max_value().to_f64() as f32,
        })
        .collect();
    Some(Arc::from(out))
}

fn has_color_table(font: &FontRef<'_>) -> bool {
    COLOR_TAGS.iter().any(|&tag| font.table_data(tag).is_some())
}

fn resolve_family_name(font: &FontRef<'_>, override_name: Option<&str>) -> Option<String> {
    if let Some(name) = override_name {
        return (!name.is_empty()).then(|| name.to_owned());
    }
    let name_table = font.name().ok()?;
    match pick_english_or_first(&name_table, NameId::TYPOGRAPHIC_FAMILY_NAME) {
        NameLookup::Found(s) => Some(s),
        NameLookup::EmptyOrInvalid => None,
        NameLookup::Absent => match pick_english_or_first(&name_table, NameId::FAMILY_NAME) {
            NameLookup::Found(s) => Some(s),
            NameLookup::Absent | NameLookup::EmptyOrInvalid => None,
        },
    }
}

/// One scanned face ready for insertion into [`super::FontCollection`].
pub(crate) struct ScannedFace {
    pub(crate) family_name: String,
    pub(crate) face: FaceInfo,
}

fn scan_single_face(
    font: &FontRef<'_>,
    blob: &FontBlob,
    index: u32,
    source_id: SourceId,
    override_info: Option<&FontInfoOverride>,
) -> Option<ScannedFace> {
    if font.table_data(HVGL_TAG).is_some() {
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
pub(crate) fn scan_blob(
    blob: &FontBlob,
    source_id: SourceId,
    override_info: Option<&FontInfoOverride>,
) -> Vec<ScannedFace> {
    let Ok(file) = FileRef::new(blob.data()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match file {
        FileRef::Font(font) => {
            if let Some(scanned) = scan_single_face(&font, blob, 0, source_id, override_info) {
                out.push(scanned);
            }
        }
        FileRef::Collection(col) => {
            for i in 0..col.len() {
                if let Ok(font) = col.get(i)
                    && let Some(scanned) = scan_single_face(&font, blob, i, source_id, override_info)
                {
                    out.push(scanned);
                }
            }
        }
    }
    out
}

/// Probes `(family_name, width, style, native_weight)` for every registerable face in `data`.
pub(crate) fn probe_faces_meta(data: &[u8]) -> Option<Vec<(String, FontWidth, FontStyle, FontWeight)>> {
    let file = FileRef::new(data).ok()?;
    let mut out = Vec::new();
    for face in file.fonts().flatten() {
        if face.table_data(HVGL_TAG).is_some() {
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
pub(crate) fn probe_single_face_meta(data: &[u8]) -> Option<Option<(String, FontWeight)>> {
    let file = FileRef::new(data).ok()?;
    let mut first: Option<(String, FontWeight)> = None;
    for face in file.fonts().flatten() {
        if face.table_data(HVGL_TAG).is_some() {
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