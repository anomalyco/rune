use crate::be::{GlyphId, slice_at, tags, tail_at, u8_at, u16_at};
use crate::cff::index::{span_slice, subslice_span};
use crate::error::FontError;

/// Adobe Standard Encoding (Technical Note #5176, Appendix B): maps 8-bit character code to SID.
#[rustfmt::skip]
static STANDARD_ENCODING: [u8; 256] = [
      0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,
      0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,
      1,   2,   3,   4,   5,   6,   7,   8,   9,  10,  11,  12,  13,  14,  15,  16,
     17,  18,  19,  20,  21,  22,  23,  24,  25,  26,  27,  28,  29,  30,  31,  32,
     33,  34,  35,  36,  37,  38,  39,  40,  41,  42,  43,  44,  45,  46,  47,  48,
     49,  50,  51,  52,  53,  54,  55,  56,  57,  58,  59,  60,  61,  62,  63,  64,
     65,  66,  67,  68,  69,  70,  71,  72,  73,  74,  75,  76,  77,  78,  79,  80,
     81,  82,  83,  84,  85,  86,  87,  88,  89,  90,  91,  92,  93,  94,  95,   0,
      0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,
      0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,
      0,  96,  97,  98,  99, 100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110,
      0, 111, 112, 113, 114,   0, 115, 116, 117, 118, 119, 120, 121, 122,   0, 123,
      0, 124, 125, 126, 127, 128, 129, 130, 131,   0, 132, 133,   0, 134, 135, 136,
    137,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,
      0, 138,   0, 139,   0,   0,   0,   0, 140, 141, 142, 143,   0,   0,   0,   0,
      0, 144,   0,   0,   0, 145,   0,   0, 146, 147, 148, 149,   0,   0,   0,   0,
];

/// Zero-copy CFF v1 `charset` table mapping SIDs (for `seac` composites) to glyph IDs.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum Charset<'a> {
    #[default]
    IsoAdobe,
    Expert,
    ExpertSubset,
    Format0(&'a [u8]),
    Format1 { ranges: &'a [u8], count: usize },
    Format2 { ranges: &'a [u8], count: usize },
}

impl<'a> Charset<'a> {
    /// Parses a CFF v1 `charset` at `offset` (predefined IDs 0, 1, 2 or table formats 0–2).
    pub fn parse(table: &'a [u8], offset: usize, num_glyphs: u32) -> Result<Self, FontError> {
        match offset {
            0 => return Ok(Self::IsoAdobe),
            1 => return Ok(Self::Expert),
            2 => return Ok(Self::ExpertSubset),
            _ => {}
        }
        let err = FontError::InvalidTable(tags::CFF);
        let data = tail_at(table, offset).ok_or(err)?;
        let fmt = u8_at(data, 0).ok_or(err)?;
        let remaining = num_glyphs.saturating_sub(1) as usize;
        match fmt {
            0 => {
                let len = remaining.checked_mul(2).ok_or(FontError::Overflow)?;
                Ok(Self::Format0(slice_at(data, 1, len).ok_or(err)?))
            }
            1 | 2 => {
                let stride = if fmt == 1 { 3usize } else { 4 };
                let mut covered = 0usize;
                let mut count = 0usize;
                let mut pos = 1usize;
                while covered < remaining {
                    if pos.checked_add(stride).ok_or(FontError::Overflow)? > data.len() {
                        return Err(err);
                    }
                    let left = if fmt == 1 {
                        u8_at(data, pos + 2).ok_or(err)? as usize
                    } else {
                        u16_at(data, pos + 2).ok_or(err)? as usize
                    };
                    covered = covered.saturating_add(left + 1);
                    count += 1;
                    pos += stride;
                }
                let ranges = slice_at(data, 1, count * stride).ok_or(err)?;
                if fmt == 1 {
                    Ok(Self::Format1 { ranges, count })
                } else {
                    Ok(Self::Format2 { ranges, count })
                }
            }
            _ => Err(FontError::UnsupportedFormat),
        }
    }

    /// Resolves an Adobe Standard Encoding character code (`seac` `bchar`/`achar`) to a `GlyphId`.
    pub fn seac_to_gid(&self, code: u8, num_glyphs: u32) -> Option<GlyphId> {
        let sid = STANDARD_ENCODING[code as usize] as u16;
        if sid == 0 {
            return None;
        }
        let gid = match *self {
            Self::IsoAdobe => (sid <= 228).then_some(sid as u32),
            Self::Expert | Self::ExpertSubset => None,
            Self::Format0(bytes) => {
                let n = bytes.len() / 2;
                (0..n)
                    .find(|&i| u16_at(bytes, i * 2) == Some(sid))
                    .map(|i| i as u32 + 1)
            }
            Self::Format1 { ranges, count } => {
                let mut gid = 1u32;
                let mut found = None;
                for i in 0..count {
                    let first = u16_at(ranges, i * 3)?;
                    let left = u8_at(ranges, i * 3 + 2)? as u32;
                    if sid >= first && (sid - first) as u32 <= left {
                        found = Some(gid + (sid - first) as u32);
                        break;
                    }
                    gid = gid.saturating_add(left + 1);
                }
                found
            }
            Self::Format2 { ranges, count } => {
                let mut gid = 1u32;
                let mut found = None;
                for i in 0..count {
                    let first = u16_at(ranges, i * 4)?;
                    let left = u16_at(ranges, i * 4 + 2)? as u32;
                    if sid >= first && (sid - first) as u32 <= left {
                        found = Some(gid + (sid - first) as u32);
                        break;
                    }
                    gid = gid.saturating_add(left + 1);
                }
                found
            }
        }?;
        if gid >= num_glyphs {
            return None;
        }
        u16::try_from(gid).ok().map(GlyphId)
    }

    /// Encodes this charset as byte spans relative to `table`.
    #[inline]
    pub(crate) fn to_span(&self, table: &[u8]) -> Option<CharsetSpan> {
        match *self {
            Self::IsoAdobe => Some(CharsetSpan::IsoAdobe),
            Self::Expert => Some(CharsetSpan::Expert),
            Self::ExpertSubset => Some(CharsetSpan::ExpertSubset),
            Self::Format0(bytes) => {
                let (start, len) = subslice_span(table, bytes)?;
                Some(CharsetSpan::Format0 { start, len })
            }
            Self::Format1 { ranges, count } => {
                let (start, len) = subslice_span(table, ranges)?;
                Some(CharsetSpan::Format1 {
                    start,
                    len,
                    count: u32::try_from(count).ok()?,
                })
            }
            Self::Format2 { ranges, count } => {
                let (start, len) = subslice_span(table, ranges)?;
                Some(CharsetSpan::Format2 {
                    start,
                    len,
                    count: u32::try_from(count).ok()?,
                })
            }
        }
    }
}

/// Table-relative byte-span descriptor for a validated CFF v1 [`Charset`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CharsetSpan {
    IsoAdobe,
    Expert,
    ExpertSubset,
    Format0 { start: u32, len: u32 },
    Format1 { start: u32, len: u32, count: u32 },
    Format2 { start: u32, len: u32, count: u32 },
}

impl CharsetSpan {
    /// Rehydrates the [`Charset`] from `table`, checking that its slice remains in bounds.
    #[inline]
    pub(crate) fn rehydrate(self, table: &[u8]) -> Option<Charset<'_>> {
        match self {
            Self::IsoAdobe => Some(Charset::IsoAdobe),
            Self::Expert => Some(Charset::Expert),
            Self::ExpertSubset => Some(Charset::ExpertSubset),
            Self::Format0 { start, len } => Some(Charset::Format0(span_slice(table, start, len)?)),
            Self::Format1 { start, len, count } => Some(Charset::Format1 {
                ranges: span_slice(table, start, len)?,
                count: count as usize,
            }),
            Self::Format2 { start, len, count } => Some(Charset::Format2 {
                ranges: span_slice(table, start, len)?,
                count: count as usize,
            }),
        }
    }
}