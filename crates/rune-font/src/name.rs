use alloc::string::String;

use crate::be::{slice_at, tags, tail_at, u16_at};
use crate::error::FontError;

/// Standard OpenType `name` record identifiers.
pub mod name_id {
    pub const COPYRIGHT: u16 = 0;
    pub const FAMILY: u16 = 1;
    pub const SUBFAMILY: u16 = 2;
    pub const UNIQUE_ID: u16 = 3;
    pub const FULL_NAME: u16 = 4;
    pub const VERSION: u16 = 5;
    pub const POSTSCRIPT_NAME: u16 = 6;
    pub const TYPO_FAMILY: u16 = 16;
    pub const TYPO_SUBFAMILY: u16 = 17;
}

const PLATFORM_UNICODE: u16 = 0;
const PLATFORM_MACINTOSH: u16 = 1;
const PLATFORM_WINDOWS: u16 = 3;
const WIN_EN_US: u16 = 0x0409;
const RECORD_LEN: usize = 12;

/// Single record inside an OpenType `name` table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NameRecord {
    pub platform_id: u16,
    pub encoding_id: u16,
    pub language_id: u16,
    pub name_id: u16,
    pub length: u16,
    pub offset: u16,
}

/// Iterator over [`NameRecord`] entries in a [`Name`] table.
#[derive(Clone, Debug)]
pub struct NameRecordIter<'a> {
    records: &'a [u8],
    index: usize,
    count: usize,
}

impl Iterator for NameRecordIter<'_> {
    type Item = NameRecord;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.count {
            return None;
        }
        let base = self.index * RECORD_LEN;
        let rec = NameRecord {
            platform_id: u16_at(self.records, base)?,
            encoding_id: u16_at(self.records, base + 2)?,
            language_id: u16_at(self.records, base + 4)?,
            name_id: u16_at(self.records, base + 6)?,
            length: u16_at(self.records, base + 8)?,
            offset: u16_at(self.records, base + 10)?,
        };
        self.index += 1;
        Some(rec)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.count.saturating_sub(self.index);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for NameRecordIter<'_> {}

/// Zero-copy `name` (naming) table reader supporting versions 0 and 1.
#[derive(Clone, Copy, Debug)]
pub struct Name<'a> {
    version: u16,
    count: u16,
    records: &'a [u8],
    storage: &'a [u8],
}

impl<'a> Name<'a> {
    /// Parses a `name` table (format 0 or 1).
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::NAME);
        if data.len() < 6 {
            return Err(err);
        }
        let version = u16_at(data, 0).ok_or(err)?;
        if version != 0 && version != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let count = u16_at(data, 2).ok_or(err)?;
        let storage_offset = u16_at(data, 4).ok_or(err)? as usize;
        let records_len = (count as usize)
            .checked_mul(RECORD_LEN)
            .ok_or(FontError::Overflow)?;
        let records_end = 6usize.checked_add(records_len).ok_or(FontError::Overflow)?;
        if version == 1 {
            let lang_tag_count = u16_at(data, records_end).ok_or(err)? as usize;
            let lang_end = records_end
                .checked_add(2)
                .and_then(|n| n.checked_add(lang_tag_count.checked_mul(4)?))
                .ok_or(FontError::Overflow)?;
            if lang_end > data.len() || lang_end > storage_offset {
                return Err(err);
            }
        }
        if records_end > storage_offset {
            return Err(err);
        }
        let records = slice_at(data, 6, records_len).ok_or(err)?;
        let storage = tail_at(data, storage_offset).ok_or(err)?;
        Ok(Self {
            version,
            count,
            records,
            storage,
        })
    }

    /// Returns the `name` table version (`0` or `1`).
    #[inline]
    pub const fn version(&self) -> u16 {
        self.version
    }

    /// Returns the number of name records.
    #[inline]
    pub const fn count(&self) -> u16 {
        self.count
    }

    /// Iterates over all name records.
    #[inline]
    pub const fn records(&self) -> NameRecordIter<'a> {
        NameRecordIter {
            records: self.records,
            index: 0,
            count: self.count as usize,
        }
    }

    /// Decodes a single [`NameRecord`] into a UTF-8 `String` (UTF-16BE or MacRoman).
    pub fn decode_record(&self, rec: &NameRecord) -> Option<String> {
        let raw = slice_at(self.storage, rec.offset as usize, rec.length as usize)?;
        match rec.platform_id {
            PLATFORM_UNICODE => decode_utf16_be(raw),
            PLATFORM_WINDOWS => match rec.encoding_id {
                0 | 1 | 10 => decode_utf16_be(raw),
                _ => None,
            },
            PLATFORM_MACINTOSH if rec.encoding_id == 0 => decode_mac_roman(raw),
            _ => None,
        }
    }

    /// Returns the highest-priority decoded string for `name_id` (preferring Windows en-US,
    /// Unicode, and MacRoman English).
    pub fn get(&self, id: u16) -> Option<String> {
        let mut best: Option<(u8, String)> = None;
        for rec in self.records() {
            if rec.name_id != id {
                continue;
            }
            let Some(rank) = record_rank(&rec) else {
                continue;
            };
            if best.as_ref().is_some_and(|(best_rank, _)| rank <= *best_rank) {
                continue;
            }
            let Some(decoded) = self.decode_record(&rec) else {
                continue;
            };
            best = Some((rank, decoded));
            if rank == 100 {
                break;
            }
        }
        best.map(|(_, s)| s)
    }

    /// Returns the first decodable string matching both `name_id` and `platform_id`.
    pub fn get_by_platform(&self, id: u16, platform_id: u16) -> Option<String> {
        for rec in self.records() {
            if rec.name_id == id
                && rec.platform_id == platform_id
                && let Some(s) = self.decode_record(&rec)
            {
                return Some(s);
            }
        }
        None
    }

    /// Returns `name_id = 1` (font family name).
    pub fn family_name(&self) -> Option<String> {
        self.get(name_id::FAMILY)
    }

    /// Returns `name_id = 2` (font subfamily name).
    pub fn subfamily_name(&self) -> Option<String> {
        self.get(name_id::SUBFAMILY)
    }

    /// Returns `name_id = 4` (full font name).
    pub fn full_name(&self) -> Option<String> {
        self.get(name_id::FULL_NAME)
    }

    /// Returns `name_id = 6` (PostScript name).
    pub fn postscript_name(&self) -> Option<String> {
        self.get(name_id::POSTSCRIPT_NAME)
    }

    /// Returns `name_id = 16` (typographic family name).
    pub fn typo_family_name(&self) -> Option<String> {
        self.get(name_id::TYPO_FAMILY)
    }

    /// Returns `name_id = 17` (typographic subfamily name).
    pub fn typo_subfamily_name(&self) -> Option<String> {
        self.get(name_id::TYPO_SUBFAMILY)
    }
}

fn record_rank(rec: &NameRecord) -> Option<u8> {
    match rec.platform_id {
        PLATFORM_WINDOWS => match rec.encoding_id {
            10 if rec.language_id == WIN_EN_US => Some(100),
            1 if rec.language_id == WIN_EN_US => Some(95),
            10 | 1 if (rec.language_id & 0x03FF) == 0x0009 => Some(65),
            10 | 1 => Some(45),
            0 if rec.language_id == WIN_EN_US => Some(35),
            0 => Some(25),
            _ => None,
        },
        PLATFORM_UNICODE => Some(if rec.language_id == 0 { 85 } else { 75 }),
        PLATFORM_MACINTOSH if rec.encoding_id == 0 => {
            Some(if rec.language_id == 0 { 70 } else { 30 })
        }
        _ => None,
    }
}

fn decode_utf16_be(raw: &[u8]) -> Option<String> {
    if !raw.len().is_multiple_of(2) {
        return None;
    }
    let mut out = String::new();
    out.try_reserve(raw.len() / 2).ok()?;
    let units = raw
        .chunks_exact(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]));
    for decoded in char::decode_utf16(units) {
        out.push(decoded.unwrap_or(char::REPLACEMENT_CHARACTER));
    }
    Some(out)
}

fn decode_mac_roman(raw: &[u8]) -> Option<String> {
    let mut out = String::new();
    out.try_reserve(raw.len()).ok()?;
    for &b in raw {
        if b < 0x80 {
            out.push(b as char);
        } else {
            out.push(MAC_ROMAN_HIGH[(b - 0x80) as usize]);
        }
    }
    Some(out)
}

/// Unicode mapping for MacRoman bytes `0x80..=0xFF`.
pub(crate) const MAC_ROMAN_HIGH: [char; 128] = [
    '\u{00C4}', '\u{00C5}', '\u{00C7}', '\u{00C9}', '\u{00D1}', '\u{00D6}', '\u{00DC}', '\u{00E1}',
    '\u{00E0}', '\u{00E2}', '\u{00E4}', '\u{00E3}', '\u{00E5}', '\u{00E7}', '\u{00E9}', '\u{00E8}',
    '\u{00EA}', '\u{00EB}', '\u{00ED}', '\u{00EC}', '\u{00EE}', '\u{00EF}', '\u{00F1}', '\u{00F3}',
    '\u{00F2}', '\u{00F4}', '\u{00F6}', '\u{00F5}', '\u{00FA}', '\u{00F9}', '\u{00FB}', '\u{00FC}',
    '\u{2020}', '\u{00B0}', '\u{00A2}', '\u{00A3}', '\u{00A7}', '\u{2022}', '\u{00B6}', '\u{00DF}',
    '\u{00AE}', '\u{00A9}', '\u{2122}', '\u{00B4}', '\u{00A8}', '\u{2260}', '\u{00C6}', '\u{00D8}',
    '\u{221E}', '\u{00B1}', '\u{2264}', '\u{2265}', '\u{00A5}', '\u{00B5}', '\u{2202}', '\u{2211}',
    '\u{220F}', '\u{03C0}', '\u{222B}', '\u{00AA}', '\u{00BA}', '\u{03A9}', '\u{00E6}', '\u{00F8}',
    '\u{00BF}', '\u{00A1}', '\u{00AC}', '\u{221A}', '\u{0192}', '\u{2248}', '\u{2206}', '\u{00AB}',
    '\u{00BB}', '\u{2026}', '\u{00A0}', '\u{00C0}', '\u{00C3}', '\u{00D5}', '\u{0152}', '\u{0153}',
    '\u{2013}', '\u{2014}', '\u{201C}', '\u{201D}', '\u{2018}', '\u{2019}', '\u{00F7}', '\u{25CA}',
    '\u{00FF}', '\u{0178}', '\u{2044}', '\u{20AC}', '\u{2039}', '\u{203A}', '\u{FB01}', '\u{FB02}',
    '\u{2021}', '\u{00B7}', '\u{201A}', '\u{201E}', '\u{2030}', '\u{00C2}', '\u{00CA}', '\u{00C1}',
    '\u{00CB}', '\u{00C8}', '\u{00CD}', '\u{00CE}', '\u{00CF}', '\u{00CC}', '\u{00D3}', '\u{00D4}',
    '\u{F8FF}', '\u{00D2}', '\u{00DA}', '\u{00DB}', '\u{00D9}', '\u{0131}', '\u{02C6}', '\u{02DC}',
    '\u{00AF}', '\u{02D8}', '\u{02D9}', '\u{02DA}', '\u{00B8}', '\u{02DD}', '\u{02DB}', '\u{02C7}',
];