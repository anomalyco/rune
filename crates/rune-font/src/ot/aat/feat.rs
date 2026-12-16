//! Apple AAT `feat` (feature name) table reader and OpenType-to-AAT feature selector mapping.

use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::be::{Tag, try_reserve, u16_at, u32_at};
use crate::error::FontError;
use crate::ot::aat::TAG_FEAT;
use crate::ot::features::Feature;

/// AAT `(feature_type, selector)` toggle applied to `morx` chain flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FeatureSelector {
    pub feature_type: u16,
    pub selector: u16,
    pub is_exclusive: bool,
}

/// Zero-copy AAT `feat` (feature name) table reader (v1.0).
#[derive(Clone, Copy, Debug)]
pub struct Feat<'a> {
    data: &'a [u8],
    count: u16,
}

impl<'a> Feat<'a> {
    /// Parses a `feat` table (version 1.0) from its raw bytes.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(TAG_FEAT);
        if data.len() < 12 {
            return Err(err);
        }
        if u32_at(data, 0) != Some(0x0001_0000) {
            return Err(FontError::UnsupportedFormat);
        }
        let count = u16_at(data, 4).ok_or(err)?;
        let needed = 12usize
            .checked_add(
                (count as usize)
                    .checked_mul(12)
                    .ok_or(FontError::Overflow)?,
            )
            .ok_or(FontError::Overflow)?;
        if needed > data.len() {
            return Err(err);
        }
        Ok(Self { data, count })
    }

    /// Returns `true` when `feature_type` is declared mutually exclusive in `feat`.
    pub fn is_exclusive(&self, feature_type: u16) -> bool {
        self.find_record(feature_type)
            .is_some_and(|(_, _, flags)| (flags & 0x8000) != 0)
    }

    /// Returns the default setting selector for `feature_type`, if listed.
    pub fn default_setting(&self, feature_type: u16) -> Option<u16> {
        let (n_settings, setting_off, flags) = self.find_record(feature_type)?;
        if n_settings == 0 {
            return None;
        }
        let idx = if (flags & 0x4000) != 0 {
            (flags & 0x00FF) as usize
        } else {
            0
        };
        if idx >= n_settings as usize {
            return None;
        }
        u16_at(self.data, (setting_off as usize).checked_add(idx * 4)?)
    }

    fn find_record(&self, feature_type: u16) -> Option<(u16, u32, u16)> {
        let mut lo = 0usize;
        let mut hi = self.count as usize;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let base = 12 + mid * 12;
            match u16_at(self.data, base)?.cmp(&feature_type) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => {
                    return Some((
                        u16_at(self.data, base + 2)?,
                        u32_at(self.data, base + 4)?,
                        u16_at(self.data, base + 8)?,
                    ));
                }
            }
        }
        None
    }
}

/// Converts global OpenType [`Feature`] overrides into AAT [`FeatureSelector`] entries.
///
/// Ranged (non-global) features are skipped here and resolved per cluster during `morx` execution.
pub fn collect_aat_selectors(
    features: &[Feature],
    feat: Option<&Feat<'_>>,
    out: &mut Vec<FeatureSelector>,
) -> Result<(), FontError> {
    out.clear();
    for f in features {
        if !f.is_global() {
            continue;
        }
        let Some(sel) = feature_to_selector(*f, feat) else {
            continue;
        };
        try_reserve(out, 1)?;
        out.push(sel);
    }
    Ok(())
}

/// Returns `true` when `features` contains a non-global entry mapping to an AAT feature.
#[inline]
pub(crate) fn has_ranged_aat_feature(features: &[Feature]) -> bool {
    features
        .iter()
        .any(|f| !f.is_global() && ot_tag_to_aat(f.tag).is_some())
}

/// Resolves a `morx` chain's flags for `cluster` by replaying matching entries in `features`.
pub(crate) fn resolve_cluster_chain_flags(
    default_flags: u32,
    feat_entries: &[u8],
    features: &[Feature],
    feat: Option<&Feat<'_>>,
    cluster: usize,
) -> u32 {
    let mut flags = default_flags;
    for &f in features {
        if f.contains_cluster(cluster)
            && let Some(sel) = feature_to_selector(f, feat)
        {
            flags = resolve_chain_flags(flags, feat_entries, core::slice::from_ref(&sel));
        }
    }
    flags
}

#[inline]
fn feature_to_selector(f: Feature, feat: Option<&Feat<'_>>) -> Option<FeatureSelector> {
    let (feature_type, on_sel, off_sel, default_excl) = ot_tag_to_aat(f.tag)?;
    Some(FeatureSelector {
        feature_type,
        selector: if f.value != 0 { on_sel } else { off_sel },
        is_exclusive: feat.map_or(default_excl, |t| t.is_exclusive(feature_type)),
    })
}

/// Applies `selectors` onto a `morx` chain's `default_flags` using its raw 12-byte feature table.
pub(crate) fn resolve_chain_flags(
    default_flags: u32,
    feat_entries: &[u8],
    selectors: &[FeatureSelector],
) -> u32 {
    if selectors.is_empty() {
        return default_flags;
    }
    let mut flags = default_flags;
    let count = feat_entries.len() / 12;
    for sel in selectors {
        if sel.is_exclusive {
            for i in 0..count {
                let base = i * 12;
                if u16_at(feat_entries, base) == Some(sel.feature_type)
                    && let Some(disable) = u32_at(feat_entries, base + 8)
                {
                    flags &= disable;
                }
            }
        }
        for i in 0..count {
            let base = i * 12;
            let (Some(ft), Some(setting), Some(enable), Some(disable)) = (
                u16_at(feat_entries, base),
                u16_at(feat_entries, base + 2),
                u32_at(feat_entries, base + 4),
                u32_at(feat_entries, base + 8),
            ) else {
                break;
            };
            if ft == 0 && setting == 1 {
                break;
            }
            if ft == sel.feature_type && setting == sel.selector {
                flags = (flags & disable) | enable;
            }
        }
    }
    flags
}

/// Maps common OpenType feature tags to `(feature_type, on_selector, off_selector, is_exclusive)`.
const fn ot_tag_to_aat(tag: Tag) -> Option<(u16, u16, u16, bool)> {
    let b = tag.to_bytes();
    if b[0] == b's' && b[1] == b's' && b[2].is_ascii_digit() && b[3].is_ascii_digit() {
        let n = (b[2] - b'0') as u16 * 10 + (b[3] - b'0') as u16;
        if n >= 1 && n <= 20 {
            return Some((35, n * 2, n * 2 + 1, false));
        }
    }
    let mapped = match &b {
        b"rlig" => (1, 0, 1, false),
        b"liga" => (1, 2, 3, false),
        b"dlig" => (1, 4, 5, false),
        b"clig" => (1, 18, 19, false),
        b"hlig" => (1, 20, 21, false),
        b"tnum" => (6, 0, 1, true),
        b"pnum" => (6, 1, 0, true),
        b"sups" => (10, 1, 0, true),
        b"subs" => (10, 2, 0, true),
        b"ordn" => (10, 3, 0, true),
        b"afrc" => (11, 1, 0, true),
        b"frac" => (11, 2, 0, true),
        b"zero" => (14, 4, 5, false),
        b"trad" => (20, 0, 1, true),
        b"smpl" => (20, 1, 0, true),
        b"jp78" => (20, 2, 0, true),
        b"jp83" => (20, 3, 0, true),
        b"jp90" => (20, 4, 0, true),
        b"jp04" => (20, 11, 0, true),
        b"hojo" => (20, 12, 0, true),
        b"nlck" => (20, 13, 0, true),
        b"onum" => (21, 0, 1, true),
        b"lnum" => (21, 1, 0, true),
        b"pwid" => (22, 0, 1, true),
        b"fwid" => (22, 1, 0, true),
        b"hwid" => (22, 2, 0, true),
        b"twid" => (22, 3, 0, true),
        b"qwid" => (22, 4, 0, true),
        b"ruby" => (28, 2, 3, false),
        b"ital" => (32, 2, 3, false),
        b"calt" => (36, 0, 1, false),
        b"swsh" | b"cswh" => (36, 2, 3, false),
        b"smcp" => (37, 1, 0, true),
        b"c2sc" => (38, 1, 0, true),
        _ => return None,
    };
    Some(mapped)
}
