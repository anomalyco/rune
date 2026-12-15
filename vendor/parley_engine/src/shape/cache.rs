// Copyright 2025 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::boxed::Box;
use alloc::vec::Vec;
use hashbrown::Equivalent;
use parlance::FontVariation;

use super::ascii_table::AsciiShapeTable;

#[derive(PartialEq, Copy, Clone)]
pub(crate) struct ShapeDataKey {
    /// The font collection's blob ID.
    font_blob_id: u64,
    /// The font's index in the font collection.
    font_index: u32,
}

impl ShapeDataKey {
    pub(crate) const fn new(font_blob_id: u64, font_index: u32) -> Self {
        Self {
            font_blob_id,
            font_index,
        }
    }
}

impl Equivalent<Self> for ShapeDataKey {
    #[inline(always)]
    fn equivalent(&self, key: &Self) -> bool {
        self == key
    }
}

impl From<&Self> for ShapeDataKey {
    #[inline(always)]
    fn from(key: &Self) -> Self {
        *key
    }
}

pub(crate) struct ShapeInstanceId {
    /// The font collection's blob ID.
    font_blob_id: u64,
    /// The font's index in the font collection.
    font_index: u32,
    synthesis: fontique::Synthesis,
    variations: Option<Box<[FontVariation]>>,
}

impl ShapeInstanceId {
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.variations
            .as_ref()
            .map_or(0, |v| v.len() * size_of::<FontVariation>())
    }
}

pub(crate) struct ShapeInstanceKey<'a> {
    /// The font collection's blob ID.
    font_blob_id: u64,
    /// The font's index in the font collection.
    font_index: u32,
    synthesis: &'a fontique::Synthesis,
    variations: Option<&'a [FontVariation]>,
}

impl<'a> ShapeInstanceKey<'a> {
    pub(crate) const fn new(
        font_blob_id: u64,
        font_index: u32,
        synthesis: &'a fontique::Synthesis,
        variations: Option<&'a [FontVariation]>,
    ) -> Self {
        Self {
            font_blob_id,
            font_index,
            synthesis,
            variations,
        }
    }
}

impl<'a> Equivalent<ShapeInstanceId> for ShapeInstanceKey<'a> {
    #[inline(always)]
    fn equivalent(&self, key: &ShapeInstanceId) -> bool {
        self.font_blob_id == key.font_blob_id
            && self.font_index == key.font_index
            && *self.synthesis == key.synthesis
            && self.variations == key.variations.as_deref()
    }
}

impl<'a> From<ShapeInstanceKey<'a>> for ShapeInstanceId {
    #[inline(always)]
    fn from(key: ShapeInstanceKey<'a>) -> Self {
        Self {
            font_blob_id: key.font_blob_id,
            font_index: key.font_index,
            synthesis: *key.synthesis,
            variations: key.variations.map(|v| v.to_vec().into()),
        }
    }
}

/// A shaped run's font metrics: its font instance at a size (Rune: vendor/parley_engine.patch).
pub(crate) struct RunMetricsId {
    instance: ShapeInstanceId,
    font_size: u32,
}

impl RunMetricsId {
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.instance.heap_bytes()
    }
}

pub(crate) struct RunMetricsKey<'a> {
    instance: ShapeInstanceKey<'a>,
    font_size: f32,
}

impl<'a> RunMetricsKey<'a> {
    pub(crate) const fn new(instance: ShapeInstanceKey<'a>, font_size: f32) -> Self {
        Self {
            instance,
            font_size,
        }
    }
}

impl<'a> Equivalent<RunMetricsId> for RunMetricsKey<'a> {
    #[inline(always)]
    fn equivalent(&self, key: &RunMetricsId) -> bool {
        self.font_size.to_bits() == key.font_size && self.instance.equivalent(&key.instance)
    }
}

impl<'a> From<RunMetricsKey<'a>> for RunMetricsId {
    #[inline(always)]
    fn from(key: RunMetricsKey<'a>) -> Self {
        Self {
            instance: key.instance.into(),
            font_size: key.font_size.to_bits(),
        }
    }
}

pub(crate) struct ShapePlanId {
    /// The font collection's blob ID.
    font_blob_id: u64,
    /// The font's index in the font collection.
    font_index: u32,
    synthesis: fontique::Synthesis,
    direction: harfrust::Direction,
    script: harfrust::Script,
    language: Option<harfrust::Language>,
    features: Box<[harfrust::Feature]>,
    variations: Option<Box<[FontVariation]>>,
}

impl ShapePlanId {
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        // `harfrust::Language` wraps `SmallVec<[u8; 8]>`, spilling tags > 8 bytes to the heap.
        const INLINE_LANGUAGE_BYTES: usize = 8;
        let language_bytes = self.language.as_ref().map_or(0, |lang| {
            let len = lang.as_bytes().len();
            if len > INLINE_LANGUAGE_BYTES { len } else { 0 }
        });
        language_bytes
            + self.features.len() * size_of::<harfrust::Feature>()
            + self
                .variations
                .as_ref()
                .map_or(0, |v| v.len() * size_of::<FontVariation>())
    }
}

pub(crate) struct ShapePlanKey<'a> {
    /// The font collection's blob ID.
    font_blob_id: u64,
    /// The font's index in the font collection.
    font_index: u32,
    synthesis: &'a fontique::Synthesis,
    direction: harfrust::Direction,
    script: harfrust::Script,
    language: Option<harfrust::Language>,
    features: &'a [harfrust::Feature],
    variations: Option<&'a [FontVariation]>,
}

impl<'a> ShapePlanKey<'a> {
    pub(crate) const fn new(
        font_blob_id: u64,
        font_index: u32,
        synthesis: &'a fontique::Synthesis,
        direction: harfrust::Direction,
        script: harfrust::Script,
        language: Option<harfrust::Language>,
        features: &'a [harfrust::Feature],
        variations: Option<&'a [FontVariation]>,
    ) -> Self {
        Self {
            font_blob_id,
            font_index,
            synthesis,
            direction,
            script,
            language,
            features,
            variations,
        }
    }
}

impl<'a> Equivalent<ShapePlanId> for ShapePlanKey<'a> {
    #[inline(always)]
    fn equivalent(&self, key: &ShapePlanId) -> bool {
        self.font_blob_id == key.font_blob_id
            && self.font_index == key.font_index
            && *self.synthesis == key.synthesis
            && self.direction == key.direction
            && self.script == key.script
            && self.language == key.language
            && self.features.len() == key.features.len()
            && self.variations == key.variations.as_deref()
            && self
                .features
                .iter()
                .zip(key.features.iter())
                .all(|(a, b)| a == b)
    }
}

impl<'a> From<ShapePlanKey<'a>> for ShapePlanId {
    #[inline(always)]
    fn from(key: ShapePlanKey<'a>) -> Self {
        Self {
            font_blob_id: key.font_blob_id,
            font_index: key.font_index,
            synthesis: *key.synthesis,
            direction: key.direction,
            script: key.script,
            language: key.language,
            features: key.features.to_vec().into(),
            variations: key.variations.map(|v| v.to_vec().into()),
        }
    }
}

/// Minimum plain-ASCII runs on a cached `ShapePlan` before building an [`AsciiShapeTable`].
/// Deferring past initial single-run UI labels avoids synchronous OpenType table audits and
/// single-glyph `harfrust` probes on Frame 0 while warming quickly on short paragraphs and
/// repeated prose.
pub(crate) const ASCII_TABLE_WARMUP_RUNS: u8 = 8;

/// Plain-ASCII run byte length at or above which an [`AsciiShapeTable`] is built immediately on
/// the first run instead of waiting for [`ASCII_TABLE_WARMUP_RUNS`].
///
/// Building the 95-glyph table once is strictly cheaper than full-run `harfrust` shaping on
/// multi-kilobyte paragraphs and avoids losing the fast path after a `LayoutContext` reset.
pub(crate) const ASCII_TABLE_WARMUP_BYTES: usize = 2_048;

/// Explicit lazy state machine for per-`ShapePlan` ASCII fast-path eligibility
/// (Rune: `vendor/parley_engine.patch`).
pub(crate) enum AsciiTableState {
    /// Plain-ASCII runs seen so far on this `ShapePlan`; wait until
    /// [`ASCII_TABLE_WARMUP_RUNS`] before building the verified table.
    Cold(u8),
    /// Verified table ready for single-pass O(N) shaping.
    Ready(Box<AsciiShapeTable>),
    /// Plan uses AAT state machines, `trak`, or unsupported rules; always shape with `harfrust`.
    Ineligible,
}

struct AsciiTableEntry {
    epoch: u64,
    id: ShapePlanId,
    state: AsciiTableState,
}

/// Bounded LRU cache mapping [`ShapePlanId`] to [`AsciiTableState`]
/// (Rune: `vendor/parley_engine.patch`).
pub(crate) struct AsciiTableCache {
    entries: Vec<AsciiTableEntry>,
    epoch: u64,
    max_entries: usize,
}

impl AsciiTableCache {
    #[inline]
    pub(crate) const fn new(max_entries: usize) -> Self {
        Self {
            entries: Vec::new(),
            epoch: 0,
            max_entries,
        }
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, key: &ShapePlanKey<'_>) -> Option<&mut AsciiTableState> {
        let idx = self.entries.iter().position(|e| key.equivalent(&e.id))?;
        self.epoch += 1;
        let entry = &mut self.entries[idx];
        entry.epoch = self.epoch;
        Some(&mut entry.state)
    }

    pub(crate) fn insert_cold(&mut self, key: ShapePlanKey<'_>) {
        self.epoch += 1;
        let epoch = self.epoch;
        if self.entries.len() < self.max_entries {
            self.entries.push(AsciiTableEntry {
                epoch,
                id: key.into(),
                state: AsciiTableState::Cold(1),
            });
            return;
        }
        let lowest = self
            .entries
            .iter()
            .enumerate()
            .min_by_key(|(_, e)| e.epoch)
            .map_or(0, |(i, _)| i);
        let entry = &mut self.entries[lowest];
        entry.epoch = epoch;
        entry.id = key.into();
        entry.state = AsciiTableState::Cold(1);
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        self.entries.capacity() * size_of::<AsciiTableEntry>()
            + self
                .entries
                .iter()
                .map(|e| {
                    e.id.heap_bytes()
                        + match &e.state {
                            AsciiTableState::Ready(t) => {
                                size_of::<AsciiShapeTable>() + t.heap_bytes()
                            }
                            AsciiTableState::Cold(_) | AsciiTableState::Ineligible => 0,
                        }
                })
                .sum::<usize>()
    }
}
