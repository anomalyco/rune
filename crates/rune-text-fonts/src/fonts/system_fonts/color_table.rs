//! SFNT and TrueType collection colour glyph table (`COLR`, `CBDT`, `sbix`) detection.

use crate::fonts::collection::{FamilyId, FontCollection as Collection};

const COLOR_TABLES: [[u8; 4]; 3] = [*b"COLR", *b"CBDT", *b"sbix"];

/// Whether the SFNT table directory at the current position of `r` has a colour glyph table
/// (`COLR`, `CBDT` or `sbix`, the formats `glyph_emit` draws in colour).
fn sfnt_has_color_table(r: &mut impl std::io::Read) -> bool {
    let mut header = [0u8; 12];
    if r.read_exact(&mut header).is_err() {
        return false;
    }
    if !matches!(&header[..4], [0, 1, 0, 0] | b"OTTO" | b"true" | b"typ1") {
        return false;
    }
    let num_tables = u16::from_be_bytes([header[4], header[5]]) as usize;
    if num_tables == 0 || num_tables > 1024 {
        return false;
    }
    let mut records = vec![0u8; num_tables * 16];
    if r.read_exact(&mut records).is_err() {
        return false;
    }
    records.as_chunks::<16>().0.iter().any(|rec| COLOR_TABLES.iter().any(|tag| &rec[..4] == tag))
}

/// Whether face `index` (or any face when `None`) of an SFNT or TrueType collection stream has a
/// colour glyph table (`COLR`, `CBDT` or `sbix`). Reads only the table directory header(s).
pub fn reader_has_color_table(r: &mut (impl std::io::Read + std::io::Seek), index: Option<u32>) -> bool {
    use std::io::SeekFrom;
    let mut magic = [0u8; 4];
    if r.read_exact(&mut magic).is_err() {
        return false;
    }
    if &magic == b"ttcf" {
        let mut ttc = [0u8; 8];
        if r.read_exact(&mut ttc).is_err() {
            return false;
        }
        let num_fonts = u32::from_be_bytes([ttc[4], ttc[5], ttc[6], ttc[7]]);
        let range = match index {
            Some(i) if i < num_fonts => i..i + 1,
            Some(_) => return false,
            None => 0..num_fonts.min(64),
        };
        for i in range {
            let mut off = [0u8; 4];
            if r.seek(SeekFrom::Start(12 + u64::from(i) * 4)).is_err() || r.read_exact(&mut off).is_err() {
                return false;
            }
            if r.seek(SeekFrom::Start(u64::from(u32::from_be_bytes(off)))).is_ok() && sfnt_has_color_table(r) {
                return true;
            }
        }
        return false;
    }
    index.unwrap_or(0) == 0 && r.seek(SeekFrom::Start(0)).is_ok() && sfnt_has_color_table(r)
}

/// Whether family `id`'s first face has a colour glyph table (`COLR`, `CBDT` or `sbix`).
pub fn family_has_color_table(collection: &Collection, id: FamilyId) -> bool {
    let Some(family) = collection.family(id) else { return false };
    family.fonts().first().is_some_and(|font| font.is_color())
}

/// First family in `collection`'s `GenericFamily::Emoji` list whose font data has a colour glyph
/// table (`COLR`, `CBDT` or `sbix`).
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
pub fn first_color_emoji_family(collection: &Collection) -> Option<(FamilyId, String)> {
    for id in collection.generic_families(crate::fonts::locale::GenericFamily::Emoji) {
        if family_has_color_table(collection, id)
            && let Some(name) = collection.family_name(id)
        {
            return Some((id, name.to_string()));
        }
    }
    None
}
