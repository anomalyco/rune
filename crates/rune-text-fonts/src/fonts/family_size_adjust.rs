//! Per-font-family size adjustment (CSS `@font-face { size-adjust }`), scoped strictly to runs
//! resolved to a face of that family (including colour emoji fonts).
//!
//! Glyphs from an adjusted family draw and advance at `factor` × the run's font size while the
//! enclosing line box keeps the run's own unadjusted metrics.

use std::cell::RefCell;
use std::collections::BTreeMap;

use rune_core::HashMap as FxHashMap;
use rune_font::{FontRef, name_id};

use super::FontState;
use super::aliases::{FamilyAliases, to_lowercase_owned};
use super::blob::BlobBytes;
use super::collection::{FamilyId, FontCollection as Collection};
use super::measure_scope;

pub use rune_text_types::font_types::{
    FamilySizeAdjustMap, combine_family_settings_hash, family_size_adjust_map_hash,
    normalize_family_feature_key, normalize_family_size_adjust,
};

/// Maximum cached `(blob_id, face_index)` -> size-adjust entries per `TextSystem`.
const MAX_BLOB_CACHE: usize = 512;

#[derive(Default)]
struct ChosenFamilySizeAdjust {
    epoch: u64,
    map: FamilySizeAdjustMap,
}

rune_core::tls::thread_local! {
    /// Per-thread per-family size adjustments chosen via [`set_family_size_adjust`],
    /// `Tx::set_family_size_adjust`, or `Runtime::set_family_size_adjust`.
    static CHOSEN_FAMILY_SIZE_ADJUST: RefCell<ChosenFamilySizeAdjust> = const {
        RefCell::new(ChosenFamilySizeAdjust { epoch: 0, map: BTreeMap::new() })
    };
}

/// Sets (or clears when `factor` is `1.0`, non-positive, or non-finite) the size adjustment
/// multiplier for `family` across every non-isolated [`TextSystem`] on this thread, advancing
/// [`crate::font_epoch`] and updating [`crate::measure`].
///
/// Glyphs from `family` (including the colour emoji family) draw and advance at `factor` × the
/// run's font size while the line box keeps the run's own metrics.
pub fn set_family_size_adjust(family: impl AsRef<str>, factor: f32) {
    choose_family_size_adjust(family.as_ref(), Some(factor));
}

/// Clears all per-family size adjustments previously set on this thread.
pub fn clear_family_size_adjust() {
    choose_all_family_size_adjust(FamilySizeAdjustMap::new());
}

/// Updates or clears a single family's size adjustment in the thread-local map.
#[doc(hidden)]
pub fn choose_family_size_adjust(family: &str, factor: Option<f32>) {
    let Some(key) = normalize_family_feature_key(family) else {
        return;
    };
    let norm = factor.and_then(normalize_family_size_adjust);
    let updated = CHOSEN_FAMILY_SIZE_ADJUST.with_borrow_mut(|chosen| {
        let changed = match norm {
            None => chosen.map.remove(&key).is_some(),
            Some(val) if chosen.map.get(&key).is_some_and(|cur| cur.to_bits() == val.to_bits()) => {
                false
            }
            Some(val) => {
                chosen.map.insert(key, val);
                true
            }
        };
        if changed {
            chosen.epoch += 1;
            super::families::bump_global_font_epoch();
            Some(chosen.map.clone())
        } else {
            None
        }
    });
    if let Some(map) = updated {
        measure_scope::note_family_size_adjust(&map);
    }
}

/// Replaces the thread-local per-family size adjustment map when it differs from the current map.
#[doc(hidden)]
pub fn choose_all_family_size_adjust(map: FamilySizeAdjustMap) {
    let updated = CHOSEN_FAMILY_SIZE_ADJUST.with_borrow_mut(|chosen| {
        if chosen.map == map {
            return None;
        }
        chosen.epoch += 1;
        chosen.map = map;
        super::families::bump_global_font_epoch();
        Some(chosen.map.clone())
    });
    if let Some(map) = updated {
        measure_scope::note_family_size_adjust(&map);
    }
}

pub fn chosen_snapshot() -> (u64, FamilySizeAdjustMap) {
    CHOSEN_FAMILY_SIZE_ADJUST.with_borrow(|c| (c.epoch, c.map.clone()))
}

#[inline]
pub fn chosen_epoch() -> u64 {
    CHOSEN_FAMILY_SIZE_ADJUST.with_borrow(|c| c.epoch)
}

fn lookup_face_size_adjust(
    map: &FamilySizeAdjustMap,
    aliases: &FamilyAliases,
    collection: &Collection,
    blob: &(impl BlobBytes + ?Sized),
    index: u32,
    family_id: Option<FamilyId>,
) -> Option<f32> {
    if let Some(fid) = family_id
        && let Some(name) = collection.family_name(fid)
    {
        let trimmed = name.trim();
        if !trimmed.is_empty()
            && let Some(&factor) = map.get(&to_lowercase_owned(trimmed))
        {
            return Some(factor);
        }
    }
    if crate::fonts::WEB_PLATFORM_TEXT {
        return None;
    }
    let face = FontRef::from_index(blob.blob_bytes(), index).ok()?;
    let names = face.name().ok()?;
    let ids = [name_id::TYPO_FAMILY, name_id::WWS_FAMILY, name_id::FAMILY];
    for id in ids {
        if let Some(name) = names.localized_strings(id).english_or_first() {
            let s = name.to_string();
            let trimmed = s.trim();
            if !trimmed.is_empty()
                && let Some(&factor) = map.get(&to_lowercase_owned(trimmed))
            {
                return Some(factor);
            }
        }
    }
    for id in ids {
        for name in names.localized_strings(id) {
            let s = name.to_string();
            let trimmed = s.trim();
            if !trimmed.is_empty()
                && let Some(&factor) = map.get(&to_lowercase_owned(trimmed))
            {
                return Some(factor);
            }
        }
    }
    for (reg_key, &factor) in map {
        let resolved = aliases.resolve_name(collection, reg_key);
        if resolved.as_ref() != reg_key.as_str() {
            let canon = to_lowercase_owned(resolved.as_ref().trim());
            if let Some(fid) = family_id
                && let Some(name) = collection.family_name(fid)
                && to_lowercase_owned(name.trim()) == canon
            {
                return Some(factor);
            }
            for id in ids {
                if let Some(name) = names.localized_strings(id).english_or_first()
                    && to_lowercase_owned(name.to_string().trim()) == canon
                {
                    return Some(factor);
                }
            }
        }
    }
    None
}

/// Resolves the registered `size-adjust` factor for `(blob, index)` using a bounded cache.
pub fn resolve_face_size_adjust(
    map: &FamilySizeAdjustMap,
    aliases: &FamilyAliases,
    collection: &Collection,
    blob: &(impl BlobBytes + ?Sized),
    index: u32,
    family_id: Option<FamilyId>,
    cache: &mut FxHashMap<(u64, u32), Option<f32>>,
) -> Option<f32> {
    if map.is_empty() {
        return None;
    }
    let key = (blob.blob_id(), index);
    if let Some(&cached) = cache.get(&key) {
        return cached;
    }
    let resolved = lookup_face_size_adjust(map, aliases, collection, blob, index, family_id);
    if cache.len() >= MAX_BLOB_CACHE {
        cache.clear();
    }
    cache.insert(key, resolved);
    resolved
}

impl FontState {
    /// Recomputes the combined cache-key hash of `family_features` and `family_size_adjust`.
    #[inline]
    pub fn refresh_family_settings_hash(&mut self) {
        self.family_features_hash =
            combine_family_settings_hash(&self.family_features, &self.family_size_adjust);
    }

    /// Sets (or clears when `factor` is `1.0`, non-positive, or non-finite) the size adjustment
    /// multiplier for `family` on this text system. Returns `true` iff the map changed.
    #[inline]
    pub fn set_family_size_adjust(&mut self, family: impl AsRef<str>, factor: f32) -> bool {
        self.set_family_size_adjust_inner(family.as_ref(), normalize_family_size_adjust(factor))
    }

    /// Removes any registered size adjustment for `family` on this text system.
    #[inline]
    pub fn clear_family_size_adjust(&mut self, family: impl AsRef<str>) -> bool {
        self.set_family_size_adjust_inner(family.as_ref(), None)
    }

    fn set_family_size_adjust_inner(&mut self, family: &str, factor: Option<f32>) -> bool {
        let Some(key) = normalize_family_feature_key(family) else {
            return false;
        };
        let changed = match factor {
            None => self.family_size_adjust.remove(&key).is_some(),
            Some(val)
                if self
                    .family_size_adjust
                    .get(&key)
                    .is_some_and(|cur| cur.to_bits() == val.to_bits()) =>
            {
                false
            }
            Some(val) => {
                self.family_size_adjust.insert(key, val);
                true
            }
        };
        if !changed {
            return false;
        }
        self.refresh_family_settings_hash();
        if !self.isolated {
            measure_scope::note_family_size_adjust(&self.family_size_adjust);
        }
        self.drop_shaped();
        true
    }

    /// Clears all per-family size adjustments on this text system.
    pub fn clear_all_family_size_adjust(&mut self) -> bool {
        if self.family_size_adjust.is_empty() {
            return false;
        }
        self.family_size_adjust.clear();
        self.refresh_family_settings_hash();
        if !self.isolated {
            measure_scope::note_family_size_adjust(&self.family_size_adjust);
        }
        self.drop_shaped();
        true
    }

    /// Registered size adjustment multiplier for `family`, or `None` when unadjusted (`1.0`).
    pub fn family_size_adjust(&self, family: impl AsRef<str>) -> Option<f32> {
        let key = normalize_family_feature_key(family.as_ref())?;
        self.family_size_adjust.get(&key).copied()
    }

    /// All registered per-family size adjustments on this text system.
    #[doc(hidden)]
    pub fn family_size_adjust_map(&self) -> &FamilySizeAdjustMap {
        &self.family_size_adjust
    }

    /// Updates this text system's per-family size adjustment map without touching measurement
    /// state, for `measure::with_text`'s thread-local measurer.
    pub fn apply_family_size_adjust(&mut self, map: &FamilySizeAdjustMap) {
        if self.family_size_adjust == *map {
            return;
        }
        self.family_size_adjust = map.clone();
        self.refresh_family_settings_hash();
        self.drop_shaped();
    }

    /// Whether the thread-local per-family size adjustment map changed since last followed.
    #[inline]
    pub fn family_size_adjust_behind(&self) -> bool {
        !self.isolated && chosen_epoch() != self.family_size_adjust_epoch
    }

    /// Follows any change made via [`set_family_size_adjust`] / [`choose_family_size_adjust`].
    pub fn follow_family_size_adjust(&mut self) -> bool {
        if self.isolated {
            return false;
        }
        let epoch = chosen_epoch();
        if epoch == self.family_size_adjust_epoch {
            return false;
        }
        let (epoch, map) = chosen_snapshot();
        self.family_size_adjust_epoch = epoch;
        if self.family_size_adjust == map {
            return false;
        }
        self.family_size_adjust = map;
        self.refresh_family_settings_hash();
        self.drop_shaped();
        true
    }

    /// Returns the registered size adjustment factor for `(blob, index)`, cached by
    /// `(blob.id(), index)`. Returns `None` immediately when no adjustments are registered.
    #[inline]
    pub fn face_family_size_adjust(
        &mut self,
        blob: &(impl BlobBytes + ?Sized),
        index: u32,
        family_id: Option<FamilyId>,
    ) -> Option<f32> {
        resolve_face_size_adjust(
            &self.family_size_adjust,
            &self.family_aliases,
            &self.fonts,
            blob,
            index,
            family_id,
            &mut self.family_size_adjust_blobs,
        )
    }
}
