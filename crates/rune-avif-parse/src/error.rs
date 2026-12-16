//! Error types, parser limits, checked arithmetic, and fallible allocation helpers.

use alloc::vec::Vec;
use core::fmt;

/// Default maximum ISOBMFF box nesting depth (32 levels, depths `0..32`).
pub const DEFAULT_MAX_BOX_DEPTH: usize = 32;
/// Default maximum total ISOBMFF boxes visited while parsing a single file.
pub const DEFAULT_MAX_BOX_COUNT: usize = 4_096;
/// Default maximum number of items accepted in `iinf` or `iloc`.
pub const DEFAULT_MAX_ITEMS: usize = 4_096;
/// Default maximum number of item properties accepted in `ipco`.
pub const DEFAULT_MAX_PROPERTIES: usize = 4_096;
/// Default maximum number of property associations accepted across `ipma` boxes.
pub const DEFAULT_MAX_ASSOCIATIONS: usize = 16_384;
/// Default maximum total item extents accepted across all entries in `iloc`.
pub const DEFAULT_MAX_EXTENTS: usize = 4_096;
/// Default maximum total item references accepted across `iref`.
pub const DEFAULT_MAX_REFERENCES: usize = 16_384;
/// Default maximum cumulative bytes allocated for image items and grid tiles (256 MiB).
pub const DEFAULT_MAX_ITEM_BYTES: usize = 256 * 1024 * 1024;
/// Default maximum bytes accepted for an individual metadata payload (16 MiB).
pub const DEFAULT_MAX_METADATA_BYTES: usize = 16 * 1024 * 1024;
/// Default maximum tile count (`rows * columns`) accepted for a `grid` image item.
pub const DEFAULT_MAX_GRID_TILES: usize = 4_096;

/// Resource limits enforced while parsing an AVIF container.
///
/// Counts and byte budgets are checked before allocating so malformed or
/// adversarial containers fail with a typed [`AvifError`] instead of exhausting
/// memory or overflowing the stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParseLimits {
    /// Maximum ISOBMFF box nesting depth (a box at depth `>= max_box_depth` is rejected).
    pub max_box_depth: usize,
    /// Maximum total boxes visited across the file.
    pub max_box_count: usize,
    /// Maximum item entries accepted in `iinf` and `iloc`.
    pub max_items: usize,
    /// Maximum properties accepted inside `ipco`.
    pub max_properties: usize,
    /// Maximum associations accepted across `ipma` boxes.
    pub max_associations: usize,
    /// Maximum total extents accepted across `iloc`.
    pub max_extents: usize,
    /// Maximum total references accepted inside `iref`.
    pub max_references: usize,
    /// Maximum cumulative bytes allocated for coded image items and grid tiles.
    pub max_item_bytes: usize,
    /// Maximum bytes accepted for an individual metadata payload (`ftyp`, `av1C` OBUs, ICC, Exif, grid descriptor).
    pub max_metadata_bytes: usize,
    /// Maximum tile count (`rows * columns`) accepted for a `grid` derived image.
    pub max_grid_tiles: usize,
    /// Ignore non-essential `rICC`/`prof` ICC profiles exceeding [`Self::max_metadata_bytes`]
    /// instead of returning [`AvifError::LimitExceeded`].
    pub ignore_oversized_icc: bool,
}

impl ParseLimits {
    /// Creates a new `ParseLimits` populated with the crate's default limits.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            max_box_depth: DEFAULT_MAX_BOX_DEPTH,
            max_box_count: DEFAULT_MAX_BOX_COUNT,
            max_items: DEFAULT_MAX_ITEMS,
            max_properties: DEFAULT_MAX_PROPERTIES,
            max_associations: DEFAULT_MAX_ASSOCIATIONS,
            max_extents: DEFAULT_MAX_EXTENTS,
            max_references: DEFAULT_MAX_REFERENCES,
            max_item_bytes: DEFAULT_MAX_ITEM_BYTES,
            max_metadata_bytes: DEFAULT_MAX_METADATA_BYTES,
            max_grid_tiles: DEFAULT_MAX_GRID_TILES,
            ignore_oversized_icc: false,
        }
    }

    /// Sets [`Self::max_box_depth`].
    #[inline]
    #[must_use]
    pub const fn with_max_box_depth(mut self, value: usize) -> Self {
        self.max_box_depth = value;
        self
    }

    /// Sets [`Self::max_box_count`].
    #[inline]
    #[must_use]
    pub const fn with_max_box_count(mut self, value: usize) -> Self {
        self.max_box_count = value;
        self
    }

    /// Sets [`Self::max_items`].
    #[inline]
    #[must_use]
    pub const fn with_max_items(mut self, value: usize) -> Self {
        self.max_items = value;
        self
    }

    /// Sets [`Self::max_properties`].
    #[inline]
    #[must_use]
    pub const fn with_max_properties(mut self, value: usize) -> Self {
        self.max_properties = value;
        self
    }

    /// Sets [`Self::max_associations`].
    #[inline]
    #[must_use]
    pub const fn with_max_associations(mut self, value: usize) -> Self {
        self.max_associations = value;
        self
    }

    /// Sets [`Self::max_extents`].
    #[inline]
    #[must_use]
    pub const fn with_max_extents(mut self, value: usize) -> Self {
        self.max_extents = value;
        self
    }

    /// Sets [`Self::max_references`].
    #[inline]
    #[must_use]
    pub const fn with_max_references(mut self, value: usize) -> Self {
        self.max_references = value;
        self
    }

    /// Sets [`Self::max_item_bytes`].
    #[inline]
    #[must_use]
    pub const fn with_max_item_bytes(mut self, value: usize) -> Self {
        self.max_item_bytes = value;
        self
    }

    /// Sets [`Self::max_metadata_bytes`].
    #[inline]
    #[must_use]
    pub const fn with_max_metadata_bytes(mut self, value: usize) -> Self {
        self.max_metadata_bytes = value;
        self
    }

    /// Sets [`Self::max_grid_tiles`].
    #[inline]
    #[must_use]
    pub const fn with_max_grid_tiles(mut self, value: usize) -> Self {
        self.max_grid_tiles = value;
        self
    }

    /// Sets [`Self::ignore_oversized_icc`].
    #[inline]
    #[must_use]
    pub const fn with_ignore_oversized_icc(mut self, value: bool) -> Self {
        self.ignore_oversized_icc = value;
        self
    }
}

impl Default for ParseLimits {
    fn default() -> Self {
        Self::new()
    }
}

/// Error returned when parsing an AVIF ISOBMFF container fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AvifError {
    /// Input ended before a box header, full-box header, field, or payload completed.
    UnexpectedEof,
    /// Input does not begin with a valid AVIF `ftyp` box or lacks an AVIF brand.
    InvalidSignature(&'static str),
    /// A box header, size, or payload violated the ISOBMFF/AVIF syntax.
    InvalidBox(&'static str),
    /// A required box (such as `meta`, `pitm`, `iloc`, or `idat`) was absent.
    MissingBox(&'static str),
    /// A singleton box appeared more than once in the same scope.
    DuplicateBox(&'static str),
    /// An `iloc` entry or extent was missing, empty, or out of bounds.
    InvalidLocation(&'static str),
    /// An `iref` reference was self-referential or did not match the expected item count.
    InvalidReference(&'static str),
    /// Container uses an unsupported box version, construction method, handler, or item type.
    Unsupported(&'static str),
    /// Checked integer arithmetic or target-width conversion overflowed.
    IntegerOverflow,
    /// Box nesting depth reached or exceeded [`ParseLimits::max_box_depth`].
    MaxDepthExceeded,
    /// Total visited boxes exceeded [`ParseLimits::max_box_count`].
    MaxBoxCountExceeded,
    /// A configured count or byte budget in [`ParseLimits`] was exceeded.
    LimitExceeded(&'static str),
    /// Fallible heap reservation failed.
    OutOfMemory,
}

impl fmt::Display for AvifError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::UnexpectedEof => f.write_str("unexpected end of AVIF input"),
            Self::InvalidSignature(msg)
            | Self::InvalidBox(msg)
            | Self::InvalidLocation(msg)
            | Self::InvalidReference(msg)
            | Self::Unsupported(msg)
            | Self::LimitExceeded(msg) => f.write_str(msg),
            Self::MissingBox(name) => write!(f, "missing required '{name}' box"),
            Self::DuplicateBox(name) => write!(f, "duplicate '{name}' box"),
            Self::IntegerOverflow => f.write_str("integer overflow while parsing AVIF container"),
            Self::MaxDepthExceeded => f.write_str("maximum AVIF box nesting depth exceeded"),
            Self::MaxBoxCountExceeded => f.write_str("maximum AVIF box count exceeded"),
            Self::OutOfMemory => f.write_str("out of memory while parsing AVIF container"),
        }
    }
}

impl core::error::Error for AvifError {}

/// Convenience result alias for AVIF container parsing.
pub type Result<T> = core::result::Result<T, AvifError>;

/// Tracks remaining box-count budget and maximum nesting depth.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BoxBudget {
    max_depth: usize,
    remaining_boxes: usize,
}

impl BoxBudget {
    pub(crate) const fn new(limits: &ParseLimits) -> Self {
        Self {
            max_depth: limits.max_box_depth,
            remaining_boxes: limits.max_box_count,
        }
    }

    pub(crate) fn enter(&mut self, depth: usize) -> Result<()> {
        if depth >= self.max_depth {
            return Err(AvifError::MaxDepthExceeded);
        }
        let Some(next) = self.remaining_boxes.checked_sub(1) else {
            return Err(AvifError::MaxBoxCountExceeded);
        };
        self.remaining_boxes = next;
        Ok(())
    }
}

/// Allocates an empty `Vec` with exact fallible capacity `cap`.
pub(crate) fn try_vec_with_capacity<T>(cap: usize) -> Result<Vec<T>> {
    let mut vec = Vec::new();
    vec.try_reserve_exact(cap).map_err(|_| AvifError::OutOfMemory)?;
    Ok(vec)
}

/// Appends `value` to `vec` after reserving space fallibly.
pub(crate) fn try_push<T>(vec: &mut Vec<T>, value: T) -> Result<()> {
    if vec.len() == vec.capacity() {
        vec.try_reserve(1).map_err(|_| AvifError::OutOfMemory)?;
    }
    vec.push(value);
    Ok(())
}

/// Copies `slice` into a newly allocated `Vec<u8>` using `try_reserve_exact`.
pub(crate) fn try_copy_slice(slice: &[u8]) -> Result<Vec<u8>> {
    let mut out = try_vec_with_capacity(slice.len())?;
    out.extend_from_slice(slice);
    Ok(out)
}

#[inline]
pub(crate) fn checked_add_usize(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b).ok_or(AvifError::IntegerOverflow)
}

#[inline]
pub(crate) fn checked_add_u64(a: u64, b: u64) -> Result<u64> {
    a.checked_add(b).ok_or(AvifError::IntegerOverflow)
}

#[inline]
pub(crate) fn to_usize(value: u64) -> Result<usize> {
    usize::try_from(value).map_err(|_| AvifError::IntegerOverflow)
}

#[inline]
pub(crate) fn to_usize_u32(value: u32) -> Result<usize> {
    usize::try_from(value).map_err(|_| AvifError::IntegerOverflow)
}

#[inline]
pub(crate) fn to_u64(value: usize) -> Result<u64> {
    u64::try_from(value).map_err(|_| AvifError::IntegerOverflow)
}
