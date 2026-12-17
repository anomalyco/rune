//! Precomputed conservative first-glyph digests for bounded format-3 contextual `GSUB` lookups.
//!
//! Passing a different [`crate::FontRef`] to [`crate::ShapePlan::shape`] than the one compiled with
//! is unsupported; [`GsubDigests`] additionally verifies a full-table 128-bit `GSUB` content
//! fingerprint (cached on [`crate::ShaperData`] for `O(1)` checks) and fails closed on mismatch.

use alloc::vec::Vec;

use crate::be::{GlyphId, slice_at, tags, try_reserve, u16_at};
use crate::error::FontError;
use crate::ot::context::{MAX_CONTEXT_LENGTH, cov_at};
use crate::ot::gsub::Gsub;
use crate::ot::layout::{LookupEntry, LookupHeader};
use crate::ot::shaper::TableView;

const DIGEST_WORDS: usize = 8;
const DIGEST_BITS: usize = DIGEST_WORDS * 64;
const DIGEST_MIN_DIRECT_SUBTABLES: usize = 1;
const DIGEST_MIN_SUBTABLES: usize = 4;
const DIGEST_MAX_SUBTABLES: usize = 256;
const DIGEST_MAX_COVERAGE_ENTRIES: usize = 512;
const MAX_PLAN_DIGESTS: usize = 1024;

/// Sentinel stored in [`LookupEntry::digest`] when a lookup has no digest.
pub(crate) const NO_DIGEST: u16 = u16::MAX;

/// `GSUB` lookup kind eligible for a precomputed [`FirstGlyphDigest`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DigestKind {
    Single,
    Ligature,
    Context,
    ChainContext,
}

/// Conservative 512-bit modular filter (`gid & 511`) over the union of first-input coverages of a
/// uniform `SingleSubst` (formats 1/2), `LigatureSubst` (format 1), or format-3 contextual /
/// chaining-contextual lookup.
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

    /// Builds a digest for `header` when every subtable resolves to `expected_kind` (`SingleSubst`
    /// formats 1/2, `LigatureSubst` format 1, or format-3 `SequenceContext` /
    /// `ChainedSequenceContext`) within strict entry and span bounds.
    ///
    /// Returns `None` if the lookup falls outside bounds, contains any malformed/mismatched
    /// subtable or coverage range (including null/OOB coverage offsets), or saturates all 512
    /// modular buckets.
    pub(crate) fn try_build(
        header: &LookupHeader<'_>,
        ext_type: u16,
        expected_kind: u16,
        digest_kind: DigestKind,
    ) -> Option<Self> {
        let min_subtables = match digest_kind {
            DigestKind::Single | DigestKind::Ligature => DIGEST_MIN_DIRECT_SUBTABLES,
            DigestKind::Context | DigestKind::ChainContext => DIGEST_MIN_SUBTABLES,
        };
        let sub_count = header.subtable_count as usize;
        if sub_count < min_subtables || sub_count > DIGEST_MAX_SUBTABLES {
            return None;
        }
        let mut digest = Self([0u64; DIGEST_WORDS]);
        let mut total_entries = 0usize;
        for s in 0..sub_count {
            let (kind, sub) = header.subtable(s, ext_type)?;
            if kind != expected_kind {
                return None;
            }
            let fmt = u16_at(sub, 0)?;
            let cov = match digest_kind {
                DigestKind::Single => {
                    if !matches!(fmt, 1 | 2) {
                        return None;
                    }
                    cov_at(sub, slice_at(sub, 2, 2)?, 0)?
                }
                DigestKind::Ligature => {
                    if fmt != 1 {
                        return None;
                    }
                    cov_at(sub, slice_at(sub, 2, 2)?, 0)?
                }
                DigestKind::Context | DigestKind::ChainContext => {
                    if fmt != 3 {
                        return None;
                    }
                    let (in_count, in_offs_pos) = if digest_kind == DigestKind::ChainContext {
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
                    cov_at(sub, in_offs, 0)?
                }
            };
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

const MAX_GSUB_HASH_BYTES: usize = 2 * 1024 * 1024;

/// Deterministic 128-bit full-table content fingerprint of a `GSUB` table plus its byte length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GsubSig {
    length: u32,
    lo: u64,
    hi: u64,
}

#[inline]
const fn mix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Computes a deterministic full-table 128-bit fingerprint of `data`, returning `None` when `data`
/// exceeds [`MAX_GSUB_HASH_BYTES`].
pub(crate) fn hash_gsub(data: &[u8]) -> Option<GsubSig> {
    if data.len() > MAX_GSUB_HASH_BYTES {
        return None;
    }
    let length = u32::try_from(data.len()).ok()?;
    let mut lo = 0x243f_6a88_85a3_08d3u64 ^ u64::from(length);
    let mut hi = 0x1319_8a2e_0370_7344u64 ^ u64::from(length).rotate_left(32);
    let mut chunks = data.chunks_exact(16);
    for chunk in chunks.by_ref() {
        let a = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        let b = u64::from_le_bytes([
            chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], chunk[13], chunk[14], chunk[15],
        ]);
        lo = (lo ^ a).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(27);
        hi = (hi ^ b).wrapping_mul(0xbf58_476d_1ce4_e5b9).rotate_left(31);
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut tail = [0u8; 16];
        tail[..rem.len()].copy_from_slice(rem);
        let a = u64::from_le_bytes([
            tail[0], tail[1], tail[2], tail[3], tail[4], tail[5], tail[6], tail[7],
        ]);
        let b = u64::from_le_bytes([
            tail[8], tail[9], tail[10], tail[11], tail[12], tail[13], tail[14], tail[15],
        ]);
        lo = (lo ^ a).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        hi = (hi ^ b).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    }
    Some(GsubSig {
        length,
        lo: mix64(lo ^ hi.rotate_left(17)),
        hi: mix64(hi ^ lo.rotate_left(41)),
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
        tv: TableView<'_>,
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
        let sig = if let Some(data) = tv.data {
            data.gsub_sig
        } else {
            tv.font.table_data(tags::GSUB).and_then(hash_gsub)
        };
        let Some(sig) = sig else {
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

    /// Returns the digest table when `tv` carries a [`crate::ShaperData`] whose cached full-table
    /// `GSUB` fingerprint matches; otherwise returns `&[]` in `O(1)` time so lookup execution
    /// falls back cleanly to the unfiltered matcher without re-hashing `GSUB` per call.
    ///
    /// Callers reusing a [`crate::ShapePlan`] across runs should shape via [`crate::Shaper`]
    /// (backed by a cached [`crate::ShaperData`]) to enable digest filtering; uncached
    /// [`crate::ShapePlan::shape`] / [`crate::ShapePlan::shape_scaled`] calls skip digests.
    #[inline]
    pub(crate) fn for_view(&self, tv: TableView<'_>) -> &[FirstGlyphDigest] {
        match (self.sig, tv.data) {
            (Some(expected), Some(data)) if data.gsub_sig == Some(expected) => &self.entries,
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
