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

const SPAN_CTX_LEN: usize = 5;

struct SpanAtomEntry {
    bytes: Box<[u8]>,
    pre: [u8; SPAN_CTX_LEN],
    post: [u8; SPAN_CTX_LEN],
    pre_len: u8,
    post_len: u8,
    atoms: Rc<[(u32, f32)]>,
}

#[derive(Default)]
struct SpanAtomCache {
    entries: VecDeque<SpanAtomEntry>,
    bytes: usize,
}

impl SpanAtomCache {
    fn get(
        &self,
        key: &[u8],
        pre: &[u8; SPAN_CTX_LEN],
        pre_len: u8,
        post: &[u8; SPAN_CTX_LEN],
        post_len: u8,
    ) -> Option<Rc<[(u32, f32)]>> {
        self.entries
            .iter()
            .find(|e| {
                e.pre_len == pre_len
                    && e.post_len == post_len
                    && e.bytes.as_ref() == key
                    && e.pre[..usize::from(pre_len)] == pre[..usize::from(pre_len)]
                    && e.post[..usize::from(post_len)] == post[..usize::from(post_len)]
            })
            .map(|e| Rc::clone(&e.atoms))
    }

    fn insert(
        &mut self,
        key: &[u8],
        pre: [u8; SPAN_CTX_LEN],
        pre_len: u8,
        post: [u8; SPAN_CTX_LEN],
        post_len: u8,
        atoms: &Rc<[(u32, f32)]>,
    ) {
        if key.len() > MAX_FALLBACK_CACHE_LINE_BYTES {
            return;
        }
        let cost = key.len() + atoms.len() * std::mem::size_of::<(u32, f32)>();
        while self.entries.len() >= MAX_FALLBACK_CACHE_ENTRIES
            || self.bytes + cost > MAX_FALLBACK_CACHE_BYTES
        {
            let Some(old) = self.entries.pop_front() else {
                break;
            };
            self.bytes -= old.bytes.len() + old.atoms.len() * std::mem::size_of::<(u32, f32)>();
        }
        self.bytes += cost;
        self.entries.push_back(SpanAtomEntry {
            bytes: Box::from(key),
            pre,
            post,
            pre_len,
            post_len,
            atoms: Rc::clone(atoms),
        });
    }
}

fn verify_guard_slice(
    infos: &[rune_font::GlyphInfo],
    positions: &[rune_font::GlyphPosition],
    slice: &[u8],
    table: &crate::engine::ascii_table::AsciiShapeTable,
    byte_base: usize,
    glyph_base: usize,
    guard: usize,
    pair_on_last: bool,
) -> bool {
    for k in 0..guard {
        let pos = byte_base + k;
        let b = slice[pos];
        let delta = if (pair_on_last || k + 1 < guard) && pos + 1 < slice.len() {
            table.pair_delta(b, slice[pos + 1])
        } else {
            0
        };
        let adv = table.base_x_advance(b).saturating_add(delta);
        let (info, gp) = (&infos[glyph_base + k], &positions[glyph_base + k]);
        if info.cluster != pos as u32
            || info.glyph_id != u32::from(table.glyph_id(b))
            || gp.x_offset != 0
            || gp.y_offset != 0
            || gp.y_advance != 0
            || gp.x_advance != adv
        {
            return false;
        }
    }
    true
}

/// Face and feature snapshot retained behind `OnceCell<ShaperData>` with a bounded advance
/// cache so offscreen horizontal queries (hit-test, caret, selection) on deferred single-line
/// `!can_shape` rows resolve exact shaped cluster advances without shaping during layout.
pub(crate) struct AsciiFallbackFace {
    blob: FontBlob,
    index: u32,
    font_size: f32,
    features: Box<[rune_font::Feature]>,
    shaper_data: OnceCell<rune_font::ShaperData>,
    adv_cache: RefCell<FallbackAdvanceCache>,
    atom_cache: RefCell<SpanAtomCache>,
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
            atom_cache: RefCell::new(SpanAtomCache::default()),
        }
    }

    pub(super) fn advance_bounds<'a>(
        &self,
        table: &'a crate::engine::ascii_table::AsciiShapeTable,
    ) -> Option<&'a crate::engine::ascii_table::AdvanceBounds> {
        if let Some(cached) = table.advance_bounds_state() {
            return cached;
        }
        let font_ref = rune_font::FontRef::from_index(self.blob.data(), self.index).ok()?;
        table.advance_bounds_with(&font_ref)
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

    pub(crate) fn shape_ltr_advances(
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

    /// Shapes a printable-ASCII LTR dirty span with up to 5 bytes of surrounding context, verifies
    /// untouched boundary guards when `pre` or `post` is non-empty, applies any right-seam pair
    /// kerning delta, and returns cached unsplit `(end_byte, atom_advance)` pairs matching
    /// `emit_shaped_run` to 0 ULP.
    pub(crate) fn shape_ltr_atoms(
        &self,
        slice: &[u8],
        pre: &[u8],
        post: &[u8],
        plan: &AsciiShapePlan,
    ) -> Option<Rc<[(u32, f32)]>> {
        let n = slice.len();
        if n == 0 || u32::try_from(n).is_err() {
            return None;
        }
        let guard = usize::from(plan.table.segment_guard());
        let has_pre = !pre.is_empty();
        let has_post = !post.is_empty();
        if (has_pre || has_post) && guard == 0 {
            return None;
        }
        let min_needed = usize::from(has_pre) * guard + usize::from(has_post) * guard;
        if n < min_needed {
            return None;
        }
        let (mut pre_buf, mut post_buf) = ([0_u8; SPAN_CTX_LEN], [0_u8; SPAN_CTX_LEN]);
        let pre_len = pre.len().min(SPAN_CTX_LEN) as u8;
        for (i, &b) in pre.iter().rev().take(SPAN_CTX_LEN).enumerate() {
            pre_buf[i] = b;
        }
        let post_len = post.len().min(SPAN_CTX_LEN) as u8;
        for (i, &b) in post.iter().take(SPAN_CTX_LEN).enumerate() {
            post_buf[i] = b;
        }
        if let Some(hit) = self.atom_cache.borrow().get(slice, &pre_buf, pre_len, &post_buf, post_len) {
            return Some(hit);
        }
        let font_ref = rune_font::FontRef::from_index(self.blob.data(), self.index).ok()?;
        let data = self.shaper_data.get_or_init(|| rune_font::ShaperData::new(&font_ref));
        let inst = rune_font::ShaperInstance::from_coords(&font_ref, plan.table.normalized_coords());
        let shaper = data.shaper(&font_ref).instance(Some(&inst)).build();
        let mut buf = rune_font::UnicodeBuffer::default();
        buf.set_cluster_level(rune_font::BufferClusterLevel::MonotoneCharacters);
        buf.reserve(n);
        for (i, &b) in slice.iter().enumerate() {
            buf.add(char::from(b), i as u32);
        }
        if pre_len > 0 {
            let pre_cp = pre_buf.map(u32::from);
            buf.set_pre_context_codepoints(&pre_cp[..usize::from(pre_len)]);
        }
        if post_len > 0 {
            let post_cp = post_buf.map(u32::from);
            buf.set_post_context_codepoints(&post_cp[..usize::from(post_len)]);
        }
        buf.set_direction(rune_font::Direction::LeftToRight);
        buf.set_script(rune_font::tags::LATN);
        let opts = rune_font::ShapeOptions::new()
            .features(&self.features)
            .point_size(Some(self.font_size));
        let gbuf = shaper.shape(buf, opts);
        let (infos, positions) = (gbuf.glyph_infos(), gbuf.glyph_positions());
        if infos.is_empty() || infos.len() != positions.len() || infos.len() < min_needed {
            return None;
        }
        if has_pre && !verify_guard_slice(infos, positions, slice, &plan.table, 0, 0, guard, true) {
            return None;
        }
        if has_post
            && !verify_guard_slice(
                infos,
                positions,
                slice,
                &plan.table,
                n - guard,
                infos.len() - guard,
                guard,
                false,
            )
        {
            return None;
        }
        let right_seam = if has_post {
            plan.table.pair_delta(slice[n - 1], post_buf[0])
        } else {
            0
        };
        let mut atoms: Vec<(u32, f32)> = Vec::with_capacity(infos.len());
        let mut push_atom = |cs: usize, ce: usize, raw_adv: f32| -> Option<()> {
            if cs >= ce {
                return Some(());
            }
            if ce - cs > 1 && slice[cs..ce].contains(&b' ') {
                return None;
            }
            let atom = raw_adv + plan.extra_for(slice[cs]);
            if !(atom.is_finite() && atom > 0.0) {
                return None;
            }
            atoms.push((ce as u32, atom));
            Some(())
        };
        let last_idx = infos.len() - 1;
        let (mut cur_id, mut cur_start, mut cur_adv) = (infos[0].cluster, 0_usize, 0.0_f32);
        for (idx, (gi, gp)) in infos.iter().zip(positions).enumerate() {
            if gi.cluster != cur_id {
                let end = (gi.cluster as usize).min(n);
                if end < cur_start {
                    return None;
                }
                push_atom(cur_start, end, cur_adv)?;
                (cur_id, cur_start, cur_adv) = (gi.cluster, end, 0.0);
            }
            let x_adv = if idx == last_idx {
                gp.x_advance.saturating_add(right_seam)
            } else {
                gp.x_advance
            };
            cur_adv += (x_adv as f32) * plan.px_scale;
        }
        push_atom(cur_start, n, cur_adv)?;
        if atoms.last().is_none_or(|&(end, _)| end as usize != n) {
            return None;
        }
        let atoms: Rc<[(u32, f32)]> = Rc::from(atoms);
        self.atom_cache.borrow_mut().insert(slice, pre_buf, pre_len, post_buf, post_len, &atoms);
        Some(atoms)
    }
}
