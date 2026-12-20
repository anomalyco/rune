//! Spatial slots a [`CompactGlyphPlan`](super::CompactGlyphPlan) keeps for its runs once the idle
//! trim releases the CPU glyph payload, so draw-time pipeline selection survives the release.

use std::ops::Range;

use super::{CompactGlyphInstance, CompactGlyphRun};
use crate::upload::chunks::compact::{MIXED_SPATIAL_ID, uniform_run_spatial_id};

#[derive(Debug, Default)]
pub(super) enum ReleasedSpatial {
    /// CPU payload resident (ids live in `glyphs`), nothing packed, or not captured.
    #[default]
    Resident,
    /// Every released glyph sat in the identity slot (`0 B` heap).
    Identity,
    /// One normalized slot per run, or [`MIXED_SPATIAL_ID`] for a run spanning several.
    PerRun(Box<[u16]>),
}

impl ReleasedSpatial {
    /// Captures the slots of `runs` from the `glyphs` payload about to be released. An incomplete
    /// payload captures nothing, so later lookups fail closed.
    pub(super) fn capture(runs: &[CompactGlyphRun], glyphs: &[CompactGlyphInstance]) -> Self {
        let uploaded = runs
            .last()
            .map_or(0, |r| r.compact_start as usize + r.len() as usize);
        if glyphs.len() != uploaded {
            return Self::Resident;
        }
        if glyphs.iter().all(|g| g.style_index >> 8 == 0) {
            return Self::Identity;
        }
        Self::PerRun(
            runs.iter()
                .map(|r| {
                    let start = r.compact_start as usize;
                    glyphs
                        .get(start..start + r.len() as usize)
                        .map_or(MIXED_SPATIAL_ID, uniform_run_spatial_id)
                })
                .collect(),
        )
    }

    pub(super) fn heap_bytes(&self) -> usize {
        match self {
            Self::PerRun(slots) => std::mem::size_of_val::<[u16]>(slots),
            Self::Resident | Self::Identity => 0,
        }
    }

    /// Whether every run of `runs` that intersects `compact` (non-empty and within the uploaded
    /// glyph count) sits in a single slot `allows` accepts.
    pub(super) fn all(
        &self,
        runs: &[CompactGlyphRun],
        compact: Range<u32>,
        mut allows: impl FnMut(u16) -> bool,
    ) -> bool {
        match self {
            Self::Resident => false,
            Self::Identity => allows(0),
            Self::PerRun(slots) => {
                let first = runs
                    .partition_point(|r| r.compact_start.saturating_add(r.len()) <= compact.start);
                slots.len() == runs.len()
                    && runs[first..]
                        .iter()
                        .zip(&slots[first..])
                        .take_while(|(r, _)| r.compact_start < compact.end)
                        .all(|(_, &sid)| sid != MIXED_SPATIAL_ID && allows(sid))
            }
        }
    }
}