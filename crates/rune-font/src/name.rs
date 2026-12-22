use alloc::string::String;
use alloc::vec::Vec;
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

    fn record_bytes(&self, rec: &NameRecord) -> Option<(&'a [u8], NameEncoding)> {
        let enc = record_encoding(rec)?;
        let raw = slice_at(self.storage, rec.offset as usize, rec.length as usize)?;
        if enc == NameEncoding::Utf16Be && !raw.len().is_multiple_of(2) {
            return None;
        }
        Some((raw, enc))
    }

    /// Decodes a single [`NameRecord`] into a UTF-8 `String` (UTF-16BE or MacRoman).
    pub fn decode_record(&self, rec: &NameRecord) -> Option<String> {
        let (raw, enc) = self.record_bytes(rec)?;
        decode_bytes(raw, enc)
    }

    /// Returns the highest-priority decoded string for `name_id` (preferring Windows en-US,
    /// Unicode, and MacRoman English).
    pub fn get(&self, id: u16) -> Option<String> {
        let mut best: Option<(u8, &'a [u8], NameEncoding)> = None;
        for rec in self.records() {
            if rec.name_id != id {
                continue;
            }
            let Some(rank) = record_rank(&rec) else {
                continue;
            };
            if best.is_some_and(|(best_rank, _, _)| rank <= best_rank) {
                continue;
            }
            let Some((raw, enc)) = self.record_bytes(&rec) else {
                continue;
            };
            best = Some((rank, raw, enc));
            if rank == 100 {
                break;
            }
        }
        let (_, raw, enc) = best?;
        decode_bytes(raw, enc)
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

fn decode_bytes(raw: &[u8], enc: NameEncoding) -> Option<String> {
    match enc {
        NameEncoding::Utf16Be => decode_utf16_be(raw),
        NameEncoding::MacRoman => decode_mac_roman(raw),
    }
}

fn decode_utf16_be(raw: &[u8]) -> Option<String> {
    if !raw.len().is_multiple_of(2) {
        return None;
    }
    let mut buf = Vec::new();
    buf.try_reserve(raw.len() / 2).ok()?;
    // Fast path: four ASCII UTF-16BE units per word (high byte 0, low byte < 0x80).
    let (chunks, tail) = raw.as_chunks::<8>();
    let mut consumed = 0usize;
    for chunk in chunks {
        if (u64::from_be_bytes(*chunk) & 0xFF80_FF80_FF80_FF80) != 0 {
            break;
        }
        buf.extend_from_slice(&[chunk[1], chunk[3], chunk[5], chunk[7]]);
        consumed += 8;
    }
    if consumed == chunks.len() * 8 {
        for pair in tail.as_chunks::<2>().0 {
            if pair[0] != 0 || pair[1] >= 0x80 {
                break;
            }
            buf.push(pair[1]);
            consumed += 2;
        }
    }
    let mut out = String::from_utf8(buf).ok()?;
    if consumed < raw.len() {
        let units = raw[consumed..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_be_bytes(*pair));
        for decoded in char::decode_utf16(units) {
            out.push(decoded.unwrap_or(char::REPLACEMENT_CHARACTER));
        }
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
pub(crate) static MAC_ROMAN_HIGH: [char; 128] = [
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
    Deferred,
    Unknown,
    Inline {
        buf: [u8; MAX_INLINE_LANGUAGE_LEN],
        len: u8,
    },
}

impl Language {
    fn from_lang_tag(name: &Name<'_>, language_id: u16) -> Option<Self> {
        let idx = (language_id - BASE_LANG_TAG_ID) as usize;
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
    }
}

/// Borrowed localized string from an OpenType `name` table.
#[derive(Clone, Copy, Debug)]
pub struct LocalizedString<'a> {
    record: NameRecord,
    language: Language,
    data: &'a [u8],
    encoding: Option<NameEncoding>,
}

impl<'a> LocalizedString<'a> {
    fn new(name: &Name<'a>, record: NameRecord) -> Self {
        let language = if name.version == 1 && record.language_id >= BASE_LANG_TAG_ID {
            Language::from_lang_tag(name, record.language_id).unwrap_or(Language::Unknown)
        } else {
            Language::Deferred
        };
        let raw = slice_at(name.storage, record.offset as usize, record.length as usize);
        let (data, encoding) = match (raw, record_encoding(&record)) {
            (Some(bytes), Some(enc)) => (bytes, Some(enc)),
            _ => (&[] as &[u8], None),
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
        match &self.language {
            Language::Inline { buf, len } => core::str::from_utf8(&buf[..usize::from(*len)]).ok(),
            Language::Deferred => static_lang_tag(self.record.platform_id, self.record.language_id),
            Language::Unknown => None,
        }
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

    /// Returns the preferred English string or the first matching record, matching `skrifa`:
    /// exact `"en-US"` > exact `"en"` > unspecified language (`None`, e.g. bare Unicode) > first
    /// matching record.
    pub fn english_or_first(self) -> Option<LocalizedString<'a>> {
        let mut best_rank: i8 = -1;
        let mut best: Option<LocalizedString<'a>> = None;
        for (i, string) in self.enumerate() {
            let rank = match (i, string.language()) {
                (_, Some("en-US")) => return Some(string),
                (_, Some("en")) => 2,
                (_, None) => 1,
                (0, _) => 0,
                _ => continue,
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

#[inline]
fn static_lang_tag(platform_id: u16, language_id: u16) -> Option<&'static str> {
    match (platform_id, language_id) {
        (PLATFORM_WINDOWS, WIN_EN_US) => Some("en-US"),
        (PLATFORM_WINDOWS, id) => lookup_lang_tag(&WIN_LANG_TAGS, id),
        (PLATFORM_MACINTOSH, 0) => Some("en"),
        (PLATFORM_MACINTOSH, id) => lookup_lang_tag(&MAC_LANG_TAGS, id),
        _ => None,
    }
}

fn lookup_lang_tag(table: &[(u16, u16)], id: u16) -> Option<&'static str> {
    let idx = table.binary_search_by_key(&id, |&(key, _)| key).ok()?;
    let span = table[idx].1;
    let off = usize::from(span >> 4);
    let len = usize::from(span & 0xF);
    LANG_TAG_POOL.get(off..off + len)
}

// Substring-deduplicated ASCII BCP-47 pool (1255 B); spans pack `(offset << 4) | len`.
const LANG_TAG_POOL: &str = concat!(
    "es-ES_tradnltzm-Latn-DZaz-Cyrl-AZaz-Latn-AZbs-Cyrl-BAbs-Latn-BAha-Latn-NGiu-Cans-CAiu-Latn-C",
    "Amn-Mong-CNsr-Cyrl-BAsr-Cyrl-CSsr-Cyrl-MEsr-Cyrl-RSsr-Latn-BAsr-Latn-CSsr-Latn-MEsr-Latn-RSt",
    "g-Cyrl-TJuz-Cyrl-UZuz-Latn-UZaz-Arabjv-Latnmn-Cyrlms-Arabms-Latnsu-Latnzh-Hanszh-Hantarn-CLd",
    "sb-DEen-029fil-PHgsw-FRhsb-DEkok-INmoh-CAnso-ZAprs-AFqut-GTquz-BOquz-ECquz-PEsah-RUsma-NOsma",
    "-SEsmj-NOsmj-SEsmn-FIsms-FIsyr-SYaf-ZAam-ETar-AEar-BHar-DZar-EGar-IQar-JOar-KWar-LBar-LYar-M",
    "Aar-OMar-QAar-SAar-SYar-TNar-YEas-INba-RUbe-BYbg-BGbn-BDbn-INbo-CNbr-FRca-ESco-FRcs-CZcy-GBd",
    "a-DKde-ATde-CHde-DEde-LIde-LUdv-MVel-GRen-AUen-BZen-CAen-GBen-IEen-INen-JMen-MYen-NZen-PHen-",
    "SGen-TTen-USen-ZAen-ZWes-ARes-BOes-CLes-COes-CRes-DOes-ECes-GTes-HNes-MXes-NIes-PAes-PEes-PR",
    "es-PYes-SVes-USes-UYes-VEet-EEeu-ESfa-IRfi-FIfo-FOfr-BEfr-CAfr-CHfr-FRfr-LUfr-MCfy-NLga-IEgd",
    "-GBgl-ESgu-INhe-ILhi-INhr-BAhr-HRhu-HUhy-AMid-IDig-NGii-CNis-ISit-CHit-ITja-JPka-GEkk-KZkl-G",
    "Lkm-KHkn-INko-KRky-KGlb-LUlo-LAlt-LTlv-LVmi-NZmk-MKml-INmr-INms-BNms-MYmt-MTnb-NOne-NPnl-BEn",
    "l-NLnn-NOoc-FRor-INpa-INpl-PLps-AFpt-BRpt-PTrm-CHro-ROru-RUrw-RWsa-INse-FIse-NOse-SEsi-LKsk-",
    "SKsl-SIsq-ALsv-FIsv-SEsw-KEta-INte-INth-THtk-TMtn-ZAtr-TRtt-RUug-CNuk-UAur-PKvi-VNwo-SNxh-ZA",
    "yo-NGzh-MOzh-SGzh-TWzu-ZAaydzeogngvkskulamgmynyomsdtitltoyi",
);

#[rustfmt::skip]
const MAC_LANG_TAGS_DATA: [(u16, u16); 119] = [
    (0, 4498), (1, 12578), (2, 8898), (3, 14258), (4, 162), (5, 17858), (6, 2), (7, 8818),
    (8, 16738), (9, 15938), (10, 13458), (11, 14418), (12, 4306), (13, 4594), (14, 9378),
    (15, 14178), (16, 15858), (17, 98), (18, 13618), (19, 4199), (20, 18818), (21, 13538),
    (22, 18258), (23, 4882), (24, 178), (25, 16578), (26, 13778), (27, 12178), (28, 15298),
    (29, 17298), (30, 12498), (31, 12338), (32, 17058), (33, 4087), (34, 162), (35, 13138),
    (36, 17778), (37, 16978), (38, 8658), (39, 17618), (40, 17698), (41, 20050), (42, 1650),
    (43, 15458), (44, 8098), (45, 18738), (46, 8018), (47, 3090), (48, 14578), (49, 375),
    (50, 3415), (51, 13858), (52, 14498), (53, 4978), (54, 14978), (55, 2930), (56, 18338),
    (57, 1495), (58, 3639), (59, 16658), (60, 19730), (61, 19698), (62, 19922), (63, 8338),
    (64, 16018), (65, 5650), (66, 15618), (67, 8178), (68, 7858), (69, 13378), (70, 16498),
    (71, 16418), (72, 15538), (73, 14818), (74, 4290), (75, 18178), (76, 17538), (77, 19826),
    (78, 14738), (79, 15138), (80, 18898), (81, 13938), (82, 19986), (83, 3863), (84, 3751),
    (85, 6498), (86, 19954), (87, 19890), (88, 5090), (89, 4706), (90, 17138), (91, 4322),
    (92, 19858), (93, 19794), (94, 19602), (128, 8738), (129, 12258), (130, 8498), (131, 19762),
    (132, 5266), (133, 19634), (134, 19538), (135, 18578), (136, 18658), (137, 19570), (138, 3527),
    (139, 3975), (140, 13298), (141, 6418), (142, 8418), (143, 1170), (144, 13218), (145, 19666),
    (146, 13138), (147, 20018), (148, 9378), (149, 14658), (150, 535), (151, 16258),
];

#[rustfmt::skip]
const WIN_LANG_TAGS_DATA: [(u16, u16); 211] = [
    (0x0401, 7541), (0x0402, 8101), (0x0403, 8501), (0x0404, 19381), (0x0405, 8661), (0x0406, 8821),
    (0x0407, 9061), (0x0408, 9381), (0x0409, 10421), (0x040A, 12), (0x040B, 12421), (0x040C, 12821),
    (0x040D, 13461), (0x040E, 13781), (0x040F, 14181), (0x0410, 14341), (0x0411, 14421),
    (0x0412, 14901), (0x0413, 16181), (0x0414, 15941), (0x0415, 16581), (0x0416, 16741),
    (0x0417, 16901), (0x0418, 16981), (0x0419, 17061), (0x041A, 13701), (0x041B, 17621),
    (0x041C, 17781), (0x041D, 17941), (0x041E, 18261), (0x041F, 18501), (0x0420, 18821),
    (0x0421, 13941), (0x0422, 18741), (0x0423, 8021), (0x0424, 17701), (0x0425, 12181),
    (0x0426, 15301), (0x0427, 15221), (0x0428, 2938), (0x0429, 12341), (0x042A, 18901),
    (0x042B, 13861), (0x042C, 538), (0x042D, 12261), (0x042E, 4790), (0x042F, 15461),
    (0x0432, 18421), (0x0434, 19061), (0x0435, 19461), (0x0436, 6421), (0x0437, 14501),
    (0x0438, 12501), (0x0439, 13541), (0x043A, 15861), (0x043B, 17381), (0x043E, 15781),
    (0x043F, 14581), (0x0440, 14981), (0x0441, 18021), (0x0442, 18341), (0x0443, 3258),
    (0x0444, 18581), (0x0445, 8261), (0x0446, 16501), (0x0447, 13381), (0x0448, 16421),
    (0x0449, 18101), (0x044A, 18181), (0x044B, 14821), (0x044C, 15541), (0x044D, 7861),
    (0x044E, 15621), (0x044F, 17221), (0x0450, 3639), (0x0451, 8341), (0x0452, 8741),
    (0x0453, 14741), (0x0454, 15141), (0x0456, 13301), (0x0457, 4886), (0x045A, 6326),
    (0x045B, 17541), (0x045D, 1178), (0x045E, 6501), (0x0461, 16021), (0x0462, 13061),
    (0x0463, 16661), (0x0464, 4598), (0x0465, 9301), (0x0468, 1018), (0x046A, 19141),
    (0x046B, 5366), (0x046C, 5078), (0x046D, 7941), (0x046E, 15061), (0x046F, 14661),
    (0x0470, 14021), (0x0478, 14101), (0x047A, 4310), (0x047C, 4982), (0x047E, 8421),
    (0x0480, 18661), (0x0481, 15381), (0x0482, 16341), (0x0483, 8581), (0x0484, 4694),
    (0x0485, 5654), (0x0486, 5270), (0x0487, 17141), (0x0488, 18981), (0x048C, 5174),
    (0x0491, 13221), (0x0801, 6901), (0x0804, 4087), (0x0807, 8981), (0x0809, 9701),
    (0x080A, 11381), (0x080C, 12581), (0x0810, 14261), (0x0813, 16101), (0x0814, 16261),
    (0x0816, 16821), (0x081A, 2458), (0x081D, 17861), (0x082C, 378), (0x082E, 4406),
    (0x083B, 17461), (0x083C, 13141), (0x083E, 15701), (0x0843, 3098), (0x0845, 8181),
    (0x0850, 1498), (0x085D, 1338), (0x085F, 203), (0x086B, 5462), (0x0C01, 6821), (0x0C04, 4199),
    (0x0C07, 8901), (0x0C09, 9461), (0x0C0A, 5), (0x0C0C, 12661), (0x0C1A, 1818), (0x0C3B, 17301),
    (0x0C6B, 5558), (0x1001, 7221), (0x1004, 19301), (0x1007, 9221), (0x1009, 9621),
    (0x100A, 11221), (0x100C, 12741), (0x101A, 13621), (0x103B, 5942), (0x1401, 6741),
    (0x1404, 19221), (0x1407, 9141), (0x1409, 10101), (0x140A, 10981), (0x140C, 12901),
    (0x141A, 858), (0x143B, 6038), (0x1801, 7301), (0x1809, 9781), (0x180A, 11541), (0x180C, 12981),
    (0x181A, 2298), (0x183B, 5750), (0x1C01, 7701), (0x1C09, 10501), (0x1C0A, 11061),
    (0x1C1A, 1658), (0x1C3B, 5846), (0x2001, 7381), (0x2009, 9941), (0x200A, 12101), (0x201A, 698),
    (0x203B, 6230), (0x2401, 7781), (0x2409, 4502), (0x240A, 10901), (0x241A, 2778), (0x243B, 6134),
    (0x2801, 7621), (0x2809, 9541), (0x280A, 11621), (0x281A, 2138), (0x2C01, 6981),
    (0x2C09, 10341), (0x2C0A, 10661), (0x2C1A, 2618), (0x3001, 7141), (0x3009, 10581),
    (0x300A, 11141), (0x301A, 1978), (0x3401, 7061), (0x3409, 10181), (0x340A, 10821),
    (0x3801, 6581), (0x380A, 12021), (0x3C01, 6661), (0x3C0A, 11781), (0x4001, 7461),
    (0x4009, 9861), (0x400A, 10741), (0x4409, 10021), (0x440A, 11861), (0x4809, 10261),
    (0x480A, 11301), (0x4C0A, 11461), (0x500A, 11701), (0x540A, 11941),
];

static MAC_LANG_TAGS: [(u16, u16); 119] = MAC_LANG_TAGS_DATA;
static WIN_LANG_TAGS: [(u16, u16); 211] = WIN_LANG_TAGS_DATA;

const _: () = {
    const fn check_lang_table(table: &[(u16, u16)]) {
        let mut i = 0;
        while i < table.len() {
            let (id, span) = table[i];
            assert!(i == 0 || table[i - 1].0 < id);
            assert!((span >> 4) as usize + (span & 0xF) as usize <= LANG_TAG_POOL.len());
            i += 1;
        }
    }
    assert!(LANG_TAG_POOL.is_ascii());
    check_lang_table(&MAC_LANG_TAGS_DATA);
    check_lang_table(&WIN_LANG_TAGS_DATA);
};

#[cfg(test)]
mod tests {
    use super::{MAC_LANG_TAGS, WIN_LANG_TAGS, lookup_lang_tag};

    #[test]
    fn packed_lang_tag_lookups() {
        assert_eq!(lookup_lang_tag(&MAC_LANG_TAGS, 0), Some("en"));
        assert_eq!(lookup_lang_tag(&MAC_LANG_TAGS, 4), Some("nl"));
        assert_eq!(lookup_lang_tag(&MAC_LANG_TAGS, 19), Some("zh-Hant"));
        assert_eq!(lookup_lang_tag(&MAC_LANG_TAGS, 33), Some("zh-Hans"));
        assert_eq!(lookup_lang_tag(&MAC_LANG_TAGS, 34), Some("nl"));
        assert_eq!(lookup_lang_tag(&MAC_LANG_TAGS, 95), None);
        assert_eq!(lookup_lang_tag(&MAC_LANG_TAGS, 128), Some("cy"));
        assert_eq!(lookup_lang_tag(&MAC_LANG_TAGS, 146), Some("ga"));
        assert_eq!(lookup_lang_tag(&MAC_LANG_TAGS, 148), Some("el"));
        assert_eq!(lookup_lang_tag(&MAC_LANG_TAGS, 151), Some("nn"));
        assert_eq!(lookup_lang_tag(&MAC_LANG_TAGS, 152), None);

        assert_eq!(lookup_lang_tag(&WIN_LANG_TAGS, 0x0000), None);
        assert_eq!(lookup_lang_tag(&WIN_LANG_TAGS, 0x0401), Some("ar-SA"));
        assert_eq!(lookup_lang_tag(&WIN_LANG_TAGS, 0x0409), Some("en-US"));
        assert_eq!(lookup_lang_tag(&WIN_LANG_TAGS, 0x040A), Some("es-ES_tradnl"));
        assert_eq!(lookup_lang_tag(&WIN_LANG_TAGS, 0x0450), Some("mn-Cyrl"));
        assert_eq!(lookup_lang_tag(&WIN_LANG_TAGS, 0x0804), Some("zh-Hans"));
        assert_eq!(lookup_lang_tag(&WIN_LANG_TAGS, 0x085F), Some("tzm-Latn-DZ"));
        assert_eq!(lookup_lang_tag(&WIN_LANG_TAGS, 0x0C04), Some("zh-Hant"));
        assert_eq!(lookup_lang_tag(&WIN_LANG_TAGS, 0x540A), Some("es-US"));
        assert_eq!(lookup_lang_tag(&WIN_LANG_TAGS, 0xFFFF), None);
    }
}
