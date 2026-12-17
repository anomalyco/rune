use crate::be::{tags, u16_at};
use crate::error::FontError;
use crate::sfnt::FontRef;

/// Bit flags stored in [`GaspRange::behavior`].
pub mod gasp_flags {
    /// Use gridfitting (TrueType bytecode instructions).
    pub const GRIDFIT: u16 = 0x0001;
    /// Use grayscale anti-aliasing.
    pub const DOGRAY: u16 = 0x0002;
    /// Use gridfitting with ClearType symmetric smoothing (version 1).
    pub const SYMMETRIC_GRIDFIT: u16 = 0x0004;
    /// Use smoothing along multiple axes with ClearType (version 1).
    pub const SYMMETRIC_SMOOTHING: u16 = 0x0008;
}

/// Single PPEM-range record in a `gasp` (grid-fitting and scan-conversion procedure) table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GaspRange {
    /// Upper bound of the range in pixels per em (inclusive).
    pub max_ppem: u16,
    /// Bitmask of [`gasp_flags`] describing recommended rasterizer behavior.
    pub behavior: u16,
}

/// Zero-copy `gasp` (grid-fitting and scan-conversion procedure) table reader.
#[derive(Clone, Copy, Debug)]
pub struct Gasp<'a> {
    data: &'a [u8],
    version: u16,
    num_ranges: u16,
}

impl<'a> Gasp<'a> {
    /// Parses a `gasp` table (version 0 or 1) from its raw bytes.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::GASP);
        if data.len() < 4 {
            return Err(err);
        }
        let version = u16_at(data, 0).ok_or(err)?;
        if version > 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let num_ranges = u16_at(data, 2).ok_or(err)?;
        let required = (num_ranges as usize)
            .checked_mul(4)
            .and_then(|n| n.checked_add(4))
            .ok_or(FontError::Overflow)?;
        if required > data.len() {
            return Err(err);
        }
        Ok(Self {
            data,
            version,
            num_ranges,
        })
    }

    /// Returns the `gasp` table version (`0` or `1`).
    #[inline]
    pub const fn version(&self) -> u16 {
        self.version
    }

    /// Returns the number of range records in the table.
    #[inline]
    pub const fn len(&self) -> usize {
        self.num_ranges as usize
    }

    /// Returns `true` when the table contains no range records.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.num_ranges == 0
    }

    /// Returns the range record at `index`, if in bounds.
    #[inline]
    pub fn get(&self, index: usize) -> Option<GaspRange> {
        if index >= self.num_ranges as usize {
            return None;
        }
        let off = 4 + index * 4;
        Some(GaspRange {
            max_ppem: u16_at(self.data, off)?,
            behavior: u16_at(self.data, off + 2)?,
        })
    }

    /// Returns the [`gasp_flags`] bitmask for `ppem`, or `0` if no range covers it.
    pub fn behavior(&self, ppem: u16) -> u16 {
        for i in 0..self.num_ranges as usize {
            if let Some(range) = self.get(i) {
                if ppem <= range.max_ppem {
                    return range.behavior;
                }
            }
        }
        0
    }
}

/// Returns the `gasp` behavior bitmask for `ppem`, or `0` when the font omits or has a malformed
/// `gasp` table.
#[inline]
pub fn gasp_behavior(font: &FontRef<'_>, ppem: u16) -> u16 {
    let Some(data) = font.table_data(tags::GASP) else {
        return 0;
    };
    match Gasp::parse(data) {
        Ok(gasp) => gasp.behavior(ppem),
        Err(_) => 0,
    }
}
