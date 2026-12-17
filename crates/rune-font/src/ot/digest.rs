//! Precomputed conservative first-glyph digests for bounded format-3 contextual `GSUB` lookups.
//!
//! Passing a different [`FontRef`] to [`crate::ShapePlan::shape`] than the one compiled with is
//! unsupported; [`GsubDigests`] additionally checks an `O(1)` `GSUB` table signature and fails
//! closed (returning `&[]`) on any mismatch.

use alloc::vec::Vec;

use crate::be::{GlyphId, slice_at, tags, try_reserve, u16_at};
use crate::error::FontError;
use crate::ot::context::{MAX_CONTEXT_LENGTH, cov_at};
use crate::ot::gsub::Gsub;
use crate::ot::layout::{LookupEntry, LookupHeader};
use crate::sfnt::FontRef;

const DIGEST_WORDS: usize = 8;
const DIGEST_BITS: usize = DIGEST_WORDS * 64;
const DIGEST_MIN_SUBTABLES: usize = 4;
const DIGEST_MAX_SUBTABLES: usize = 256;
const DIGEST_MAX_COVERAGE_ENTRIES: usize = 512;
const MAX_PLAN_DIGESTS: usize = 1024;

/// Sentinel stored in [`LookupEntry::digest`] when a lookup has no digest.
pub(crate) const NO_DIGEST: u16 = u16::MAX;

/// Conservative 512-bit modular filter (`gid & 511`) over the union of first-input coverages of a
/// uniform format-3 contextual or chaining-contextual lookup.
///
/// False positives fall through to the normal matcher; false negatives cannot occur when
/// constructed via [`Self::try_build`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FirstGlyphDigest([u64; DIGEST_WORDS]);

impl FirstGlyphDigest {
    #[inline]
    pub(crate) const fn may_contain(&self, gid: GlyphId) -> bool {
        let bit = (gid.0 as usize) & (DIGEST_BITS - 1);
        (self.0[bit >> 6] & (1u64 << (bit & 63))) != 0
    }

    #[inline]
    fn insert(&mut self, gid: u16) {
        let bit = (gid as usize) & (DIGEST_BITS - 1);
        self.0[bit >> 6] |= 1u64 << (bit & 63);
    }

    fn insert_range(&mut self, start: u16, span: usize) {
        let mut pos = (start as usize) & (DIGEST_BITS - 1);
        let mut rem = span;
        while rem > 0 {
            let word = pos >> 6;
            let off = pos & 63;
            let take = rem.min(64 - off);
            let mask = if take == 64 {
                u64::MAX
            } else {
                ((1u64 << take) - 1) << off
            };
            self.0[word] |= mask;
            pos = (pos + take) & (DIGEST_BITS - 1);
            rem -= take;
        }
    }

    /// Builds a digest for `header` when every subtable resolves to `expected_kind` (format-3
    /// `SequenceContext` or `ChainedSequenceContext`) within strict entry and span bounds.
    ///
    /// Returns `None` if the lookup falls outside bounds, contains any malformed/mismatched
    /// subtable or coverage range, or saturates all 512 modular buckets.
    pub(crate) fn try_build(
        header: &LookupHeader<'_>,
        ext_type: u16,
        expected_kind: u16,
        is_chained: bool,
    ) -> Option<Self> {
        let sub_count = header.subtable_count as usize;
        if sub_count < DIGEST_MIN_SUBTABLES || sub_count > DIGEST_MAX_SUBTABLES {
            return None;
        }
        let mut digest = Self([0u64; DIGEST_WORDS]);
        let mut total_entries = 0usize;
        for s in 0..sub_count {
            let (kind, sub) = header.subtable(s, ext_type)?;
            if kind != expected_kind || u16_at(sub, 0)? != 3 {
                return None;
            }
            let (in_count, in_offs_pos) = if is_chained {
                let back_count = u16_at(sub, 2)? as usize;
                if back_count > MAX_CONTEXT_LENGTH {
                    return None;
                }
                let in_pos = 4 + back_count * 2;
                (u16_at(sub, in_pos)? as usize, in_pos + 2)
            } else {
                (u16_at(sub, 2)? as usize, 6)
            };
            if in_count == 0 || in_count > MAX_CONTEXT_LENGTH {
                return None;
            }
            let in_offs = slice_at(sub, in_offs_pos, in_count.checked_mul(2)?)?;
            let cov = cov_at(sub, in_offs, 0)?;
            digest.add_coverage(cov, &mut total_entries)?;
        }
        if digest.0.iter().all(|&w| w == u64::MAX) {
            return None;
        }
        Some(digest)
    }

    fn add_coverage(&mut self, cov: &[u8], total_entries: &mut usize) -> Option<()> {
        let fmt = u16_at(cov, 0)?;
        let count = u16_at(cov, 2)? as usize;
        *total_entries = total_entries.checked_add(count)?;
        if *total_entries > DIGEST_MAX_COVERAGE_ENTRIES {
            return None;
        }
        match fmt {
            1 => {
                let glyphs = slice_at(cov, 4, count.checked_mul(2)?)?;
                for i in 0..count {
                    self.insert(u16_at(glyphs, i * 2)?);
                }
                Some(())
            }
            2 => {
                let ranges = slice_at(cov, 4, count.checked_mul(6)?)?;
                for i in 0..count {
                    let base = i * 6;
                    let start = u16_at(ranges, base)?;
                    let end = u16_at(ranges, base + 2)?;
                    if start > end {
                        return None;
                    }
                    let span = usize::from(end - start) + 1;
                    if span >= DIGEST_BITS {
                        return None;
                    }
                    self.insert_range(start, span);
                }
                Some(())
            }
            _ => None,
        }
    }
}

/// `O(1)` fingerprint of a font's `GSUB` table record plus head/mid/tail bytes (so synthetic
/// fonts with a zeroed SFNT checksum and matching length are still distinguished).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GsubSig {
    checksum: u32,
    offset: u32,
    length: u32,
    head: u64,
    mid: u64,
    tail: u64,
}

#[inline]
fn sample_u64(data: &[u8], start: usize) -> u64 {
    let mut buf = [0u8; 8];
    let slice = &data[start..data.len().min(start + 8)];
    buf[..slice.len()].copy_from_slice(slice);
    u64::from_le_bytes(buf)
}

#[inline]
fn gsub_sig(font: &FontRef<'_>) -> Option<GsubSig> {
    let rec = font.table_record(tags::GSUB)?;
    let data = slice_at(font.data(), rec.offset as usize, rec.length as usize)?;
    Some(GsubSig {
        checksum: rec.checksum,
        offset: rec.offset,
        length: rec.length,
        head: sample_u64(data, 0),
        mid: sample_u64(data, data.len() / 2),
        tail: sample_u64(data, data.len().saturating_sub(8)),
    })
}

/// Per-`ShapePlan` table of deduplicated `GSUB` first-glyph digests guarded by `GsubSig`.
#[derive(Clone, Debug, Default)]
pub(crate) struct GsubDigests {
    sig: Option<GsubSig>,
    entries: Vec<FirstGlyphDigest>,
}

impl GsubDigests {
    pub(crate) fn build(
        gsub: Option<Gsub<'_>>,
        font: &FontRef<'_>,
        lookups: &mut [LookupEntry],
    ) -> Result<Self, FontError> {
        let Some(gsub) = gsub else {
            return Ok(Self::default());
        };
        let mut entries = Vec::new();
        populate_gsub_digests(&gsub, lookups, &mut entries)?;
        if entries.is_empty() {
            return Ok(Self::default());
        }
        let Some(sig) = gsub_sig(font) else {
            for entry in lookups {
                entry.digest = NO_DIGEST;
            }
            return Ok(Self::default());
        };
        Ok(Self {
            sig: Some(sig),
            entries,
        })
    }

    /// Returns the digest table when `font`'s `GSUB` signature matches; otherwise returns `&[]`
    /// so lookup execution falls back cleanly to the unfiltered matcher.
    #[inline]
    pub(crate) fn for_font(&self, font: &FontRef<'_>) -> &[FirstGlyphDigest] {
        if self.entries.is_empty() {
            return &[];
        }
        match self.sig {
            Some(expected) if gsub_sig(font) == Some(expected) => &self.entries,
            _ => &[],
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn clear(&mut self) {
        self.sig = None;
        self.entries.clear();
    }
}

fn populate_gsub_digests(
    gsub: &Gsub<'_>,
    lookups: &mut [LookupEntry],
    digests: &mut Vec<FirstGlyphDigest>,
) -> Result<(), FontError> {
    let mut last_idx: Option<u16> = None;
    let mut last_digest = NO_DIGEST;
    let mut built: Vec<(u16, u16)> = Vec::new();
    for entry in lookups {
        let idx = entry.index;
        if last_idx == Some(idx) {
            entry.digest = last_digest;
            continue;
        }
        let slot = if let Some(&(_, id)) = built.iter().find(|&&(i, _)| i == idx) {
            id
        } else if digests.len() < MAX_PLAN_DIGESTS
            && let Some(digest) = gsub.build_context_digest(idx)
        {
            let id = digests.len() as u16;
            try_reserve(digests, 1)?;
            digests.push(digest);
            try_reserve(&mut built, 1)?;
            built.push((idx, id));
            id
        } else {
            NO_DIGEST
        };
        entry.digest = slot;
        last_idx = Some(idx);
        last_digest = slot;
    }
    Ok(())
}
