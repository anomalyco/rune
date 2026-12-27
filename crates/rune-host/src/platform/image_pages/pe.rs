//! Safe, checked PE header parser for Windows `platform::image_pages`.
//!
//! Operates strictly on a bounded byte slice with checked arithmetic so malformed headers or
//! 32-bit `usize` builds can never wrap offsets or read out of bounds.

use super::Runs;

pub(super) const PAGE: usize = 4096;
/// PE/COFF section characteristic flags (`IMAGE_SECTION_HEADER::Characteristics`).
const IMAGE_SCN_MEM_DISCARDABLE: u32 = 0x0200_0000;
const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;
const IMAGE_SCN_MEM_WRITE: u32 = 0x8000_0000;
/// `OptionalHeader.SizeOfImage` occupies bytes `56..60` in both PE32 and PE32+.
const OPTIONAL_HEADER_MIN_SIZE: usize = 60;

pub(super) struct ParsedPe {
    pub(super) stamp: u32,
    pub(super) size: u32,
    pub(super) pages: u32,
    pub(super) sections: Runs,
}

/// Parses a mapped PE image header slice, validating the DOS `"MZ"` magic, `"PE\0\0"` signature,
/// optional-header length, section-table bounds, and readable non-writable non-discardable
/// `.text`/`.rdata` sections.
pub(super) fn parse_pe_header(header: &[u8]) -> Option<ParsedPe> {
    if header.get(0..2) != Some(b"MZ") {
        return None;
    }
    let u16_at = |off: usize| -> Option<u16> {
        let end = off.checked_add(2)?;
        let bytes: [u8; 2] = header.get(off..end)?.try_into().ok()?;
        Some(u16::from_le_bytes(bytes))
    };
    let u32_at = |off: usize| -> Option<u32> {
        let end = off.checked_add(4)?;
        let bytes: [u8; 4] = header.get(off..end)?.try_into().ok()?;
        Some(u32::from_le_bytes(bytes))
    };

    let pe = usize::try_from(u32_at(0x3c)?).ok()?;
    let opt_start = pe.checked_add(24)?;
    if opt_start.checked_add(OPTIONAL_HEADER_MIN_SIZE)? > header.len()
        || u32_at(pe)? != u32::from_le_bytes(*b"PE\0\0")
    {
        return None;
    }
    let count = usize::from(u16_at(pe.checked_add(6)?)?);
    let stamp = u32_at(pe.checked_add(8)?)?;
    let optional = usize::from(u16_at(pe.checked_add(20)?)?);
    if optional < OPTIONAL_HEADER_MIN_SIZE {
        return None;
    }
    let table = opt_start.checked_add(optional)?;
    let table_bytes = count.checked_mul(40)?;
    if table.checked_add(table_bytes)? > header.len() {
        return None;
    }
    let size = u32_at(opt_start.checked_add(56)?)?;
    let img_pages = size / PAGE as u32;
    let mut sections = Runs::new();
    for i in 0..count {
        let at = i.checked_mul(40).and_then(|off| table.checked_add(off))?;
        let name = header.get(at..at.checked_add(8)?)?;
        if !name.starts_with(b".text\0") && !name.starts_with(b".rdata\0") {
            continue;
        }
        let flags = u32_at(at.checked_add(36)?)?;
        if flags & IMAGE_SCN_MEM_READ == 0
            || flags & (IMAGE_SCN_MEM_WRITE | IMAGE_SCN_MEM_DISCARDABLE) != 0
        {
            continue;
        }
        let vsize = u32_at(at.checked_add(8)?)?;
        let rva = u32_at(at.checked_add(12)?)?;
        if vsize == 0 {
            continue;
        }
        let first = rva / PAGE as u32;
        let Some(pages) = (rva % PAGE as u32)
            .checked_add(vsize)
            .map(|n| n.div_ceil(PAGE as u32))
        else {
            continue;
        };
        if pages > 0 && first.checked_add(pages).is_some_and(|end| end <= img_pages) {
            sections.push((first, pages));
        }
    }
    Some(ParsedPe {
        stamp,
        size,
        pages: img_pages,
        sections,
    })
}
