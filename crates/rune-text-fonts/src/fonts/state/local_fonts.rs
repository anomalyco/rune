//! Per-[`FontState`] font-byte registration helpers (used by `TextSystem::add_font_bytes*`).

use std::ops::RangeInclusive;
use std::sync::Arc;

use super::FontState;
use crate::fonts::blob::FontBlob as Blob;
use crate::fonts::face_weights;

impl FontState {
    pub fn add_static_font_bytes(
        &mut self,
        slot: (&str, &str),
        bytes: &'static [u8],
    ) -> Vec<String> {
        self.add_static_font_bytes_with(slot, bytes, &[])
    }

    pub fn add_static_font_bytes_with(
        &mut self,
        slot: (&str, &str),
        bytes: &'static [u8],
        ranges: &[RangeInclusive<u32>],
    ) -> Vec<String> {
        let Some(blob) = crate::fonts::woff2::normalize_static_font(bytes) else {
            return Vec::new();
        };
        self.register_local_blob(slot, blob, ranges)
    }

    pub fn add_font_bytes_inner(
        &mut self,
        slot: (&str, &str),
        bytes: Arc<[u8]>,
    ) -> Vec<String> {
        self.add_font_bytes_with_inner(slot, bytes, &[])
    }

    pub fn add_font_bytes_with_inner(
        &mut self,
        slot: (&str, &str),
        bytes: Arc<[u8]>,
        ranges: &[RangeInclusive<u32>],
    ) -> Vec<String> {
        let Some(arc) = crate::fonts::woff2::decode_if_woff2(
            bytes,
            crate::fonts::full_faces::MAX_FONT_BYTES,
        ) else {
            return Vec::new();
        };
        self.register_local_blob(slot, Blob::from_arc_slice(arc), ranges)
    }

    fn register_local_blob(
        &mut self,
        slot: (&str, &str),
        blob: Blob,
        ranges: &[RangeInclusive<u32>],
    ) -> Vec<String> {
        let ids = face_weights::register_blob_normalized_with_ranges(
            &mut self.fonts,
            &mut self.family_aliases,
            blob,
            ranges,
        );
        let mut names = Vec::with_capacity(ids.len());
        for id in ids {
            if !self.fallbacks.own_families.contains(&id) {
                self.fallbacks.own_families.push(id);
            }
            if let Some(name) = self.fonts.family_name(id) {
                let owned = name.to_string();
                if !names.contains(&owned) {
                    names.push(owned);
                }
            }
        }
        if !names.is_empty() {
            if let Some(shared) = &self.shared_fonts {
                shared.bump_mutation_epoch();
            }
            self.fallbacks.clear_color_family_cache();
            self.sync_cjk_fallbacks(slot);
            self.drop_shaped();
            self.sync_fonts_gauge();
        }
        names
    }
}
