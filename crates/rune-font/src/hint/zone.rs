use alloc::vec::Vec;

use crate::be::{try_resize_fill, vec_bytes};
use crate::error::FontError;
use crate::hint::HintError;
use crate::hint::math::{Point26, PointI32};

/// Point tag bit indicating an on-curve outline point.
pub const ON_CURVE: u8 = 0x01;
/// Point tag bit indicating the point has been touched along the X axis.
pub const TOUCH_X: u8 = 0x02;
/// Point tag bit indicating the point has been touched along the Y axis.
pub const TOUCH_Y: u8 = 0x04;
/// Combined X and Y touched mask.
pub const TOUCH_BOTH: u8 = TOUCH_X | TOUCH_Y;

/// TrueType zone selector (`0` = twilight, `1` = glyph).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum ZoneId {
    Twilight = 0,
    #[default]
    Glyph = 1,
}

impl ZoneId {
    #[inline]
    pub const fn is_twilight(self) -> bool {
        matches!(self, Self::Twilight)
    }

    #[inline]
    pub const fn from_i32(value: i32) -> Result<Self, HintError> {
        match value {
            0 => Ok(Self::Twilight),
            1 => Ok(Self::Glyph),
            _ => Err(HintError::InvalidZone(value)),
        }
    }
}

/// Coordinate axis used for projections, movement, and IUP.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CoordAxis {
    #[default]
    Both,
    X,
    Y,
}

impl CoordAxis {
    #[inline]
    pub const fn touch_mask(self) -> u8 {
        match self {
            Self::Both => TOUCH_BOTH,
            Self::X => TOUCH_X,
            Self::Y => TOUCH_Y,
        }
    }
}

/// Which TrueType bytecode stream a program counter or definition refers to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum ProgramKind {
    #[default]
    Font = 0,
    Prep = 1,
    Glyph = 2,
}

/// Stored `FDEF` or `IDEF` bytecode range inside `fpgm` or `prep`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FuncDef {
    pub start: u32,
    pub end: u32,
    pub key: i32,
    pub program: ProgramKind,
    pub active: bool,
}

/// Borrowed read-only or mutable slice of function or instruction definitions.
#[derive(Debug)]
pub enum DefTable<'a> {
    Ref(&'a [FuncDef]),
    Mut(&'a mut [FuncDef]),
}

impl DefTable<'_> {
    /// Looks up an active definition matching `key` (O(1) direct index when `key` fits).
    pub fn get(&self, key: i32) -> Result<FuncDef, HintError> {
        self.get_counted(key).0
    }

    pub(crate) fn get_counted(&self, key: i32) -> (Result<FuncDef, HintError>, usize) {
        let defs = match self {
            Self::Ref(s) => *s,
            Self::Mut(s) => &**s,
        };
        let mut steps = 0usize;
        if key >= 0 {
            if let Some(&def) = defs.get(key as usize) {
                steps = 1;
                if def.active && def.key == key {
                    return (Ok(def), 1);
                }
            }
        }
        for &def in defs.iter().rev() {
            steps += 1;
            if def.active && def.key == key {
                return (Ok(def), steps);
            }
        }
        (Err(HintError::InvalidDefinition(key)), steps)
    }

    /// Allocates or reuses a slot for `key`, returning its slice index.
    pub fn allocate_index(&mut self, key: i32) -> Result<usize, HintError> {
        self.allocate_index_counted(key).0
    }

    pub(crate) fn allocate_index_counted(&mut self, key: i32) -> (Result<usize, HintError>, usize) {
        let Self::Mut(defs) = self else {
            return (Err(HintError::DefinitionInGlyphProgram), 0);
        };
        let mut steps = 0usize;
        let direct = if key >= 0
            && let Some(d) = defs.get(key as usize)
        {
            steps = 1;
            !d.active || d.key == key
        } else {
            false
        };
        let ix = if direct {
            key as usize
        } else {
            let mut slot = None;
            for (i, def) in defs.iter().enumerate().rev() {
                steps += 1;
                if def.active {
                    if def.key == key {
                        slot = Some(i);
                        break;
                    }
                } else if slot.is_none() {
                    slot = Some(i);
                }
            }
            let Some(ix) = slot else {
                return (Err(HintError::TooManyDefinitions), steps);
            };
            ix
        };
        defs[ix] = FuncDef {
            start: 0,
            end: 0,
            key,
            program: ProgramKind::Font,
            active: false,
        };
        (Ok(ix), steps)
    }

    /// Writes `def` into a slot previously returned by [`Self::allocate_index`].
    #[inline]
    pub fn set(&mut self, index: usize, def: FuncDef) -> Result<(), HintError> {
        let Self::Mut(defs) = self else {
            return Err(HintError::DefinitionInGlyphProgram);
        };
        let slot = defs.get_mut(index).ok_or(HintError::TooManyDefinitions)?;
        *slot = def;
        Ok(())
    }
}

/// Twilight or glyph point zone holding original, current, unscaled coordinates, tags, and
/// contour end indices.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Zone {
    pub orig: Vec<Point26>,
    pub cur: Vec<Point26>,
    pub unscaled: Vec<PointI32>,
    pub tags: Vec<u8>,
    pub contours: Vec<u16>,
}

impl Zone {
    /// Creates an empty zone with zero initial heap allocations.
    #[inline]
    pub const fn new() -> Self {
        Self {
            orig: Vec::new(),
            cur: Vec::new(),
            unscaled: Vec::new(),
            tags: Vec::new(),
            contours: Vec::new(),
        }
    }

    /// Resizes `orig`, `cur`, `unscaled`, and `tags` to `len` filled with zero using fallible
    /// reservation.
    pub(crate) fn resize_zero(&mut self, len: usize) -> Result<(), FontError> {
        try_resize_fill(&mut self.orig, len, Point26::ZERO)?;
        try_resize_fill(&mut self.cur, len, Point26::ZERO)?;
        try_resize_fill(&mut self.unscaled, len, PointI32::default())?;
        try_resize_fill(&mut self.tags, len, 0)?;
        self.contours.clear();
        Ok(())
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.cur.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.cur.is_empty()
    }

    #[inline]
    pub(crate) fn allocated_bytes(&self) -> usize {
        let Self {
            orig,
            cur,
            unscaled,
            tags,
            contours,
        } = self;
        vec_bytes(orig)
            .saturating_add(vec_bytes(cur))
            .saturating_add(vec_bytes(unscaled))
            .saturating_add(vec_bytes(tags))
            .saturating_add(vec_bytes(contours))
    }

    #[inline]
    pub fn point(&self, index: usize) -> Result<Point26, HintError> {
        self.cur
            .get(index)
            .copied()
            .ok_or(HintError::InvalidPointIndex(index))
    }

    #[inline]
    pub fn point_mut(&mut self, index: usize) -> Result<&mut Point26, HintError> {
        self.cur
            .get_mut(index)
            .ok_or(HintError::InvalidPointIndex(index))
    }

    #[inline]
    pub fn original(&self, index: usize) -> Result<Point26, HintError> {
        self.orig
            .get(index)
            .copied()
            .ok_or(HintError::InvalidPointIndex(index))
    }

    #[inline]
    pub fn original_mut(&mut self, index: usize) -> Result<&mut Point26, HintError> {
        self.orig
            .get_mut(index)
            .ok_or(HintError::InvalidPointIndex(index))
    }

    #[inline]
    pub fn unscaled_point(&self, index: usize) -> PointI32 {
        self.unscaled.get(index).copied().unwrap_or_default()
    }

    #[inline]
    pub fn contour(&self, index: usize) -> Result<u16, HintError> {
        self.contours
            .get(index)
            .copied()
            .ok_or(HintError::InvalidContourIndex(index))
    }

    #[inline]
    pub fn touch(&mut self, index: usize, axis: CoordAxis) -> Result<(), HintError> {
        let tag = self
            .tags
            .get_mut(index)
            .ok_or(HintError::InvalidPointIndex(index))?;
        *tag |= axis.touch_mask();
        Ok(())
    }

    #[inline]
    pub fn untouch(&mut self, index: usize, axis: CoordAxis) -> Result<(), HintError> {
        let tag = self
            .tags
            .get_mut(index)
            .ok_or(HintError::InvalidPointIndex(index))?;
        *tag &= !axis.touch_mask();
        Ok(())
    }

    #[inline]
    pub fn is_touched(&self, index: usize, axis: CoordAxis) -> Result<bool, HintError> {
        let tag = self
            .tags
            .get(index)
            .copied()
            .ok_or(HintError::InvalidPointIndex(index))?;
        Ok((tag & axis.touch_mask()) != 0)
    }

    #[inline]
    pub fn flip_on_curve(&mut self, index: usize) -> Result<(), HintError> {
        let tag = self
            .tags
            .get_mut(index)
            .ok_or(HintError::InvalidPointIndex(index))?;
        *tag ^= ON_CURVE;
        Ok(())
    }

    pub fn set_on_curve(&mut self, start: usize, end: usize, on: bool) -> Result<(), HintError> {
        let slice = self
            .tags
            .get_mut(start..end)
            .ok_or(HintError::InvalidPointIndex(start))?;
        for tag in slice {
            if on {
                *tag |= ON_CURVE;
            } else {
                *tag &= !ON_CURVE;
            }
        }
        Ok(())
    }
}
