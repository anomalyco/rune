use crate::be::{GlyphId, slice_at, tags, tail_at, u8_at, u16_at, u24_at, u32_at};
use crate::error::FontError;

const ENCODING_RECORD_LEN: usize = 8;
const NO_OFFSET: u32 = u32::MAX;

/// Encoding record inside a `cmap` table header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CmapRecord {
    pub platform_id: u16,
    pub encoding_id: u16,
    pub offset: u32,
}

/// Result of a `cmap` Format 14 Unicode Variation Sequence lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VariationGlyph {
    /// Use the default glyph mapped for the base character.
    UseDefault,
    /// Use a dedicated glyph identifier for the variation sequence.
    Found(GlyphId),
}

/// Iterator over encoding records in a [`Cmap`] table.
#[derive(Clone, Debug)]
pub struct CmapRecordIter<'a> {
    records: &'a [u8],
    index: usize,
    count: usize,
}

impl Iterator for CmapRecordIter<'_> {
    type Item = CmapRecord;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.count {
            return None;
        }
        let base = self.index * ENCODING_RECORD_LEN;
        let rec = CmapRecord {
            platform_id: u16_at(self.records, base)?,
            encoding_id: u16_at(self.records, base + 2)?,
            offset: u32_at(self.records, base + 4)?,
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

impl ExactSizeIterator for CmapRecordIter<'_> {}

/// Encoding class of the selected primary `cmap` subtable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PrimaryEncoding {
    #[default]
    Unicode,
    WindowsSymbol,
    MacRoman,
}

impl PrimaryEncoding {
    /// Returns `true` for standard Unicode `cmap` subtables.
    #[inline]
    pub const fn is_unicode(self) -> bool {
        matches!(self, Self::Unicode)
    }

    /// Returns `true` for Windows symbol `(3, 0)` `cmap` subtables.
    #[inline]
    pub const fn is_symbol(self) -> bool {
        matches!(self, Self::WindowsSymbol)
    }

    /// Returns `true` for Macintosh Roman `(1, 0)` `cmap` subtables.
    #[inline]
    pub const fn is_mac_roman(self) -> bool {
        matches!(self, Self::MacRoman)
    }
}

/// Pre-validated descriptor for the selected primary `cmap` subtable. Malformed inner headers
/// yield `None` while keeping `primary_offset` intact so `Cmap::parse` stays `Ok`.
#[derive(Clone, Copy, Debug)]
enum PrimaryFast {
    None,
    Format0 { off: u32 },
    Format4 { off: u32, len: u16, seg_count: u16 },
    Format6 { entries_off: u32, first_code: u16, count: u16 },
    Format10 { entries_off: u32, start_code: u32, count: u32 },
    Segmented32 { groups_off: u32, num_groups: u32, constant_gid: bool },
}

/// Cached `O(1)` ASCII run (`start..=start + span`, clamped to `0x00..=0x7F`) for Unicode
/// Format 4 and Format 12 primary subtables.
#[derive(Clone, Copy, Debug)]
enum AsciiFast {
    None,
    WrappingDelta { start: u8, span: u8, delta: u16 },
    GlyphArray { start: u8, span: u8, id_delta: u16, glyph_off: u32 },
}

struct Format4Seg {
    start: u16,
    end: u16,
    min_ok: u16,
    max_ok: u16,
    id_delta: u16,
    range_pos: usize,
    range_off: usize,
}

/// Zero-copy `cmap` (character-to-glyph mapping) table reader supporting formats 0, 4, 6, 10, 12,
/// 13, and 14, with Windows symbol `(3, 0)` and MacRoman `(1, 0)` fallback remapping.
#[derive(Clone, Copy, Debug)]
pub struct Cmap<'a> {
    data: &'a [u8],
    primary: PrimaryFast,
    ascii: AsciiFast,
    primary_offset: u32,
    uvs_offset: u32,
    num_tables: u16,
    primary_encoding: PrimaryEncoding,
}

impl<'a> Cmap<'a> {
    /// Parses a `cmap` table and selects its preferred Unicode subtable and optional UVS subtable.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::CMAP);
        if data.len() < 4 {
            return Err(err);
        }
        let num_tables = u16_at(data, 2).ok_or(err)?;
        let dir_len = (num_tables as usize)
            .checked_mul(ENCODING_RECORD_LEN)
            .ok_or(FontError::Overflow)?;
        let dir_end = 4usize.checked_add(dir_len).ok_or(FontError::Overflow)?;
        if dir_end > data.len() {
            return Err(err);
        }

        let mut best_primary: Option<(u8, u32, PrimaryEncoding, u16, usize)> = None;
        let mut uvs_offset = NO_OFFSET;

        for i in 0..num_tables as usize {
            let base = 4 + i * ENCODING_RECORD_LEN;
            let platform = u16_at(data, base).ok_or(err)?;
            let encoding = u16_at(data, base + 2).ok_or(err)?;
            let raw_offset = u32_at(data, base + 4).ok_or(err)?;
            if raw_offset == NO_OFFSET {
                continue;
            }
            let offset = raw_offset as usize;
            let Some(sub) = tail_at(data, offset) else {
                continue;
            };
            let Some(format) = u16_at(sub, 0) else {
                continue;
            };
            if format == 14 && (uvs_offset == NO_OFFSET || (platform == 0 && encoding == 5)) {
                uvs_offset = raw_offset;
                continue;
            }
            let (declared_len, min_len) = match format {
                0 => (u16_at(sub, 2).map(usize::from), 262usize),
                4 => (u16_at(sub, 2).map(usize::from), 16),
                6 => (u16_at(sub, 2).map(usize::from), 10),
                10 => (u32_at(sub, 4).map(|n| n as usize), 20),
                12 | 13 => (u32_at(sub, 4).map(|n| n as usize), 16),
                _ => continue,
            };
            let Some(declared_len) = declared_len else {
                continue;
            };
            if declared_len < min_len
                || offset
                    .checked_add(declared_len)
                    .is_none_or(|end| end > data.len())
            {
                continue;
            }
            let Some(rank) = subtable_rank(platform, encoding) else {
                continue;
            };
            let enc = match (platform, encoding) {
                (3, 0) => PrimaryEncoding::WindowsSymbol,
                (1, 0) => PrimaryEncoding::MacRoman,
                _ => PrimaryEncoding::Unicode,
            };
            if best_primary.is_none_or(|(best_rank, _, _, _, _)| rank > best_rank) {
                best_primary = Some((rank, raw_offset, enc, format, declared_len));
            }
        }

        let (primary_offset, primary_encoding, primary, ascii) = match best_primary {
            Some((_, off, enc, format, len)) => {
                let primary = build_primary_fast(data, off, format, len)
                    .unwrap_or(PrimaryFast::None);
                (off, enc, primary, build_ascii_fast(data, enc, primary))
            }
            None => (NO_OFFSET, PrimaryEncoding::Unicode, PrimaryFast::None, AsciiFast::None),
        };

        Ok(Self { data, primary, ascii, primary_offset, uvs_offset, num_tables, primary_encoding })
    }

    /// Returns the number of encoding records in the table.
    #[inline]
    pub const fn num_tables(&self) -> u16 {
        self.num_tables
    }

    /// Iterates over all encoding records in header order.
    #[inline]
    pub fn records(&self) -> CmapRecordIter<'a> {
        let len = self.num_tables as usize * ENCODING_RECORD_LEN;
        let records = slice_at(self.data, 4, len).unwrap_or(&[]);
        CmapRecordIter {
            records,
            index: 0,
            count: self.num_tables as usize,
        }
    }

    /// Returns the raw subtable slice starting at `record.offset`.
    #[inline]
    pub fn subtable_data(&self, record: &CmapRecord) -> Option<&'a [u8]> {
        tail_at(self.data, record.offset as usize)
    }

    /// Returns `(subtable_file_offset, encoding)` for the selected primary subtable
    /// (formats 0, 4, 6, 10, 12, or 13), adding `cmap_table_offset` with overflow checking.
    #[inline]
    pub fn primary_subtable_index(&self, cmap_table_offset: u32) -> Option<(u32, PrimaryEncoding)> {
        if self.primary_offset == NO_OFFSET {
            return None;
        }
        Some((cmap_table_offset.checked_add(self.primary_offset)?, self.primary_encoding))
    }

    /// Maps a Unicode scalar value using the highest-priority Unicode subtable.
    #[inline]
    pub fn map(&self, ch: char) -> Option<GlyphId> {
        self.map_codepoint(ch as u32)
    }

    /// Maps a raw Unicode code point using the highest-priority subtable (remapping
    /// `0x0000..=0x00FF` to `0xF000..=0xF0FF` for Windows symbol `(3, 0)` and Unicode to
    /// MacRoman bytes for `(1, 0)`).
    #[inline]
    pub fn map_codepoint(&self, codepoint: u32) -> Option<GlyphId> {
        match self.ascii {
            AsciiFast::WrappingDelta { start, span, delta }
                if codepoint.wrapping_sub(u32::from(start)) <= u32::from(span) =>
            {
                return Some(GlyphId((codepoint as u16).wrapping_add(delta)));
            }
            AsciiFast::GlyphArray { start, span, id_delta, glyph_off } => {
                let delta_cp = codepoint.wrapping_sub(u32::from(start));
                if delta_cp <= u32::from(span) {
                    let raw = u16_at(self.data, glyph_off as usize + delta_cp as usize * 2)?;
                    return Some(GlyphId(if raw == 0 { 0 } else { raw.wrapping_add(id_delta) }));
                }
            }
            _ => {}
        }
        match self.primary_encoding {
            PrimaryEncoding::Unicode => self.map_primary(codepoint),
            PrimaryEncoding::WindowsSymbol => {
                let direct = self.map_primary(codepoint);
                if direct.is_some_and(|g| g != GlyphId::NOTDEF) || codepoint > 0xFF {
                    direct
                } else {
                    self.map_primary(0xF000 + codepoint).or(direct)
                }
            }
            PrimaryEncoding::MacRoman => {
                self.map_primary(u32::from(unicode_to_mac_roman(codepoint)?))
            }
        }
    }

    #[inline]
    fn map_primary(&self, codepoint: u32) -> Option<GlyphId> {
        match self.primary {
            PrimaryFast::None => None,
            PrimaryFast::Format0 { off } if codepoint <= 0xFF => {
                u8_at(self.data, off as usize + 6 + codepoint as usize)
                    .map(|g| GlyphId(u16::from(g)))
            }
            PrimaryFast::Format4 { off, len, seg_count } => {
                let sub = slice_at(self.data, off as usize, usize::from(len))?;
                map_format_4_validated(sub, usize::from(seg_count), codepoint)
            }
            PrimaryFast::Format6 { entries_off, first_code, count } if codepoint <= 0xFFFF => {
                let delta = codepoint.checked_sub(u32::from(first_code))?;
                if delta >= u32::from(count) {
                    return None;
                }
                u16_at(self.data, entries_off as usize + delta as usize * 2).map(GlyphId)
            }
            PrimaryFast::Format10 { entries_off, start_code, count } => {
                let delta = codepoint.checked_sub(start_code)?;
                if delta >= count {
                    return None;
                }
                u16_at(self.data, entries_off as usize + delta as usize * 2).map(GlyphId)
            }
            PrimaryFast::Segmented32 { groups_off, num_groups, constant_gid } => {
                let bytes = slice_at(self.data, groups_off as usize, num_groups as usize * 12)?;
                map_segmented_32_groups(bytes.as_chunks::<12>().0, codepoint, constant_gid)
            }
            _ => None,
        }
    }

    /// Maps a Unicode Variation Sequence `(ch, variation_selector)` using Format 14, if present.
    pub fn map_variant(&self, ch: char, variation_selector: char) -> Option<VariationGlyph> {
        if self.uvs_offset == NO_OFFSET {
            return None;
        }
        let sub = tail_at(self.data, self.uvs_offset as usize)?;
        map_format_14(sub, ch as u32, variation_selector as u32)
    }

    /// Maps a code point within a specific `cmap` subtable slice (formats 0, 4, 6, 10, 12, or 13).
    pub fn map_subtable(sub: &[u8], codepoint: u32) -> Option<GlyphId> {
        match u16_at(sub, 0)? {
            0 => map_format_0(sub, codepoint),
            4 => map_format_4(sub, codepoint),
            6 => map_format_6(sub, codepoint),
            10 => map_format_10(sub, codepoint),
            12 => map_segmented_32(sub, codepoint, false),
            13 => map_segmented_32(sub, codepoint, true),
            _ => None,
        }
    }
}

fn build_primary_fast(data: &[u8], off: u32, format: u16, len: usize) -> Option<PrimaryFast> {
    let sub = slice_at(data, off as usize, len)?;
    match format {
        0 => Some(PrimaryFast::Format0 { off }),
        4 => Some(PrimaryFast::Format4 {
            off,
            len: u16::try_from(len).ok()?,
            seg_count: validate_format_4(sub)?,
        }),
        6 => {
            // Clamp to bytes inside `len` so partially truncated arrays match `map_format_6`.
            let avail = u16::try_from(sub.len().checked_sub(10)? / 2).ok()?;
            Some(PrimaryFast::Format6 {
                entries_off: off.checked_add(10)?,
                first_code: u16_at(sub, 6)?,
                count: u16_at(sub, 8)?.min(avail),
            })
        }
        10 => {
            let avail = u32::try_from(sub.len().checked_sub(20)? / 2).ok()?;
            Some(PrimaryFast::Format10 {
                entries_off: off.checked_add(20)?,
                start_code: u32_at(sub, 12)?,
                count: u32_at(sub, 16)?.min(avail),
            })
        }
        12 | 13 => Some(PrimaryFast::Segmented32 {
            groups_off: off.checked_add(16)?,
            num_groups: validate_segmented_32(sub)?,
            constant_gid: format == 13,
        }),
        _ => None,
    }
}

fn build_ascii_fast(data: &[u8], encoding: PrimaryEncoding, primary: PrimaryFast) -> AsciiFast {
    if !encoding.is_unicode() {
        return AsciiFast::None;
    }
    match primary {
        PrimaryFast::Format4 { off, len, seg_count } => {
            let Some(sub) = slice_at(data, off as usize, usize::from(len)) else {
                return AsciiFast::None;
            };
            let segs = usize::from(seg_count);
            probe_format_4_ascii(off, sub, segs, 0x41)
                .or_else(|| probe_format_4_ascii(off, sub, segs, 0x20))
                .unwrap_or(AsciiFast::None)
        }
        PrimaryFast::Segmented32 { groups_off, num_groups, constant_gid: false } => {
            let Some(bytes) = slice_at(data, groups_off as usize, num_groups as usize * 12) else {
                return AsciiFast::None;
            };
            let groups = bytes.as_chunks::<12>().0;
            probe_format_12_ascii(groups, 0x41)
                .or_else(|| probe_format_12_ascii(groups, 0x20))
                .unwrap_or(AsciiFast::None)
        }
        _ => AsciiFast::None,
    }
}

fn probe_format_4_ascii(off: u32, sub: &[u8], seg_count: usize, probe: u16) -> Option<AsciiFast> {
    let seg = find_format_4_seg(sub, seg_count, probe)?;
    let run_start = seg.start.max(seg.min_ok);
    let run_end = seg.end.min(seg.max_ok).min(0x7F);
    if run_start > run_end {
        return None;
    }
    let start = run_start as u8;
    let span = (run_end - run_start) as u8;
    if seg.range_off == 0 {
        return Some(AsciiFast::WrappingDelta { start, span, delta: seg.id_delta });
    }
    let glyph_rel = seg
        .range_pos
        .checked_add(seg.range_off)?
        .checked_add(usize::from(run_start - seg.start) * 2)?;
    let array_bytes = (usize::from(span) + 1) * 2;
    if glyph_rel.checked_add(array_bytes).is_none_or(|end| end > sub.len()) {
        return None;
    }
    let glyph_off = off.checked_add(u32::try_from(glyph_rel).ok()?)?;
    Some(AsciiFast::GlyphArray { start, span, id_delta: seg.id_delta, glyph_off })
}

fn probe_format_12_ascii(groups: &[[u8; 12]], probe: u32) -> Option<AsciiFast> {
    let (idx, min_ok, max_ok) = lower_bound_group_end(groups, probe);
    let g = groups.get(idx)?;
    let start_code = u32::from_be_bytes([g[0], g[1], g[2], g[3]]);
    if probe < start_code {
        return None;
    }
    let end_code = u32::from_be_bytes([g[4], g[5], g[6], g[7]]);
    let run_start = start_code.max(min_ok);
    let run_end = end_code.min(max_ok).min(0x7F);
    if run_start > run_end {
        return None;
    }
    let span = (run_end - run_start) as u8;
    let start_gid = u32::from_be_bytes([g[8], g[9], g[10], g[11]]);
    let first_gid = start_gid.checked_add(run_start - start_code)?;
    let last_gid = first_gid.checked_add(u32::from(span))?;
    if last_gid > u32::from(u16::MAX) {
        return None;
    }
    let start = run_start as u8;
    Some(AsciiFast::WrappingDelta {
        start,
        span,
        delta: (first_gid as u16).wrapping_sub(u16::from(start)),
    })
}

fn unicode_to_mac_roman(codepoint: u32) -> Option<u8> {
    if codepoint < 0x80 {
        return Some(codepoint as u8);
    }
    let ch = char::from_u32(codepoint)?;
    crate::name::MAC_ROMAN_HIGH
        .iter()
        .position(|&c| c == ch)
        .map(|idx| (idx + 0x80) as u8)
}

// Matches HarfBuzz / read-fonts `Cmap::best_subtable` precedence.
fn subtable_rank(platform: u16, encoding: u16) -> Option<u8> {
    match (platform, encoding) {
        (3, 0) => Some(10),
        (3, 10) => Some(9),
        (0, 6) => Some(8),
        (0, 4) => Some(7),
        (3, 1) => Some(6),
        (0, 3) => Some(5),
        (0, 2) => Some(4),
        (0, 1) => Some(3),
        (0, 0) => Some(2),
        (1, 0) => Some(1),
        _ => None,
    }
}

fn map_format_0(sub: &[u8], codepoint: u32) -> Option<GlyphId> {
    if codepoint > 0xFF || sub.len() < 262 {
        return None;
    }
    let length = u16_at(sub, 2)? as usize;
    if length < 262 || length > sub.len() {
        return None;
    }
    let gid = u8_at(&sub[..length], 6 + codepoint as usize)?;
    Some(GlyphId(gid as u16))
}

#[inline]
fn validate_format_4(sub: &[u8]) -> Option<u16> {
    if sub.len() < 16 {
        return None;
    }
    let seg_count_x2 = usize::from(u16_at(sub, 6)?);
    if seg_count_x2 < 2 || !seg_count_x2.is_multiple_of(2) {
        return None;
    }
    // 14-byte header + 2-byte reservedPad + 4 parallel `seg_count` u16 arrays.
    if 16usize.checked_add(seg_count_x2.checked_mul(4)?)? > sub.len() {
        return None;
    }
    Some((seg_count_x2 / 2) as u16)
}

// Finds the first `end_code >= target` and the `[min_ok, max_ok]` range sharing that exact
// branch path so cached ASCII runs stay identical even on unsorted or overlapping subtables.
#[inline]
fn lower_bound_u16_be(entries: &[[u8; 2]], target: u16) -> (usize, u16, u16) {
    let (mut lo, mut hi, mut min_ok, mut max_ok) = (0usize, entries.len(), 0u16, u16::MAX);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let end_code = u16::from_be_bytes(entries[mid]);
        if end_code < target {
            min_ok = min_ok.max(end_code.wrapping_add(1));
            lo = mid + 1;
        } else {
            max_ok = max_ok.min(end_code);
            hi = mid;
        }
    }
    (lo, min_ok, max_ok)
}

#[inline]
fn find_format_4_seg(sub: &[u8], seg_count: usize, cp: u16) -> Option<Format4Seg> {
    let seg_bytes = seg_count * 2;
    let end_codes = slice_at(sub, 14, seg_bytes)?.as_chunks::<2>().0;
    let (idx, min_ok, max_ok) = lower_bound_u16_be(end_codes, cp);
    let end = u16::from_be_bytes(*end_codes.get(idx)?);
    let byte_idx = idx * 2;
    let start_off = 16 + seg_bytes;
    let delta_off = start_off + seg_bytes;
    let range_pos = delta_off + seg_bytes + byte_idx;
    let start = u16_at(sub, start_off + byte_idx)?;
    if cp < start {
        return None;
    }
    Some(Format4Seg {
        start,
        end,
        min_ok,
        max_ok,
        id_delta: u16_at(sub, delta_off + byte_idx)?,
        range_pos,
        range_off: usize::from(u16_at(sub, range_pos)?),
    })
}

fn map_format_4(sub: &[u8], codepoint: u32) -> Option<GlyphId> {
    if codepoint > 0xFFFF {
        return None;
    }
    let sub = sub.get(..usize::from(u16_at(sub, 2)?))?;
    map_format_4_validated(sub, usize::from(validate_format_4(sub)?), codepoint)
}

#[inline]
fn map_format_4_validated(sub: &[u8], seg_count: usize, codepoint: u32) -> Option<GlyphId> {
    if codepoint > 0xFFFF {
        return None;
    }
    let cp = codepoint as u16;
    let seg = find_format_4_seg(sub, seg_count, cp)?;
    let gid = if seg.range_off == 0 {
        cp.wrapping_add(seg.id_delta)
    } else {
        let glyph_pos = seg
            .range_pos
            .checked_add(seg.range_off)?
            .checked_add(usize::from(cp - seg.start) * 2)?;
        let raw_gid = u16_at(sub, glyph_pos)?;
        if raw_gid == 0 { 0 } else { raw_gid.wrapping_add(seg.id_delta) }
    };
    Some(GlyphId(gid))
}

fn map_format_6(sub: &[u8], codepoint: u32) -> Option<GlyphId> {
    if codepoint > 0xFFFF {
        return None;
    }
    let length = u16_at(sub, 2)? as usize;
    if length > sub.len() || length < 10 {
        return None;
    }
    let sub = &sub[..length];
    let first_code = u16_at(sub, 6)? as u32;
    let entry_count = u16_at(sub, 8)? as u32;
    let delta = codepoint.checked_sub(first_code)?;
    if delta >= entry_count {
        return None;
    }
    u16_at(sub, 10usize.checked_add((delta as usize).checked_mul(2)?)?).map(GlyphId)
}

fn map_format_10(sub: &[u8], codepoint: u32) -> Option<GlyphId> {
    let length = u32_at(sub, 4)? as usize;
    if length > sub.len() || length < 20 {
        return None;
    }
    let sub = &sub[..length];
    let start_code = u32_at(sub, 12)?;
    let num_chars = u32_at(sub, 16)?;
    let delta = codepoint.checked_sub(start_code)?;
    if delta >= num_chars {
        return None;
    }
    let off = 20usize.checked_add((delta as usize).checked_mul(2)?)?;
    u16_at(sub, off).map(GlyphId)
}

#[inline]
fn validate_segmented_32(sub: &[u8]) -> Option<u32> {
    if sub.len() < 16 {
        return None;
    }
    let num_groups = u32_at(sub, 12)?;
    if 16usize.checked_add((num_groups as usize).checked_mul(12)?)? > sub.len() {
        return None;
    }
    Some(num_groups)
}

#[inline]
fn lower_bound_group_end(groups: &[[u8; 12]], target: u32) -> (usize, u32, u32) {
    let (mut lo, mut hi, mut min_ok, mut max_ok) = (0usize, groups.len(), 0u32, u32::MAX);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let g = &groups[mid];
        let end_code = u32::from_be_bytes([g[4], g[5], g[6], g[7]]);
        if end_code < target {
            min_ok = min_ok.max(end_code.wrapping_add(1));
            lo = mid + 1;
        } else {
            max_ok = max_ok.min(end_code);
            hi = mid;
        }
    }
    (lo, min_ok, max_ok)
}

fn map_segmented_32(sub: &[u8], codepoint: u32, constant_gid: bool) -> Option<GlyphId> {
    let sub = sub.get(..u32_at(sub, 4)? as usize)?;
    let num_groups = validate_segmented_32(sub)? as usize;
    let groups = slice_at(sub, 16, num_groups * 12)?.as_chunks::<12>().0;
    map_segmented_32_groups(groups, codepoint, constant_gid)
}

#[inline]
fn map_segmented_32_groups(groups: &[[u8; 12]], cp: u32, constant_gid: bool) -> Option<GlyphId> {
    let (idx, _, _) = lower_bound_group_end(groups, cp);
    let g = groups.get(idx)?;
    let start_code = u32::from_be_bytes([g[0], g[1], g[2], g[3]]);
    if cp < start_code {
        return None;
    }
    let start_gid = u32::from_be_bytes([g[8], g[9], g[10], g[11]]);
    let gid = if constant_gid { start_gid } else { start_gid.checked_add(cp - start_code)? };
    u16::try_from(gid).ok().map(GlyphId)
}

fn map_format_14(sub: &[u8], codepoint: u32, vs: u32) -> Option<VariationGlyph> {
    if codepoint > 0x10_FFFF || vs > 0x10_FFFF {
        return None;
    }
    let length = u32_at(sub, 2)? as usize;
    if length > sub.len() || length < 10 {
        return None;
    }
    let sub = &sub[..length];
    let num_records = u32_at(sub, 6)? as usize;
    let records_len = num_records.checked_mul(11)?;
    if 10usize.checked_add(records_len)? > sub.len() {
        return None;
    }

    let mut lo = 0usize;
    let mut hi = num_records;
    let mut found = None;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let base = 10 + mid * 11;
        let sel = u24_at(sub, base)?;
        if sel < vs {
            lo = mid + 1;
        } else if sel > vs {
            hi = mid;
        } else {
            found = Some(base);
            break;
        }
    }
    let base = found?;
    let default_off = u32_at(sub, base + 3)? as usize;
    let non_default_off = u32_at(sub, base + 7)? as usize;

    if default_off != 0 {
        let table = tail_at(sub, default_off)?;
        let count = u32_at(table, 0)? as usize;
        if 4usize.checked_add(count.checked_mul(4)?)? <= table.len() {
            let mut rlo = 0usize;
            let mut rhi = count;
            while rlo < rhi {
                let mid = rlo + (rhi - rlo) / 2;
                let entry = 4 + mid * 4;
                let start = u24_at(table, entry)?;
                let extra = u8_at(table, entry + 3)? as u32;
                let end = start.saturating_add(extra);
                if end < codepoint {
                    rlo = mid + 1;
                } else {
                    rhi = mid;
                }
            }
            if rlo < count {
                let entry = 4 + rlo * 4;
                let start = u24_at(table, entry)?;
                let extra = u8_at(table, entry + 3)? as u32;
                if codepoint >= start && codepoint <= start.saturating_add(extra) {
                    return Some(VariationGlyph::UseDefault);
                }
            }
        }
    }

    if non_default_off != 0 {
        let table = tail_at(sub, non_default_off)?;
        let count = u32_at(table, 0)? as usize;
        if 4usize.checked_add(count.checked_mul(5)?)? <= table.len() {
            let mut mlo = 0usize;
            let mut mhi = count;
            while mlo < mhi {
                let mid = mlo + (mhi - mlo) / 2;
                let entry = 4 + mid * 5;
                let uv = u24_at(table, entry)?;
                if uv < codepoint {
                    mlo = mid + 1;
                } else if uv > codepoint {
                    mhi = mid;
                } else {
                    return u16_at(table, entry + 3).map(|g| VariationGlyph::Found(GlyphId(g)));
                }
            }
        }
    }

    None
}
