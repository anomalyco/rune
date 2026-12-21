use super::super::classify::{COMPACT_MAX_STYLES, GlyphStyleKey, classify_glyph_instance};
use std::ops::Range;

use super::released_spatial::ReleasedSpatial;
use super::{
    CompactGlyphInstance, CompactGlyphRun, CompactGlyphStyle, EFFECTIVE_MIN_RUN, StyleBlockTable,
};
use crate::{Instance, Kind};

/// Maximum nested pure in-place `Kind::Layer` scopes admitted into `24 B` compact glyph packing.
pub(super) const MAX_INLINE_LAYER_DEPTH: usize = 32;

const _: () = {
    assert!(MAX_INLINE_LAYER_DEPTH <= u8::MAX as usize);
};

/// Rollback snapshot captured on entering an in-place `Kind::Layer` scope so if a direct child
/// `Kind::Layer` uses a non-normal `BlendMode` (causing `layers/plan/decide.rs` to isolate this
/// scope offscreen via `scopes_blend`), any runs packed inside this scope roll back cleanly.
#[derive(Clone, Copy)]
struct InlineScopeSnap {
    runs: usize,
    glyphs: usize,
    styles: usize,
    block: u32,
    has_lcd_runs: bool,
}

impl InlineScopeSnap {
    const EMPTY: Self = Self {
        runs: 0,
        glyphs: 0,
        styles: 0,
        block: 0,
        has_lcd_runs: false,
    };
}

/// Whether a `Kind::Layer` marker is a finite integer-scissor clip scope guaranteed to draw
/// inline into `target == None` (`Disposition::Inline`) via hardware scissor (matching
/// `layers/plan/decide.rs`, e.g. scrolled timeline / viewport / retained-layer outer clip scopes),
/// so glyphs inside it can safely use the `24 B` compact glyph pipeline.
#[inline]
pub(super) fn layer_is_compact_inline(inst: &Instance) -> bool {
    inst.spatial_id() == 0
        && inst.params[3] == 0.0
        && inst.fill[3].clamp(0.0, 1.0) == 1.0
        && inst.layer_blend() == crate::Blend::SourceOver
        && inst.layer_blend_mode().is_normal()
        && !inst.layer_isolated()
        && rune_paint::layer_blur_sigma(inst.params[2]) == 0.0
        && inst.fade[3] == 0
        && inst.clip != crate::NO_CLIP
        && rune_paint::is_scissor_clip(inst.clip, inst.fade)
        && inst.clip[2] > inst.clip[0]
        && inst.clip[3] > inst.clip[1]
        && inst.layer_transform().is_none()
        && inst.radii[3] == 0.0
}


/// Explicit LCD-eligibility sync basis recorded when a [`CompactGlyphPlan`] was last evaluated
/// for the current instance stream.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompactSyncBasis {
    /// Plan has not yet been evaluated against the current stream (initial, cleared, or forgotten).
    #[default]
    Unset,
    /// Plan was evaluated under `(effective_lcd, lcd_pipeline_built)`.
    Evaluated {
        effective_lcd: bool,
        lcd_pipeline_built: bool,
    },
}

/// Pure CPU planner & packer for one frame's `24 B` compact gray and LCD atlas glyph stream.
#[derive(Default, Debug)]
pub struct CompactGlyphPlan {
    pub runs: Vec<CompactGlyphRun>,
    pub glyphs: Vec<CompactGlyphInstance>,
    pub styles: Vec<CompactGlyphStyle>,
    pub style_blocks: u32,
    /// Per-run style count (`1..=COMPACT_MAX_STYLES`) in `run.style_block` immediately after
    /// `runs[i]` was committed, enabling O(log R) prefix retention in [`Self::pack_from_with_lcd`].
    run_block_lens: Vec<u8>,
    /// Open in-place `Kind::Layer` depth (`0..=MAX_INLINE_LAYER_DEPTH`) at the end of `runs[i]`,
    /// enabling O(log R) prefix retention inside scrolled in-place layers.
    run_inline_depth: Vec<u8>,
    /// Reusable per-candidate classified style keys populated once in `pack_tail` and consumed
    /// directly by `flush_candidate` (eliminating double `classify_glyph_instance` per glyph).
    cand_keys: Vec<GlyphStyleKey>,
    /// Length of the `instances` slice from which this plan was packed (`0` when cleared).
    packed_len: usize,
    /// Whether this plan was packed with LCD atlas runs admitted.
    packed_allow_lcd: bool,
    /// Whether `self.runs` contains any `is_lcd == true` run.
    has_lcd_runs: bool,
    /// Sync basis recorded by `prepare_compact_glyphs` so unchanged gray-only or short-LCD
    /// frames do not repack on every frame while `lcd_pipeline` stays `Unbuilt`.
    sync_basis: CompactSyncBasis,
    /// Run spatial slots kept across [`Self::release_cpu_payload`]; `Resident` otherwise.
    released_spatial: ReleasedSpatial,
    /// Lowered `Kind::Shadow` vertex buffer retained across frames under `Uber::FlatCore`.
    #[cfg(not(any(feature = "uber-shaders", test)))]
    pub(crate) flat_shadows: Option<crate::draw::flat_shadows::FlatShadows>,
}

impl CompactGlyphPlan {
    pub fn clear(&mut self) {
        self.runs.clear();
        self.run_block_lens.clear();
        self.run_inline_depth.clear();
        self.glyphs.clear();
        self.styles.clear();
        self.cand_keys.clear();
        self.style_blocks = 0;
        self.packed_len = 0;
        self.packed_allow_lcd = false;
        self.has_lcd_runs = false;
        self.sync_basis = CompactSyncBasis::Unset;
        self.released_spatial = ReleasedSpatial::Resident;
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// Total number of compact glyph vertices represented by `self.runs`, even after
    /// [`Self::release_cpu_payload`] drops the CPU `glyphs`/`styles`/`cand_keys` buffers on idle.
    #[inline]
    pub fn uploaded_glyph_count(&self) -> usize {
        self.runs
            .last()
            .map_or(0, |r| (r.compact_start as usize) + (r.len() as usize))
    }

    /// Releases the CPU vertex, style, and candidate-key scratch arrays while keeping `runs` and
    /// `style_blocks` intact for GPU drawing and residency accounting, and each run's spatial slot
    /// (`2 B` per run, `0 B` when no glyph is spatially tagged) for [`Self::spatial_slots_all`].
    /// Subsequent incremental [`Self::pack_from_with_lcd`] calls fall back cleanly to
    /// [`Self::pack_with_lcd`].
    pub fn release_cpu_payload(&mut self) {
        if !self.glyphs.is_empty() {
            self.released_spatial = ReleasedSpatial::capture(&self.runs, &self.glyphs);
        }
        self.glyphs = Vec::new();
        self.styles = Vec::new();
        self.cand_keys = Vec::new();
    }

    /// Whether every compact glyph in `compact` sits in a spatial slot `allows` accepts: checked
    /// per glyph while the CPU payload is resident and per run after
    /// [`Self::release_cpu_payload`]. Fails closed for a range neither covers and for a released
    /// run spanning several slots.
    pub(crate) fn spatial_slots_all(
        &self,
        compact: Range<u32>,
        mut allows: impl FnMut(u16) -> bool,
    ) -> bool {
        if let Some(glyphs) = self.glyphs.get(compact.start as usize..compact.end as usize) {
            return glyphs.iter().all(|g| allows((g.style_index >> 8) as u16));
        }
        self.glyphs.is_empty()
            && compact.start < compact.end
            && compact.end as usize <= self.uploaded_glyph_count()
            && self.released_spatial.all(&self.runs, compact, allows)
    }

    #[inline]
    pub const fn packed_allow_lcd(&self) -> bool {
        self.packed_allow_lcd
    }

    #[inline]
    pub const fn has_lcd_runs(&self) -> bool {
        self.has_lcd_runs
    }

    #[inline]
    pub const fn sync_basis(&self) -> CompactSyncBasis {
        self.sync_basis
    }

    #[inline]
    pub fn note_sync_basis(&mut self, effective_lcd: bool, lcd_pipeline_built: bool) {
        self.sync_basis = CompactSyncBasis::Evaluated {
            effective_lcd,
            lcd_pipeline_built,
        };
    }

    #[inline]
    pub const fn matches_sync_basis(&self, effective_lcd: bool, lcd_pipeline_built: bool) -> bool {
        #[cfg(not(any(feature = "uber-shaders", test)))]
        {
            let _ = (effective_lcd, lcd_pipeline_built);
            false
        }
        #[cfg(any(feature = "uber-shaders", test))]
        {
            matches!(
                self.sync_basis,
                CompactSyncBasis::Evaluated {
                    effective_lcd: e,
                    lcd_pipeline_built: b,
                } if e == effective_lcd && b == lcd_pipeline_built
            )
        }
    }

    /// Scans `instances` in a single pass and packs every root-level (`layer_depth == 0`)
    /// contiguous run of `>= EFFECTIVE_MIN_RUN` eligible gray glyphs on the same atlas page.
    /// Reuses existing `Vec` capacities across frames.
    pub fn pack(&mut self, instances: &[Instance]) {
        self.pack_with_lcd(instances, false);
    }

    /// Scans `instances` in a single pass and packs every root-level or pure in-place
    /// `Kind::Layer` contiguous run of `>= EFFECTIVE_MIN_RUN` eligible gray (and, when
    /// `allow_lcd` is true, subpixel LCD atlas) glyphs on the same atlas page.
    pub fn pack_with_lcd(&mut self, instances: &[Instance], allow_lcd: bool) {
        self.clear();
        self.packed_len = instances.len();
        self.packed_allow_lcd = allow_lcd;
        if instances.len() < EFFECTIVE_MIN_RUN {
            return;
        }
        let _ = self.pack_tail(instances, 0, StyleBlockTable::new(), 0, allow_lcd, 0);
    }

    /// Incrementally re-packs `instances` from the last committed run strictly before
    /// `first_dirty` (`run.wide_end < first_dirty`), preserving `self.packed_allow_lcd`.
    pub fn pack_from(&mut self, instances: &[Instance], first_dirty: usize) -> usize {
        self.pack_from_with_lcd(instances, first_dirty, self.packed_allow_lcd)
    }

    /// Incrementally re-packs `instances` under `allow_lcd` from the last committed run strictly
    /// before `first_dirty`, retaining the unchanged prefix of `runs`, `glyphs`, and `styles`
    /// with bit-identical output to a fresh [`Self::pack_with_lcd`].
    ///
    /// Returns the number of leading `CompactGlyphInstance`s in `self.glyphs` retained unchanged
    /// from the previous plan (`0` when a full repack ran).
    pub fn pack_from_with_lcd(
        &mut self,
        instances: &[Instance],
        first_dirty: usize,
        allow_lcd: bool,
    ) -> usize {
        if instances.len() < EFFECTIVE_MIN_RUN {
            self.clear();
            self.packed_len = instances.len();
            self.packed_allow_lcd = allow_lcd;
            return 0;
        }
        if allow_lcd != self.packed_allow_lcd {
            self.pack_with_lcd(instances, allow_lcd);
            return 0;
        }
        let meta_ok = self.runs.len() == self.run_block_lens.len()
            && self.runs.len() == self.run_inline_depth.len();
        let effective_dirty = first_dirty.min(self.packed_len).min(instances.len());
        // Only runs strictly before `effective_dirty` are immune to boundary merges or style
        // absorption with a changed instance at `effective_dirty`.
        let mut keep_runs = if effective_dirty == 0 || !meta_ok {
            0
        } else {
            self.runs
                .partition_point(|r| (r.wide_end as usize) < effective_dirty)
        };
        let can_reclip = meta_ok
            && self.packed_len == instances.len()
            && keep_runs < self.runs.len()
            && self.glyphs.len() == self.uploaded_glyph_count()
            && !self.styles.is_empty();
        if can_reclip {
            let prefix_ok = keep_runs == 0 || {
                let last = self.runs[keep_runs - 1];
                let rg = (last.compact_start as usize) + (last.len() as usize);
                let bl = self.run_block_lens[keep_runs - 1] as usize;
                let bb = (last.style_block as usize) * COMPACT_MAX_STYLES;
                rg <= self.glyphs.len()
                    && bl <= COMPACT_MAX_STYLES
                    && (self.run_inline_depth[keep_runs - 1] as usize) <= MAX_INLINE_LAYER_DEPTH
                    && bb + bl <= self.styles.len()
                    && (last.wide_end as usize) <= instances.len()
            };
            if prefix_ok {
                keep_runs = self.try_reclip_runs(instances, keep_runs, allow_lcd);
            }
        }
        if keep_runs == 0 {
            self.pack_with_lcd(instances, allow_lcd);
            return 0;
        }

        let last_kept = self.runs[keep_runs - 1];
        let retained_glyphs = (last_kept.compact_start as usize) + (last_kept.len() as usize);
        let cur_block = last_kept.style_block;
        let block_len = self.run_block_lens[keep_runs - 1] as usize;
        let inherited_depth = self.run_inline_depth[keep_runs - 1] as usize;
        let block_base = (cur_block as usize) * COMPACT_MAX_STYLES;
        let kept_styles = block_base + block_len;
        let resume_at = last_kept.wide_end as usize;

        if retained_glyphs > self.glyphs.len()
            || block_len > COMPACT_MAX_STYLES
            || inherited_depth > MAX_INLINE_LAYER_DEPTH
            || kept_styles > self.styles.len()
            || resume_at > instances.len()
        {
            self.pack_with_lcd(instances, allow_lcd);
            return 0;
        }

        self.runs.truncate(keep_runs);
        self.run_block_lens.truncate(keep_runs);
        self.run_inline_depth.truncate(keep_runs);
        self.glyphs.truncate(retained_glyphs);
        self.styles.truncate(kept_styles);
        self.has_lcd_runs = self.runs.iter().any(|r| r.is_lcd);

        let table = StyleBlockTable::from_styles(&self.styles[block_base..kept_styles]);

        // Resume at `last_kept.wide_end` with its recorded `inherited_depth` of open in-place
        // `Kind::Layer` scopes (`non_inline_depth == 0`). If a direct child `Kind::Layer` with a
        // non-normal `BlendMode` later forces an inherited inline scope offscreen, `pack_tail`
        // returns `false` and we fall back to a fresh `pack_with_lcd`.
        if !self.pack_tail(
            instances,
            resume_at,
            table,
            cur_block,
            allow_lcd,
            inherited_depth,
        ) {
            self.pack_with_lcd(instances, allow_lcd);
            return 0;
        }
        self.packed_len = instances.len();
        self.packed_allow_lcd = allow_lcd;
        retained_glyphs
    }

    /// Attempts to retain subsequent same-length runs whose glyph geometry and atlas origins stay
    /// bit-identical by updating `self.styles` (and `run.unfaded`) in place under a strict 1-to-1
    /// bijection per `StyleBlockTable`. Commits only at safe non-merging run boundaries and fails
    /// closed whenever any glyph diverges, collides, shifts, or changes eligibility.
    fn try_reclip_runs(&mut self, instances: &[Instance], keep_runs: usize, allow_lcd: bool) -> usize {
        let mut committed = keep_runs;
        let (mut cursor, mut cur_block, mut inline_depth, mut running_glyphs, mut cur_table, mut prev_run) =
            if keep_runs == 0 {
                (0usize, 0u32, 0usize, 0usize, StyleBlockTable::new(), None)
            } else {
                let last = self.runs[keep_runs - 1];
                let base = (last.style_block as usize) * COMPACT_MAX_STYLES;
                let blen = self.run_block_lens[keep_runs - 1] as usize;
                (
                    last.wide_end as usize,
                    last.style_block,
                    self.run_inline_depth[keep_runs - 1] as usize,
                    (last.compact_start as usize) + (last.len() as usize),
                    StyleBlockTable::from_styles(&self.styles[base..base + blen]),
                    Some(last),
                )
            };
        let mut last_safe = true;
        for ri in keep_runs..self.runs.len() {
            let r = self.runs[ri];
            let (ws, we, cs) = (r.wide_start as usize, r.wide_end as usize, r.compact_start as usize);
            let rlen = we.saturating_sub(ws);
            let r_blen = self.run_block_lens[ri] as usize;
            let new_block = ri > 0 && r.style_block == cur_block + 1;
            let block_base = (r.style_block as usize) * COMPACT_MAX_STYLES;
            let start_blen = if new_block { 0 } else { cur_table.len };
            if ws < cursor
                || rlen < EFFECTIVE_MIN_RUN
                || we > instances.len()
                || cs != running_glyphs
                || cs + rlen > self.glyphs.len()
                || r_blen < start_blen
                || r_blen > COMPACT_MAX_STYLES
                || block_base + r_blen > self.styles.len()
                || (!new_block && r.style_block != cur_block)
            {
                break;
            }
            if !last_safe {
                if !(ws == cursor && new_block && prev_run.is_some_and(|p| p.page == r.page && p.is_lcd == r.is_lcd)) {
                    break;
                }
            } else if !super::scan_reclip_gap(instances, cursor, ws, allow_lcd, r.page, r.is_lcd, &mut inline_depth) {
                break;
            }
            if inline_depth != self.run_inline_depth[ri] as usize {
                break;
            }
            let mut next_table_storage = None;
            let (mut prev_tbl, active_tbl): (Option<&mut StyleBlockTable>, &mut StyleBlockTable) =
                if new_block {
                    (Some(&mut cur_table), next_table_storage.insert(StyleBlockTable::new()))
                } else {
                    (None, &mut cur_table)
                };
            let (mut run_unfaded, mut run_ok) = (true, true);
            for rel in 0..rlen {
                let (inst, g) = (&instances[ws + rel], self.glyphs[cs + rel]);
                if inst.kind() != Some(Kind::Glyph)
                    || inst.spatial_id() != (g.style_index >> 8) as u16
                    || inst.rect.map(f32::to_bits) != g.rect.map(f32::to_bits)
                {
                    run_ok = false;
                    break;
                }
                let Some((key, is_lcd)) =
                    classify_glyph_instance(inst, Some(r.page)).eligible_style(allow_lcd)
                else {
                    run_ok = false;
                    break;
                };
                if is_lcd != r.is_lcd
                    || inst.uv[0] as u16 != g.uv_origin[0]
                    || inst.uv[1] as u16 != g.uv_origin[1]
                {
                    run_ok = false;
                    break;
                }
                let s = (g.style_index & 0xFF) as usize;
                if let Some(found) = active_tbl.find(key) {
                    if found as usize != s {
                        run_ok = false;
                        break;
                    }
                } else if s == active_tbl.len
                    && s < r_blen
                    && prev_tbl.as_deref_mut().is_none_or(|pt| pt.find(key).is_none())
                {
                    let _ = active_tbl.insert_unchecked(key);
                    self.styles[block_base + s] = CompactGlyphStyle::from_key(key);
                } else {
                    run_ok = false;
                    break;
                }
                run_unfaded &= key.fade == [0; 4];
            }
            if !run_ok || active_tbl.len != r_blen {
                break;
            }
            if let Some(nt) = next_table_storage {
                cur_table = nt;
                cur_block = r.style_block;
            }
            self.runs[ri].unfaded = run_unfaded;
            cursor = we;
            running_glyphs = cs + rlen;
            prev_run = Some(r);
            last_safe = instances.get(we).is_none_or(|next| {
                next.kind() != Some(Kind::Glyph)
                    || classify_glyph_instance(next, Some(r.page))
                        .eligible_style(allow_lcd)
                        .is_none_or(|(_, lcd)| lcd != r.is_lcd)
            });
            if last_safe {
                committed = ri + 1;
            }
        }
        committed
    }

    fn pack_tail(
        &mut self,
        instances: &[Instance],
        start_idx: usize,
        mut table: StyleBlockTable,
        mut cur_block: u32,
        allow_lcd: bool,
        mut inherited_depth: usize,
    ) -> bool {
        let mut cand_keys = std::mem::take(&mut self.cand_keys);
        cand_keys.clear();
        let mut inline_depth = inherited_depth;
        let mut non_inline_depth = 0u32;
        let mut scope_snaps = [InlineScopeSnap::EMPTY; MAX_INLINE_LAYER_DEPTH];
        let mut cand_start = 0usize;
        let mut cand_page = 0u32;
        let mut cand_is_lcd = false;

        for (rel, inst) in instances[start_idx..].iter().enumerate() {
            let idx = start_idx + rel;
            let kind = inst.kind();
            if kind == Some(Kind::Layer) {
                if !cand_keys.is_empty() {
                    self.flush_candidate(
                        instances,
                        cand_start,
                        &cand_keys,
                        cand_page,
                        cand_is_lcd,
                        inline_depth as u8,
                        &mut table,
                        &mut cur_block,
                    );
                    cand_keys.clear();
                }
                if non_inline_depth > 0 {
                    non_inline_depth = non_inline_depth.saturating_add(1);
                } else if inline_depth > 0 && !inst.layer_blend_mode().is_normal() {
                    // Direct non-normal `BlendMode` child isolates its parent scope offscreen
                    // (`scopes_blend` in `layers/plan/decide.rs`), so roll back runs in the parent.
                    if inline_depth <= inherited_depth {
                        self.cand_keys = cand_keys;
                        return false;
                    }
                    inline_depth -= 1;
                    let snap = scope_snaps[inline_depth];
                    self.runs.truncate(snap.runs);
                    self.run_block_lens.truncate(snap.runs);
                    self.run_inline_depth.truncate(snap.runs);
                    self.glyphs.truncate(snap.glyphs);
                    self.styles.truncate(snap.styles);
                    self.has_lcd_runs = snap.has_lcd_runs;
                    cur_block = snap.block;
                    let block_base = (cur_block as usize) * COMPACT_MAX_STYLES;
                    table = StyleBlockTable::from_styles(&self.styles[block_base..snap.styles]);
                    non_inline_depth = 2;
                } else if inline_depth < MAX_INLINE_LAYER_DEPTH && layer_is_compact_inline(inst) {
                    scope_snaps[inline_depth] = InlineScopeSnap {
                        runs: self.runs.len(),
                        glyphs: self.glyphs.len(),
                        styles: self.styles.len(),
                        block: cur_block,
                        has_lcd_runs: self.has_lcd_runs,
                    };
                    inline_depth += 1;
                } else {
                    non_inline_depth = 1;
                }
                continue;
            }
            if kind == Some(Kind::LayerEnd) {
                if !cand_keys.is_empty() {
                    self.flush_candidate(
                        instances,
                        cand_start,
                        &cand_keys,
                        cand_page,
                        cand_is_lcd,
                        inline_depth as u8,
                        &mut table,
                        &mut cur_block,
                    );
                    cand_keys.clear();
                }
                if non_inline_depth > 0 {
                    non_inline_depth -= 1;
                } else if inline_depth > 0 {
                    inline_depth -= 1;
                    inherited_depth = inherited_depth.min(inline_depth);
                }
                continue;
            }
            if non_inline_depth > 0 {
                continue;
            }
            if kind == Some(Kind::Glyph)
                && let Some((key, is_lcd)) =
                    classify_glyph_instance(inst, None).eligible_style(allow_lcd)
            {
                let page = inst.params[2] as u32;
                if cand_keys.is_empty() {
                    cand_start = idx;
                    cand_page = page;
                    cand_is_lcd = is_lcd;
                    cand_keys.push(key);
                } else if cand_page == page && cand_is_lcd == is_lcd {
                    cand_keys.push(key);
                } else {
                    self.flush_candidate(
                        instances,
                        cand_start,
                        &cand_keys,
                        cand_page,
                        cand_is_lcd,
                        inline_depth as u8,
                        &mut table,
                        &mut cur_block,
                    );
                    cand_keys.clear();
                    cand_start = idx;
                    cand_page = page;
                    cand_is_lcd = is_lcd;
                    cand_keys.push(key);
                }
            } else if !cand_keys.is_empty() {
                self.flush_candidate(
                    instances,
                    cand_start,
                    &cand_keys,
                    cand_page,
                    cand_is_lcd,
                    inline_depth as u8,
                    &mut table,
                    &mut cur_block,
                );
                cand_keys.clear();
            }
        }
        if !cand_keys.is_empty() {
            self.flush_candidate(
                instances,
                cand_start,
                &cand_keys,
                cand_page,
                cand_is_lcd,
                inline_depth as u8,
                &mut table,
                &mut cur_block,
            );
            cand_keys.clear();
        }
        self.cand_keys = cand_keys;
        self.style_blocks = if self.runs.is_empty() {
            self.styles.clear();
            0
        } else {
            cur_block + 1
        };
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn flush_candidate(
        &mut self,
        instances: &[Instance],
        start: usize,
        cand_keys: &[GlyphStyleKey],
        page: u32,
        is_lcd: bool,
        inline_depth: u8,
        table: &mut StyleBlockTable,
        cur_block: &mut u32,
    ) {
        let len = cand_keys.len();
        if len < EFFECTIVE_MIN_RUN {
            return;
        }
        let mut rel_pos = 0usize;
        while len - rel_pos >= EFFECTIVE_MIN_RUN {
            let saved_glyphs = self.glyphs.len();
            let saved_styles = self.styles.len();
            let saved_block_len = table.len;
            let mut packed = 0usize;
            let mut run_unfaded = true;
            for (&key, inst) in cand_keys[rel_pos..]
                .iter()
                .zip(&instances[start + rel_pos..start + len])
            {
                let style_idx = if let Some(found) = table.find(key) {
                    found
                } else if table.len < COMPACT_MAX_STYLES {
                    let idx = table.insert_unchecked(key);
                    self.styles.push(CompactGlyphStyle::from_key(key));
                    idx
                } else {
                    break;
                };
                run_unfaded &= key.fade == [0; 4];
                self.glyphs.push(CompactGlyphInstance {
                    rect: inst.rect,
                    uv_origin: [inst.uv[0] as u16, inst.uv[1] as u16],
                    style_index: style_idx | (u32::from(inst.spatial_id()) << 8),
                });
                packed += 1;
            }
            let wide_pos = start + rel_pos;
            if packed == len - rel_pos {
                self.runs.push(CompactGlyphRun {
                    wide_start: wide_pos as u32,
                    wide_end: (start + len) as u32,
                    compact_start: saved_glyphs as u32,
                    style_block: *cur_block,
                    page,
                    is_lcd,
                    unfaded: run_unfaded,
                });
                self.run_block_lens.push(table.len as u8);
                self.run_inline_depth.push(inline_depth);
                self.has_lcd_runs |= is_lcd;
                break;
            }
            if packed >= EFFECTIVE_MIN_RUN {
                self.runs.push(CompactGlyphRun {
                    wide_start: wide_pos as u32,
                    wide_end: (wide_pos + packed) as u32,
                    compact_start: saved_glyphs as u32,
                    style_block: *cur_block,
                    page,
                    is_lcd,
                    unfaded: run_unfaded,
                });
                self.run_block_lens.push(table.len as u8);
                self.run_inline_depth.push(inline_depth);
                self.has_lcd_runs |= is_lcd;
                rel_pos += packed;
                if len - rel_pos >= EFFECTIVE_MIN_RUN {
                    let next_base = ((*cur_block as usize) + 1) * COMPACT_MAX_STYLES;
                    self.styles.resize(next_base, CompactGlyphStyle::default());
                    *cur_block += 1;
                    table.reset();
                } else {
                    break;
                }
            } else if saved_block_len > 0 {
                // Current block had too few free style slots left for this run: roll back and
                // open a fresh 64-style block so the whole run packs cleanly.
                self.glyphs.truncate(saved_glyphs);
                self.styles.truncate(saved_styles);
                let next_base = ((*cur_block as usize) + 1) * COMPACT_MAX_STYLES;
                self.styles.resize(next_base, CompactGlyphStyle::default());
                *cur_block += 1;
                table.reset();
            } else {
                self.glyphs.truncate(saved_glyphs);
                self.styles.truncate(saved_styles);
                break;
            }
        }
    }

    pub fn heap_bytes(&self) -> usize {
        self.runs.capacity() * std::mem::size_of::<CompactGlyphRun>()
            + self.run_block_lens.capacity() * std::mem::size_of::<u8>()
            + self.run_inline_depth.capacity() * std::mem::size_of::<u8>()
            + self.glyphs.capacity() * std::mem::size_of::<CompactGlyphInstance>()
            + self.styles.capacity() * std::mem::size_of::<CompactGlyphStyle>()
            + self.cand_keys.capacity() * std::mem::size_of::<GlyphStyleKey>()
            + self.released_spatial.heap_bytes()
    }

    pub fn shrink_oversized(&mut self) {
        let r_target = self.runs.len().max(16);
        if self.runs.capacity() > r_target.saturating_mul(2) {
            self.runs.shrink_to(r_target);
        }
        let b_target = self.run_block_lens.len().max(16);
        if self.run_block_lens.capacity() > b_target.saturating_mul(2) {
            self.run_block_lens.shrink_to(b_target);
        }
        let d_target = self.run_inline_depth.len().max(16);
        if self.run_inline_depth.capacity() > d_target.saturating_mul(2) {
            self.run_inline_depth.shrink_to(d_target);
        }
        let g_target = self.glyphs.len().max(256);
        if self.glyphs.capacity() > g_target.saturating_mul(2) {
            self.glyphs.shrink_to(g_target);
        }
        let s_target = self.styles.len().max(COMPACT_MAX_STYLES);
        if self.styles.capacity() > s_target.saturating_mul(2) {
            self.styles.shrink_to(s_target);
        }
        if self.cand_keys.capacity() > 512 {
            self.cand_keys.shrink_to(256);
        }
    }
}
