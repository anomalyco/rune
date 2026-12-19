//! Bounded on-demand shaping cache for deferred single-line `!can_shape` ASCII rows.

#![forbid(unsafe_code)]

use std::cell::{OnceCell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use crate::fonts::blob::FontBlob;

use super::ascii::AsciiShapePlan;

const MAX_FALLBACK_CACHE_ENTRIES: usize = 64;
const MAX_FALLBACK_CACHE_BYTES: usize = 16 * 1024;
const MAX_FALLBACK_CACHE_LINE_BYTES: usize = 512;

#[cfg(test)]
thread_local! {
    static FALLBACK_SHAPE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_fallback_shape_calls() -> usize {
    FALLBACK_SHAPE_CALLS.with(|c| c.replace(0))
}

#[derive(Default)]
struct FallbackAdvanceCache {
    entries: VecDeque<(Box<[u8]>, Rc<[f32]>, f32)>,
    bytes: usize,
}

impl FallbackAdvanceCache {
    fn get(&self, key: &[u8]) -> Option<(Rc<[f32]>, f32)> {
        self.entries
            .iter()
            .find(|(k, _, _)| k.as_ref() == key)
            .map(|(_, a, w)| (Rc::clone(a), *w))
    }

    fn insert(&mut self, key: &[u8], advs: &Rc<[f32]>, line_adv: f32) {
        if key.len() > MAX_FALLBACK_CACHE_LINE_BYTES {
            return;
        }
        let cost = key.len() + advs.len() * std::mem::size_of::<f32>();
        while self.entries.len() >= MAX_FALLBACK_CACHE_ENTRIES
            || self.bytes + cost > MAX_FALLBACK_CACHE_BYTES
        {
            let Some((k, a, _)) = self.entries.pop_front() else {
                break;
            };
            self.bytes -= k.len() + a.len() * std::mem::size_of::<f32>();
        }
        self.bytes += cost;
        self.entries
            .push_back((Box::from(key), Rc::clone(advs), line_adv));
    }
}

/// Face and feature snapshot retained behind `OnceCell<ShaperData>` with a bounded advance
/// cache so offscreen horizontal queries (hit-test, caret, selection) on deferred single-line
/// `!can_shape` rows resolve exact shaped cluster advances without shaping during layout.
pub(super) struct AsciiFallbackFace {
    blob: FontBlob,
    index: u32,
    font_size: f32,
    features: Box<[rune_font::Feature]>,
    shaper_data: OnceCell<rune_font::ShaperData>,
    adv_cache: RefCell<FallbackAdvanceCache>,
}

impl AsciiFallbackFace {
    #[inline]
    pub(super) fn new(
        blob: FontBlob,
        index: u32,
        font_size: f32,
        features: Box<[rune_font::Feature]>,
    ) -> Self {
        Self {
            blob,
            index,
            font_size,
            features,
            shaper_data: OnceCell::new(),
            adv_cache: RefCell::new(FallbackAdvanceCache::default()),
        }
    }

    pub(super) fn exact_masks<'a>(
        &self,
        table: &'a crate::engine::ascii_table::AsciiShapeTable,
    ) -> Option<&'a crate::engine::ascii_table::ExactMasks> {
        if let Some(cached) = table.advance_bounds().and_then(crate::engine::ascii_table::AdvanceBounds::exact_masks_if_init) {
            return Some(cached);
        }
        let font_ref = rune_font::FontRef::from_index(self.blob.data(), self.index).ok()?;
        let out = table.exact_masks(&font_ref, &self.features);
        if out.is_some() {
            crate::engine::shaper::note_ascii_exact_masks_init();
        }
        out
    }

    pub(super) fn build_latin1(
        &self,
        plan: &AsciiShapePlan,
    ) -> Option<crate::engine::ascii_table::Latin1Table> {
        let font_ref = rune_font::FontRef::from_index(self.blob.data(), self.index).ok()?;
        let data = self
            .shaper_data
            .get_or_init(|| rune_font::ShaperData::new(&font_ref));
        let inst =
            rune_font::ShaperInstance::from_coords(&font_ref, plan.table.normalized_coords());
        let shaper = data.shaper(&font_ref).instance(Some(&inst)).build();
        crate::engine::ascii_table::Latin1Table::build(
            &font_ref,
            &plan.table,
            &shaper,
            &self.features,
            self.font_size,
        )
    }

    pub(super) fn shape_ltr_advances(
        &self,
        bytes: &[u8],
        plan: &AsciiShapePlan,
        budget: Option<&mut usize>,
    ) -> Option<(Rc<[f32]>, f32)> {
        let n = bytes.len();
        if n == 0 || u32::try_from(n).is_err() {
            return None;
        }
        // Check and consume the caller's budget before consulting `adv_cache` so cache
        // warming or eviction from unrelated caret/hit queries cannot alter which lines
        // receive shaped advances in a later budgeted selection query.
        if let Some(rem) = budget {
            if *rem == 0 {
                return None;
            }
            *rem -= 1;
        }
        if let Some(hit) = self.adv_cache.borrow().get(bytes) {
            return Some(hit);
        }
        #[cfg(test)]
        FALLBACK_SHAPE_CALLS.with(|c| c.set(c.get() + 1));
        let font_ref = rune_font::FontRef::from_index(self.blob.data(), self.index).ok()?;
        let data = self
            .shaper_data
            .get_or_init(|| rune_font::ShaperData::new(&font_ref));
        let inst =
            rune_font::ShaperInstance::from_coords(&font_ref, plan.table.normalized_coords());
        let shaper = data.shaper(&font_ref).instance(Some(&inst)).build();
        let mut buf = rune_font::UnicodeBuffer::default();
        buf.set_cluster_level(rune_font::BufferClusterLevel::MonotoneCharacters);
        buf.reserve(n);
        for (i, &b) in bytes.iter().enumerate() {
            buf.add(char::from(b), i as u32);
        }
        buf.set_direction(rune_font::Direction::LeftToRight);
        buf.set_script(rune_font::tags::LATN);
        let opts = rune_font::ShapeOptions::new()
            .features(&self.features)
            .point_size(Some(self.font_size));
        let gbuf = shaper.shape(buf, opts);
        let (infos, positions) = (gbuf.glyph_infos(), gbuf.glyph_positions());
        let (mut advs, mut line_adv) = (vec![0.0_f32; n], 0.0_f32);
        let mut emit = |cs: usize, ce: usize, raw_adv: f32| {
            if cs >= ce {
                return;
            }
            let atom = raw_adv + plan.extra_for(bytes[cs]);
            line_adv += atom;
            let count = ce - cs;
            advs[cs..ce].fill(if count > 1 {
                atom / (count as f32)
            } else {
                atom
            });
        };
        if infos.is_empty() {
            emit(0, n, 0.0);
        } else {
            let (mut cur_id, mut cur_start, mut cur_adv) = (infos[0].cluster, 0_usize, 0.0_f32);
            for (gi, gp) in infos.iter().zip(positions) {
                if gi.cluster != cur_id {
                    let end = (gi.cluster as usize).min(n);
                    emit(cur_start, end, cur_adv);
                    (cur_id, cur_start, cur_adv) = (gi.cluster, end, 0.0);
                }
                cur_adv += (gp.x_advance as f32) * plan.px_scale;
            }
            emit(cur_start, n, cur_adv);
        }
        let advs: Rc<[f32]> = Rc::from(advs);
        self.adv_cache.borrow_mut().insert(bytes, &advs, line_adv);
        Some((advs, line_adv))
    }
}
