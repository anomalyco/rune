use alloc::string::String;
use core::fmt::{self, Write as _};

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
    pub const WWS_FAMILY: u16 = 21;
    pub const WWS_SUBFAMILY: u16 = 22;
}

const PLATFORM_UNICODE: u16 = 0;
const PLATFORM_MACINTOSH: u16 = 1;
const PLATFORM_WINDOWS: u16 = 3;
const WIN_EN_US: u16 = 0x0409;
const WIN_PRIMARY_LANG_MASK: u16 = 0x03FF;
const WIN_PRIMARY_EN: u16 = 0x0009;
const BASE_LANG_TAG_ID: u16 = 0x8000;
const MAX_INLINE_LANGUAGE_LEN: usize = 30;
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
    lang_tags: &'a [u8],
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
        let lang_tags = if version == 1 {
            let lang_tag_count = u16_at(data, records_end).ok_or(err)? as usize;
            let lang_start = records_end.checked_add(2).ok_or(FontError::Overflow)?;
            let lang_len = lang_tag_count.checked_mul(4).ok_or(FontError::Overflow)?;
            let lang_end = lang_start
                .checked_add(lang_len)
                .ok_or(FontError::Overflow)?;
            if lang_end > data.len() || lang_end > storage_offset {
                return Err(err);
            }
            slice_at(data, lang_start, lang_len).ok_or(err)?
        } else {
            if records_end > storage_offset {
                return Err(err);
            }
            &[]
        };
        let records = slice_at(data, 6, records_len).ok_or(err)?;
        let storage = tail_at(data, storage_offset).ok_or(err)?;
        Ok(Self {
            version,
            count,
            records,
            lang_tags,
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

    /// Returns a zero-allocation iterator over localized strings matching `id`.
    #[inline]
    pub const fn localized_strings(&self, id: u16) -> LocalizedStrings<'a> {
        LocalizedStrings {
            name: *self,
            records: self.records(),
            id,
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
            10 | 1 if (rec.language_id & WIN_PRIMARY_LANG_MASK) == WIN_PRIMARY_EN => Some(65),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NameEncoding {
    Utf16Be,
    MacRoman,
}

fn record_encoding(rec: &NameRecord) -> Option<NameEncoding> {
    match rec.platform_id {
        PLATFORM_UNICODE => Some(NameEncoding::Utf16Be),
        PLATFORM_WINDOWS => match rec.encoding_id {
            0 | 1 | 10 => Some(NameEncoding::Utf16Be),
            _ => None,
        },
        PLATFORM_MACINTOSH if rec.encoding_id == 0 => Some(NameEncoding::MacRoman),
        _ => None,
    }
}

/// Zero-allocation iterator over the Unicode scalar values of a [`LocalizedString`].
#[derive(Clone, Debug)]
pub struct LocalizedChars<'a> {
    data: &'a [u8],
    encoding: Option<NameEncoding>,
    pos: usize,
}

impl LocalizedChars<'_> {
    #[inline]
    fn next_u16(&mut self) -> Option<u16> {
        let value = u16_at(self.data, self.pos)?;
        self.pos += 2;
        Some(value)
    }
}

impl Iterator for LocalizedChars<'_> {
    type Item = char;

    fn next(&mut self) -> Option<Self::Item> {
        match self.encoding? {
            NameEncoding::Utf16Be => {
                let c1 = self.next_u16()?;
                if (0xD800..0xDC00).contains(&c1) {
                    let Some(c2) = self.next_u16() else {
                        return Some(char::REPLACEMENT_CHARACTER);
                    };
                    if !(0xDC00..=0xDFFF).contains(&c2) {
                        self.pos -= 2;
                        return Some(char::REPLACEMENT_CHARACTER);
                    }
                    let cp = (u32::from(c1 & 0x03FF) << 10) + u32::from(c2 & 0x03FF) + 0x0001_0000;
                    Some(char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER))
                } else {
                    Some(char::from_u32(u32::from(c1)).unwrap_or(char::REPLACEMENT_CHARACTER))
                }
            }
            NameEncoding::MacRoman => {
                let &b = self.data.get(self.pos)?;
                self.pos += 1;
                Some(if b < 0x80 {
                    b as char
                } else {
                    MAC_ROMAN_HIGH[(b - 0x80) as usize]
                })
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Language {
    Inline {
        buf: [u8; MAX_INLINE_LANGUAGE_LEN],
        len: u8,
    },
    Static(&'static str),
}

impl Language {
    fn from_record(name: &Name<'_>, rec: &NameRecord) -> Option<Self> {
        if name.version == 1 && rec.language_id >= BASE_LANG_TAG_ID {
            let idx = (rec.language_id - BASE_LANG_TAG_ID) as usize;
            let base = idx.checked_mul(4)?;
            let len = u16_at(name.lang_tags, base)? as usize;
            let off = u16_at(name.lang_tags, base + 2)? as usize;
            let raw = slice_at(name.storage, off, len)?;
            let out_len = raw.len() / 2;
            if !raw.len().is_multiple_of(2) || out_len > MAX_INLINE_LANGUAGE_LEN {
                return None;
            }
            let mut buf = [0u8; MAX_INLINE_LANGUAGE_LEN];
            for (slot, pair) in buf.iter_mut().zip(raw.chunks_exact(2)) {
                let unit = u16::from_be_bytes([pair[0], pair[1]]);
                if unit > 0x7F {
                    return None;
                }
                *slot = unit as u8;
            }
            Some(Self::Inline {
                buf,
                len: out_len as u8,
            })
        } else {
            let tag = match rec.platform_id {
                PLATFORM_MACINTOSH => lookup_lang_tag(MAC_LANG_TAGS, rec.language_id)?,
                PLATFORM_WINDOWS => lookup_lang_tag(WIN_LANG_TAGS, rec.language_id)?,
                _ => return None,
            };
            Some(Self::Static(tag))
        }
    }

    fn as_str(&self) -> &str {
        match self {
            Self::Inline { buf, len } => {
                core::str::from_utf8(&buf[..usize::from(*len)]).unwrap_or_default()
            }
            Self::Static(tag) => tag,
        }
    }
}

/// Borrowed localized string from an OpenType `name` table.
#[derive(Clone, Copy, Debug)]
pub struct LocalizedString<'a> {
    record: NameRecord,
    language: Option<Language>,
    data: &'a [u8],
    encoding: Option<NameEncoding>,
}

impl<'a> LocalizedString<'a> {
    fn new(name: &Name<'a>, record: NameRecord) -> Self {
        let language = Language::from_record(name, &record);
        let raw = slice_at(name.storage, record.offset as usize, record.length as usize);
        let (data, encoding) = match (raw, record_encoding(&record)) {
            (Some(bytes), Some(enc)) => (bytes, Some(enc)),
            _ => (&[], None),
        };
        Self {
            record,
            language,
            data,
            encoding,
        }
    }

    /// Returns the underlying [`NameRecord`].
    #[inline]
    pub const fn record(&self) -> NameRecord {
        self.record
    }

    /// Returns the BCP-47 language tag for this record, when known.
    #[inline]
    pub fn language(&self) -> Option<&str> {
        self.language.as_ref().map(Language::as_str)
    }

    /// Returns a zero-allocation iterator over the decoded characters of this string.
    #[inline]
    pub const fn chars(&self) -> LocalizedChars<'a> {
        LocalizedChars {
            data: self.data,
            encoding: self.encoding,
            pos: 0,
        }
    }
}

impl fmt::Display for LocalizedString<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for ch in self.chars() {
            f.write_char(ch)?;
        }
        Ok(())
    }
}

/// Zero-allocation iterator over [`LocalizedString`] records for a single `name_id`.
#[derive(Clone, Debug)]
pub struct LocalizedStrings<'a> {
    name: Name<'a>,
    records: NameRecordIter<'a>,
    id: u16,
}

impl<'a> LocalizedStrings<'a> {
    /// Returns the `name` identifier filtered by this iterator.
    #[inline]
    pub const fn id(&self) -> u16 {
        self.id
    }

    /// Returns the preferred English string or the first matching record:
    /// `"en-US"` / Windows `0x0409` > `"en"` / Windows `& 0x03FF == 0x0009` / Mac `0` >
    /// bare Unicode > record `0`.
    pub fn english_or_first(self) -> Option<LocalizedString<'a>> {
        let is_v1 = self.name.version == 1;
        let mut best_rank: i8 = -1;
        let mut best: Option<LocalizedString<'a>> = None;
        for (i, string) in self.enumerate() {
            let rec = string.record;
            let is_lang_tag = is_v1 && rec.language_id >= BASE_LANG_TAG_ID;
            let lang = string.language();
            let rank = if lang == Some("en-US")
                || (!is_lang_tag
                    && rec.platform_id == PLATFORM_WINDOWS
                    && rec.language_id == WIN_EN_US)
            {
                return Some(string);
            } else if lang == Some("en")
                || (!is_lang_tag
                    && rec.platform_id == PLATFORM_WINDOWS
                    && (rec.language_id & WIN_PRIMARY_LANG_MASK) == WIN_PRIMARY_EN)
                || (!is_lang_tag && rec.platform_id == PLATFORM_MACINTOSH && rec.language_id == 0)
            {
                2
            } else if lang.is_none()
                && (rec.platform_id == PLATFORM_UNICODE
                    || (!is_lang_tag
                        && !matches!(rec.platform_id, PLATFORM_WINDOWS | PLATFORM_MACINTOSH)))
            {
                1
            } else if i == 0 {
                0
            } else {
                continue;
            };
            if rank > best_rank {
                best_rank = rank;
                best = Some(string);
            }
        }
        best
    }
}

impl<'a> Iterator for LocalizedStrings<'a> {
    type Item = LocalizedString<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        for rec in self.records.by_ref() {
            if rec.name_id == self.id {
                return Some(LocalizedString::new(&self.name, rec));
            }
        }
        None
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, self.records.size_hint().1)
    }
}

fn lookup_lang_tag(table: &[(u16, &'static str)], id: u16) -> Option<&'static str> {
    table
        .binary_search_by_key(&id, |&(key, _)| key)
        .ok()
        .map(|idx| table[idx].1)
}

#[rustfmt::skip]
const MAC_LANG_TAGS: &[(u16, &str)] = &[
    (0, "en"), (1, "fr"), (2, "de"), (3, "it"), (4, "nl"), (5, "sv"), (6, "es"), (7, "da"),
    (8, "pt"), (9, "nb"), (10, "he"), (11, "ja"), (12, "ar"), (13, "fi"), (14, "el"), (15, "is"),
    (16, "mt"), (17, "tr"), (18, "hr"), (19, "zh-Hant"), (20, "ur"), (21, "hi"), (22, "th"),
    (23, "ko"), (24, "lt"), (25, "pl"), (26, "hu"), (27, "et"), (28, "lv"), (29, "se"), (30, "fo"),
    (31, "fa"), (32, "ru"), (33, "zh-Hans"), (34, "nl"), (35, "ga"), (36, "sq"), (37, "ro"),
    (38, "cs"), (39, "sk"), (40, "sl"), (41, "yi"), (42, "sr"), (43, "mk"), (44, "bg"), (45, "uk"),
    (46, "be"), (47, "uz"), (48, "kk"), (49, "az-Cyrl"), (50, "az-Arab"), (51, "hy"), (52, "ka"),
    (53, "mo"), (54, "ky"), (55, "tg"), (56, "tk"), (57, "mn-Mong"), (58, "mn-Cyrl"), (59, "ps"),
    (60, "ku"), (61, "ks"), (62, "sd"), (63, "bo"), (64, "ne"), (65, "sa"), (66, "mr"), (67, "bn"),
    (68, "as"), (69, "gu"), (70, "pa"), (71, "or"), (72, "ml"), (73, "kn"), (74, "ta"), (75, "te"),
    (76, "si"), (77, "my"), (78, "km"), (79, "lo"), (80, "vi"), (81, "id"), (82, "tl"),
    (83, "ms-Latn"), (84, "ms-Arab"), (85, "am"), (86, "ti"), (87, "om"), (88, "so"), (89, "sw"),
    (90, "rw"), (91, "rn"), (92, "ny"), (93, "mg"), (94, "eo"), (128, "cy"), (129, "eu"),
    (130, "ca"), (131, "la"), (132, "qu"), (133, "gn"), (134, "ay"), (135, "tt"), (136, "ug"),
    (137, "dz"), (138, "jv-Latn"), (139, "su-Latn"), (140, "gl"), (141, "af"), (142, "br"),
    (143, "iu"), (144, "gd"), (145, "gv"), (146, "ga"), (147, "to"), (148, "el"), (149, "kl"),
    (150, "az-Latn"), (151, "nn"),
];

#[rustfmt::skip]
const WIN_LANG_TAGS: &[(u16, &str)] = &[
    (0x0401, "ar-SA"), (0x0402, "bg-BG"), (0x0403, "ca-ES"), (0x0404, "zh-TW"), (0x0405, "cs-CZ"),
    (0x0406, "da-DK"), (0x0407, "de-DE"), (0x0408, "el-GR"), (0x0409, "en-US"),
    (0x040A, "es-ES_tradnl"), (0x040B, "fi-FI"), (0x040C, "fr-FR"), (0x040D, "he-IL"),
    (0x040E, "hu-HU"), (0x040F, "is-IS"), (0x0410, "it-IT"), (0x0411, "ja-JP"), (0x0412, "ko-KR"),
    (0x0413, "nl-NL"), (0x0414, "nb-NO"), (0x0415, "pl-PL"), (0x0416, "pt-BR"), (0x0417, "rm-CH"),
    (0x0418, "ro-RO"), (0x0419, "ru-RU"), (0x041A, "hr-HR"), (0x041B, "sk-SK"), (0x041C, "sq-AL"),
    (0x041D, "sv-SE"), (0x041E, "th-TH"), (0x041F, "tr-TR"), (0x0420, "ur-PK"), (0x0421, "id-ID"),
    (0x0422, "uk-UA"), (0x0423, "be-BY"), (0x0424, "sl-SI"), (0x0425, "et-EE"), (0x0426, "lv-LV"),
    (0x0427, "lt-LT"), (0x0428, "tg-Cyrl-TJ"), (0x0429, "fa-IR"), (0x042A, "vi-VN"),
    (0x042B, "hy-AM"), (0x042C, "az-Latn-AZ"), (0x042D, "eu-ES"), (0x042E, "hsb-DE"),
    (0x042F, "mk-MK"), (0x0432, "tn-ZA"), (0x0434, "xh-ZA"), (0x0435, "zu-ZA"), (0x0436, "af-ZA"),
    (0x0437, "ka-GE"), (0x0438, "fo-FO"), (0x0439, "hi-IN"), (0x043A, "mt-MT"), (0x043B, "se-NO"),
    (0x043E, "ms-MY"), (0x043F, "kk-KZ"), (0x0440, "ky-KG"), (0x0441, "sw-KE"), (0x0442, "tk-TM"),
    (0x0443, "uz-Latn-UZ"), (0x0444, "tt-RU"), (0x0445, "bn-IN"), (0x0446, "pa-IN"),
    (0x0447, "gu-IN"), (0x0448, "or-IN"), (0x0449, "ta-IN"), (0x044A, "te-IN"), (0x044B, "kn-IN"),
    (0x044C, "ml-IN"), (0x044D, "as-IN"), (0x044E, "mr-IN"), (0x044F, "sa-IN"),
    (0x0450, "mn-Cyrl"), (0x0451, "bo-CN"), (0x0452, "cy-GB"), (0x0453, "km-KH"),
    (0x0454, "lo-LA"), (0x0456, "gl-ES"), (0x0457, "kok-IN"), (0x045A, "syr-SY"),
    (0x045B, "si-LK"), (0x045D, "iu-Cans-CA"), (0x045E, "am-ET"), (0x0461, "ne-NP"),
    (0x0462, "fy-NL"), (0x0463, "ps-AF"), (0x0464, "fil-PH"), (0x0465, "dv-MV"),
    (0x0468, "ha-Latn-NG"), (0x046A, "yo-NG"), (0x046B, "quz-BO"), (0x046C, "nso-ZA"),
    (0x046D, "ba-RU"), (0x046E, "lb-LU"), (0x046F, "kl-GL"), (0x0470, "ig-NG"), (0x0478, "ii-CN"),
    (0x047A, "arn-CL"), (0x047C, "moh-CA"), (0x047E, "br-FR"), (0x0480, "ug-CN"),
    (0x0481, "mi-NZ"), (0x0482, "oc-FR"), (0x0483, "co-FR"), (0x0484, "gsw-FR"),
    (0x0485, "sah-RU"), (0x0486, "qut-GT"), (0x0487, "rw-RW"), (0x0488, "wo-SN"),
    (0x048C, "prs-AF"), (0x0491, "gd-GB"), (0x0801, "ar-IQ"), (0x0804, "zh-Hans"),
    (0x0807, "de-CH"), (0x0809, "en-GB"), (0x080A, "es-MX"), (0x080C, "fr-BE"), (0x0810, "it-CH"),
    (0x0813, "nl-BE"), (0x0814, "nn-NO"), (0x0816, "pt-PT"), (0x081A, "sr-Latn-CS"),
    (0x081D, "sv-FI"), (0x082C, "az-Cyrl-AZ"), (0x082E, "dsb-DE"), (0x083B, "se-SE"),
    (0x083C, "ga-IE"), (0x083E, "ms-BN"), (0x0843, "uz-Cyrl-UZ"), (0x0845, "bn-BD"),
    (0x0850, "mn-Mong-CN"), (0x085D, "iu-Latn-CA"), (0x085F, "tzm-Latn-DZ"), (0x086B, "quz-EC"),
    (0x0C01, "ar-EG"), (0x0C04, "zh-Hant"), (0x0C07, "de-AT"), (0x0C09, "en-AU"),
    (0x0C0A, "es-ES"), (0x0C0C, "fr-CA"), (0x0C1A, "sr-Cyrl-CS"), (0x0C3B, "se-FI"),
    (0x0C6B, "quz-PE"), (0x1001, "ar-LY"), (0x1004, "zh-SG"), (0x1007, "de-LU"), (0x1009, "en-CA"),
    (0x100A, "es-GT"), (0x100C, "fr-CH"), (0x101A, "hr-BA"), (0x103B, "smj-NO"), (0x1401, "ar-DZ"),
    (0x1404, "zh-MO"), (0x1407, "de-LI"), (0x1409, "en-NZ"), (0x140A, "es-CR"), (0x140C, "fr-LU"),
    (0x141A, "bs-Latn-BA"), (0x143B, "smj-SE"), (0x1801, "ar-MA"), (0x1809, "en-IE"),
    (0x180A, "es-PA"), (0x180C, "fr-MC"), (0x181A, "sr-Latn-BA"), (0x183B, "sma-NO"),
    (0x1C01, "ar-TN"), (0x1C09, "en-ZA"), (0x1C0A, "es-DO"), (0x1C1A, "sr-Cyrl-BA"),
    (0x1C3B, "sma-SE"), (0x2001, "ar-OM"), (0x2009, "en-JM"), (0x200A, "es-VE"),
    (0x201A, "bs-Cyrl-BA"), (0x203B, "sms-FI"), (0x2401, "ar-YE"), (0x2409, "en-029"),
    (0x240A, "es-CO"), (0x241A, "sr-Latn-RS"), (0x243B, "smn-FI"), (0x2801, "ar-SY"),
    (0x2809, "en-BZ"), (0x280A, "es-PE"), (0x281A, "sr-Cyrl-RS"), (0x2C01, "ar-JO"),
    (0x2C09, "en-TT"), (0x2C0A, "es-AR"), (0x2C1A, "sr-Latn-ME"), (0x3001, "ar-LB"),
    (0x3009, "en-ZW"), (0x300A, "es-EC"), (0x301A, "sr-Cyrl-ME"), (0x3401, "ar-KW"),
    (0x3409, "en-PH"), (0x340A, "es-CL"), (0x3801, "ar-AE"), (0x380A, "es-UY"), (0x3C01, "ar-BH"),
    (0x3C0A, "es-PY"), (0x4001, "ar-QA"), (0x4009, "en-IN"), (0x400A, "es-BO"), (0x4409, "en-MY"),
    (0x440A, "es-SV"), (0x4809, "en-SG"), (0x480A, "es-HN"), (0x4C0A, "es-NI"), (0x500A, "es-PR"),
    (0x540A, "es-US"),
];
