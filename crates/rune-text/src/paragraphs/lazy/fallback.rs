//! Bounded on-demand shaping cache for deferred single-line `!can_shape` ASCII rows.

#![forbid(unsafe_code)]

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use crate::fonts::blob::FontBlob;

use super::ascii::AsciiShapePlan;

// One slot past `MAX_RANGE_SHAPED_LINES` (64) so a single intervening caret/hit query on an
// out-of-budget row does not evict a full 64-row budgeted selection's cached advances.
const MAX_FALLBACK_CACHE_ENTRIES: usize = 65;
const MAX_FALLBACK_CACHE_BYTES: usize = 16 * 1024;
const MAX_FALLBACK_CACHE_LINE_BYTES: usize = 512;
const MAX_RETAINED_BUFFER_CAPACITY: usize = 4096;

#[cfg(test)]
thread_local! {
    static FALLBACK_SHAPE_CALLS: Cell<usize> = const { Cell::new(0) };
    static FALLBACK_PLAN_BUILDS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_fallback_shape_calls() -> usize {
    FALLBACK_SHAPE_CALLS.with(|c| c.replace(0))
}

#[cfg(test)]
fn take_fallback_plan_builds() -> usize {
    FALLBACK_PLAN_BUILDS.with(|c| c.replace(0))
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

fn collect_ltr_atoms(
    gbuf: &rune_font::GlyphBuffer,
    slice: &[u8],
    plan: &AsciiShapePlan,
    guard: usize,
    has_pre: bool,
    post_first: Option<u8>,
) -> Option<Vec<(u32, f32)>> {
    let n = slice.len();
    let has_post = post_first.is_some();
    let min_needed = usize::from(has_pre) * guard + usize::from(has_post) * guard;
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
    let right_seam = post_first.map_or(0, |next| plan.table.pair_delta(slice[n - 1], next));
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
    Some(atoms)
}

/// Owned `(ShaperInstance, ShapePlan)` compiled for one face, fixed feature slice, LTR `latn`
/// script, no language tag, and `instance.coords()` normalized variation coordinates. Retaining
/// `ShaperInstance` preserves resolved `GSUB`/`GPOS` `FeatureVariations` indices (even for empty
/// coordinates) without heap-allocating when `coords` is empty.
struct CachedFallbackPlan {
    instance: rune_font::ShaperInstance,
    plan: rune_font::ShapePlan,
}

/// Face and feature snapshot retained behind `OnceCell<ShaperData>` with a single-entry cached
/// `(ShaperInstance, ShapePlan)`, a recycled bounded `UnicodeBuffer`, and bounded advance/atom
/// caches so offscreen horizontal queries (hit-test, caret, selection) on deferred single-line
/// `!can_shape` rows resolve exact shaped cluster advances without shaping during layout.
pub(crate) struct AsciiFallbackFace {
    blob: FontBlob,
    index: u32,
    font_size: f32,
    features: Box<[rune_font::Feature]>,
    shaper_data: OnceCell<rune_font::ShaperData>,
    shape_plan: RefCell<Option<CachedFallbackPlan>>,
    buffer: Cell<Option<rune_font::UnicodeBuffer>>,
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
            shape_plan: RefCell::new(None),
            buffer: Cell::new(None),
            adv_cache: RefCell::new(FallbackAdvanceCache::default()),
            atom_cache: RefCell::new(SpanAtomCache::default()),
        }
    }

    fn shape_cached(
        &self,
        font_ref: &rune_font::FontRef<'_>,
        coords: &[rune_font::F2Dot14],
        bytes: &[u8],
        pre_cp: &[u32],
        post_cp: &[u32],
    ) -> rune_font::GlyphBuffer {
        let data = self
            .shaper_data
            .get_or_init(|| rune_font::ShaperData::new(font_ref));
        if let Ok(mut guard) = self.shape_plan.try_borrow_mut() {
            let hit = guard
                .as_ref()
                .is_some_and(|cached| cached.instance.coords() == coords);
            if !hit {
                let instance = rune_font::ShaperInstance::from_coords(font_ref, coords);
                let shaper = data.shaper(font_ref).instance(Some(&instance)).build();
                #[cfg(test)]
                FALLBACK_PLAN_BUILDS.with(|c| c.set(c.get() + 1));
                let Ok(plan) = rune_font::ShapePlan::for_shaper(
                    &shaper,
                    rune_font::Direction::LeftToRight,
                    Some(rune_font::tags::LATN),
                    None,
                    &self.features,
                ) else {
                    return rune_font::GlyphBuffer::default();
                };
                *guard = Some(CachedFallbackPlan { instance, plan });
            }
            if let Some(cached) = guard.as_ref() {
                let shaper = data
                    .shaper(font_ref)
                    .instance(Some(&cached.instance))
                    .build();
                return self.shape_with_buffer(&shaper, Some(&cached.plan), bytes, pre_cp, post_cp);
            }
        }
        let instance = rune_font::ShaperInstance::from_coords(font_ref, coords);
        let shaper = data.shaper(font_ref).instance(Some(&instance)).build();
        self.shape_with_buffer(&shaper, None, bytes, pre_cp, post_cp)
    }

    fn shape_with_buffer(
        &self,
        shaper: &rune_font::Shaper<'_>,
        plan: Option<&rune_font::ShapePlan>,
        bytes: &[u8],
        pre_cp: &[u32],
        post_cp: &[u32],
    ) -> rune_font::GlyphBuffer {
        let mut buf = self.buffer.take().unwrap_or_default();
        buf.clear();
        buf.set_cluster_level(rune_font::BufferClusterLevel::MonotoneCharacters);
        buf.reserve(bytes.len());
        for (i, &b) in bytes.iter().enumerate() {
            buf.add(char::from(b), i as u32);
        }
        // Must run after `buf.add(...)` because `UnicodeBuffer::add` resets post-context.
        buf.set_pre_context_codepoints(pre_cp);
        buf.set_post_context_codepoints(post_cp);
        buf.set_direction(rune_font::Direction::LeftToRight);
        buf.set_script(rune_font::tags::LATN);
        let opts = rune_font::ShapeOptions::new()
            .plan(plan)
            .features(&self.features)
            .point_size(Some(self.font_size));
        shaper.shape(buf, opts)
    }

    fn recycle_buffer(&self, gbuf: rune_font::GlyphBuffer) {
        let retain_outputs = gbuf.info_capacity() <= MAX_RETAINED_BUFFER_CAPACITY
            && gbuf.position_capacity() <= MAX_RETAINED_BUFFER_CAPACITY;
        let buf = gbuf.clear();
        let cap = buf.capacity();
        if retain_outputs && cap > 0 && cap <= MAX_RETAINED_BUFFER_CAPACITY {
            self.buffer.set(Some(buf));
        }
    }

    pub(super) fn advance_bounds<'a>(
        &self,
        table: &'a crate::engine::ascii_table::AsciiShapeTable,
    ) -> Option<&'a crate::engine::ascii_table::AdvanceBounds> {
        if let Some(cached) = table.advance_bounds_state() {
            return cached;
        }
        if crate::fonts::WEB_PLATFORM_TEXT { return None; }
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
        if crate::fonts::WEB_PLATFORM_TEXT { return None; }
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
        if crate::fonts::WEB_PLATFORM_TEXT { return None; }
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
        if crate::fonts::WEB_PLATFORM_TEXT { return None; }
        let font_ref = rune_font::FontRef::from_index(self.blob.data(), self.index).ok()?;
        let gbuf = self.shape_cached(&font_ref, plan.table.normalized_coords(), bytes, &[], &[]);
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
        self.recycle_buffer(gbuf);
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
        if crate::fonts::WEB_PLATFORM_TEXT { return None; }
        let font_ref = rune_font::FontRef::from_index(self.blob.data(), self.index).ok()?;
        let pre_cp = pre_buf.map(u32::from);
        let post_cp = post_buf.map(u32::from);
        let gbuf = self.shape_cached(
            &font_ref,
            plan.table.normalized_coords(),
            slice,
            &pre_cp[..usize::from(pre_len)],
            &post_cp[..usize::from(post_len)],
        );
        let parsed = collect_ltr_atoms(
            &gbuf,
            slice,
            plan,
            guard,
            has_pre,
            has_post.then_some(post_buf[0]),
        );
        self.recycle_buffer(gbuf);
        let atoms: Rc<[(u32, f32)]> = Rc::from(parsed?);
        self.atom_cache.borrow_mut().insert(slice, pre_buf, pre_len, post_buf, post_len, &atoms);
        Some(atoms)
    }
}

#[cfg(test)]
#[path = "fallback_tests.rs"]
mod tests;
