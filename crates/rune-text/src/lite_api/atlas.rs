//! Minimal glyph atlas implementing `rune_paint::atlas::GlyphAtlas`.
//!
//! When `feature = "text-system-core"` is enabled, [`Atlas`] backs page 0 with a lazily allocated
//! single-page `2048 × 2048` `R8Unorm` shelf packer (0 bytes until the first glyph mask is
//! inserted) and tracks dirty rectangles for GPU upload. Without `text-system-core`, it is a
//! zero-allocation inert stub.

use rune_core::HashMap;

pub use rune_paint::atlas::{ATLAS_SIZE, AtlasCpuResidency, QueuedFill};
use rune_paint::atlas::{GlyphAtlas, OutlineSurface, ResidentTileEntry};

pub use super::cache::{AtlasBacking, AtlasPage, GlyphQuad, MAX_OVERFLOW_PAGES, PathGlyph};
use super::outline::OutlineStore;

#[cfg(feature = "text-system-core")]
const START_ROWS: u32 = 128;

#[cfg(feature = "text-system-core")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct SysGlyphKey {
    pub(super) font_id: u32,
    pub(super) glyph_id: u16,
    pub(super) size_q: u32,
}

#[cfg(feature = "text-system-core")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum OverflowState {
    #[default]
    Ready,
    NeedsReset,
}

#[cfg(feature = "text-system-core")]
#[derive(Clone, Copy, Debug)]
pub(super) struct CachedGlyph {
    pub(super) x: u16,
    pub(super) y: u16,
    pub(super) w: u16,
    pub(super) h: u16,
    pub(super) left: i16,
    pub(super) top: i16,
}

pub struct Atlas {
    pub data: Vec<u8>,
    pub dirty: Option<(u32, u32)>,
    #[doc(hidden)]
    pub resident_caches: HashMap<u64, u64>,
    #[doc(hidden)]
    pub resident_cache_tiles: HashMap<u64, ResidentTileEntry>,
    #[doc(hidden)]
    pub pages: Vec<AtlasPage>,
    #[doc(hidden)]
    pub lcd: bool,
    #[doc(hidden)]
    pub lcd_wanted: bool,
    #[doc(hidden)]
    pub outlines: OutlineStore,
    dirty_rect: Option<(u32, u32, u32, u32)>,
    backing: AtlasBacking,
    used_rows: u32,
    resets: u64,
    epoch: u64,
    global_clock: u64,
    content_rev: u64,
    drained_rev: u64,
    needs_full_resend: bool,
    #[cfg(feature = "text-system-core")]
    shelf_x: u32,
    #[cfg(feature = "text-system-core")]
    shelf_y: u32,
    #[cfg(feature = "text-system-core")]
    shelf_h: u32,
    #[cfg(feature = "text-system-core")]
    overflow: OverflowState,
    #[cfg(feature = "text-system-core")]
    rasterized: u64,
    #[cfg(feature = "text-system-core")]
    missed: u64,
    #[cfg(feature = "text-system-core")]
    missed_this_frame: bool,
    #[cfg(feature = "text-system-core")]
    glyphs: rune_core::HashMap<SysGlyphKey, Option<CachedGlyph>>,
}

impl Default for Atlas {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn union_rect(
    a: Option<(u32, u32, u32, u32)>,
    b: (u32, u32, u32, u32),
) -> (u32, u32, u32, u32) {
    match a {
        Some((ax0, ay0, ax1, ay1)) => (ax0.min(b.0), ay0.min(b.1), ax1.max(b.2), ay1.max(b.3)),
        None => b,
    }
}

#[inline]
fn union_rows(a: Option<(u32, u32)>, b: (u32, u32)) -> (u32, u32) {
    match a {
        Some((ay0, ay1)) => (ay0.min(b.0), ay1.max(b.1)),
        None => b,
    }
}

impl Atlas {
    pub fn new() -> Self {
        Self {
            data: Vec::new(),
            dirty: None,
            resident_caches: Default::default(),
            resident_cache_tiles: Default::default(),
            pages: Vec::new(),
            lcd: false,
            lcd_wanted: false,
            outlines: OutlineStore::default(),
            dirty_rect: None,
            backing: AtlasBacking::Cpu,
            used_rows: 0,
            resets: 0,
            epoch: 0,
            global_clock: 0,
            content_rev: 0,
            drained_rev: 0,
            needs_full_resend: false,
            #[cfg(feature = "text-system-core")]
            shelf_x: 0,
            #[cfg(feature = "text-system-core")]
            shelf_y: 0,
            #[cfg(feature = "text-system-core")]
            shelf_h: 0,
            #[cfg(feature = "text-system-core")]
            overflow: OverflowState::Ready,
            #[cfg(feature = "text-system-core")]
            rasterized: 0,
            #[cfg(feature = "text-system-core")]
            missed: 0,
            #[cfg(feature = "text-system-core")]
            missed_this_frame: false,
            #[cfg(feature = "text-system-core")]
            glyphs: rune_core::HashMap::default(),
        }
    }

    pub(super) fn bump_global_clock(&mut self) {
        self.global_clock = self.global_clock.wrapping_add(1);
    }

    pub(super) fn begin_frame_with_pins(&mut self, pinned_pages: u32) {
        #[cfg(feature = "text-system-core")]
        {
            self.missed_this_frame = false;
            if self.overflow == OverflowState::NeedsReset && (pinned_pages & 1) == 0 {
                self.reset_page0_for_frame();
            }
        }
        #[cfg(not(feature = "text-system-core"))]
        {
            let _ = pinned_pages;
        }
    }

    #[cfg(feature = "text-system-core")]
    fn record_miss(&mut self) -> Option<CachedGlyph> {
        self.overflow = OverflowState::NeedsReset;
        self.missed = self.missed.wrapping_add(1);
        self.missed_this_frame = true;
        None
    }

    #[cfg(feature = "text-system-core")]
    fn reset_page0_for_frame(&mut self) {
        self.data.fill(0);
        self.glyphs.clear();
        self.shelf_x = 0;
        self.shelf_y = 0;
        self.shelf_h = 0;
        let prev_rows = self.used_rows;
        self.used_rows = 0;
        self.overflow = OverflowState::Ready;
        self.resets = self.resets.wrapping_add(1);
        self.epoch = self.epoch.wrapping_add(1);
        self.global_clock = self.global_clock.wrapping_add(1);
        self.content_rev = self.content_rev.wrapping_add(1);
        if prev_rows > 0 {
            self.dirty = Some((0, prev_rows));
            self.dirty_rect = Some((0, 0, ATLAS_SIZE, prev_rows));
            self.needs_full_resend = true;
        } else {
            self.dirty = None;
            self.dirty_rect = None;
            self.needs_full_resend = false;
            self.drained_rev = self.content_rev;
        }
    }

    #[cfg(feature = "text-system-core")]
    pub(super) fn get_glyph(&self, key: SysGlyphKey) -> Option<Option<CachedGlyph>> {
        self.glyphs.get(&key).copied()
    }

    #[cfg(feature = "text-system-core")]
    pub(super) fn insert_glyph(
        &mut self,
        key: SysGlyphKey,
        mask: &crate::system_text::GlyphMask,
    ) -> Option<CachedGlyph> {
        let Some(expected) = (mask.width as usize).checked_mul(mask.height as usize) else {
            return None;
        };
        if mask.width == 0 || mask.height == 0 || mask.pixels.len() < expected {
            self.glyphs.insert(key, None);
            return None;
        }
        let Some(slot_w) = mask.width.checked_add(2) else { return None };
        let Some(slot_h) = mask.height.checked_add(2) else { return None };
        if slot_w > ATLAS_SIZE || slot_h > ATLAS_SIZE {
            return None;
        }
        // Never wipe page 0 mid-frame (that would corrupt already-emitted quads); defer reset
        // until the next unpinned frame boundary in `begin_frame_with_pins`.
        let (x, y, next_shelf_h) = if self.shelf_x.saturating_add(slot_w) <= ATLAS_SIZE
            && self.shelf_y.saturating_add(slot_h) <= ATLAS_SIZE
        {
            (self.shelf_x, self.shelf_y, self.shelf_h.max(slot_h))
        } else {
            let ny = self.shelf_y.saturating_add(self.shelf_h);
            if ny.saturating_add(slot_h) > ATLAS_SIZE {
                return self.record_miss();
            }
            (0, ny, slot_h)
        };
        self.shelf_x = x + slot_w;
        self.shelf_y = y;
        self.shelf_h = next_shelf_h;
        let end_y = y + slot_h;
        self.ensure_page_rows(0, end_y.next_power_of_two().clamp(START_ROWS, ATLAS_SIZE));
        self.used_rows = self.used_rows.max(end_y);

        let stride = ATLAS_SIZE as usize;
        let w = mask.width as usize;
        let h = mask.height as usize;
        let sx = x as usize;
        let sy = y as usize;
        // Clear 1-texel border around the glyph slot so bilinear sampling never bleeds.
        self.data[sy * stride + sx..sy * stride + sx + slot_w as usize].fill(0);
        let bot = (sy + slot_h as usize - 1) * stride + sx;
        self.data[bot..bot + slot_w as usize].fill(0);
        for row in 0..h {
            let dst_row = (sy + 1 + row) * stride + sx;
            self.data[dst_row] = 0;
            self.data[dst_row + 1..dst_row + 1 + w].copy_from_slice(&mask.pixels[row * w..(row + 1) * w]);
            self.data[dst_row + 1 + w] = 0;
        }

        let rect = (x, y, x + slot_w, end_y);
        self.dirty_rect = Some(union_rect(self.dirty_rect, rect));
        self.dirty = Some(union_rows(self.dirty, (y, end_y)));
        self.content_rev = self.content_rev.wrapping_add(1);
        self.rasterized = self.rasterized.wrapping_add(1);

        let clamp_i16 = |v: i32| v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let cached = CachedGlyph {
            x: (x + 1) as u16,
            y: (y + 1) as u16,
            w: mask.width as u16,
            h: mask.height as u16,
            left: clamp_i16(mask.left),
            top: clamp_i16(mask.top),
        };
        self.glyphs.insert(key, Some(cached));
        Some(cached)
    }

    pub fn invalidate(&mut self) {
        self.data.clear();
        self.data.shrink_to(0);
        self.pages.clear();
        self.dirty = None;
        self.dirty_rect = None;
        self.used_rows = 0;
        self.needs_full_resend = false;
        self.resets = self.resets.wrapping_add(1);
        self.epoch = self.epoch.wrapping_add(1);
        self.global_clock = self.global_clock.wrapping_add(1);
        self.content_rev = self.content_rev.wrapping_add(1);
        self.drained_rev = self.content_rev;
        self.resident_caches.clear();
        self.resident_cache_tiles.clear();
        #[cfg(feature = "text-system-core")]
        {
            self.shelf_x = 0;
            self.shelf_y = 0;
            self.shelf_h = 0;
            self.overflow = OverflowState::Ready;
            self.missed_this_frame = false;
            self.glyphs.clear();
            self.glyphs.shrink_to(0);
        }
        let _ = self.outlines.invalidate();
    }

    pub fn resend_rows(&mut self) {
        self.resend_page(0);
    }

    pub fn resend_page(&mut self, page: usize) {
        if page == 0 && self.used_rows > 0 && !self.data.is_empty() {
            self.dirty = Some((0, self.used_rows));
            self.dirty_rect = Some((0, 0, ATLAS_SIZE, self.used_rows));
            self.needs_full_resend = true;
            self.content_rev = self.content_rev.wrapping_add(1);
        }
    }

    pub fn widen_dirty_rows(&mut self) {
        if let Some((y0, y1)) = self.dirty {
            self.dirty_rect = Some((0, y0, ATLAS_SIZE, y1));
        }
    }

    pub fn mark_dirty_rect(&mut self, page: usize, rect: (u32, u32, u32, u32)) {
        if page != 0 || rect.2 <= rect.0 || rect.3 <= rect.1 {
            return;
        }
        let clamped = (
            rect.0.min(ATLAS_SIZE),
            rect.1.min(ATLAS_SIZE),
            rect.2.min(ATLAS_SIZE),
            rect.3.min(ATLAS_SIZE),
        );
        self.dirty_rect = Some(union_rect(self.dirty_rect, clamped));
        self.dirty = Some(union_rows(self.dirty, (clamped.1, clamped.3)));
        self.content_rev = self.content_rev.wrapping_add(1);
    }

    pub fn take_dirty_rect(&mut self, page: usize) -> Option<(u32, u32, u32, u32)> {
        if page != 0 {
            return None;
        }
        let rect = self.dirty_rect.take().or_else(|| self.dirty.map(|(y0, y1)| (0, y0, ATLAS_SIZE, y1)));
        self.dirty = None;
        self.needs_full_resend = false;
        self.drained_rev = self.content_rev;
        rect.filter(|r| r.2 > r.0 && r.3 > r.1)
    }

    #[doc(hidden)]
    pub fn page_rows(&self, page: usize) -> u32 {
        if page != 0 {
            return 0;
        }
        let dirty_end = self.dirty.map_or(0, |(_, y1)| y1);
        self.used_rows.max(dirty_end).min(ATLAS_SIZE)
    }

    pub fn page_count(&self) -> usize {
        1 + self.pages.len()
    }

    pub fn page_data(&self, page: usize) -> Option<&[u8]> {
        if page == 0 {
            Some(&self.data)
        } else {
            self.pages.get(page - 1).map(|p| p.data.as_slice())
        }
    }

    pub fn resets(&self) -> u64 { self.resets }
    pub fn global_clock(&self) -> u64 { self.global_clock }
    pub fn page_gens(&self) -> [u64; MAX_OVERFLOW_PAGES] {
        let mut out = [0u64; MAX_OVERFLOW_PAGES];
        if let Some(first) = out.first_mut() {
            *first = self.epoch;
        }
        out
    }
    pub fn steady_pages(&self) -> usize { 1 }
    pub fn rasterized(&self) -> u64 {
        #[cfg(feature = "text-system-core")]
        { self.rasterized }
        #[cfg(not(feature = "text-system-core"))]
        { 0 }
    }
    pub fn missed(&self) -> u64 {
        #[cfg(feature = "text-system-core")]
        { self.missed }
        #[cfg(not(feature = "text-system-core"))]
        { 0 }
    }
    pub fn missed_this_frame(&self) -> bool {
        #[cfg(feature = "text-system-core")]
        { self.missed_this_frame }
        #[cfg(not(feature = "text-system-core"))]
        { false }
    }
    pub fn glyph_entries(&self) -> usize {
        #[cfg(feature = "text-system-core")]
        { self.glyphs.len() }
        #[cfg(not(feature = "text-system-core"))]
        { 0 }
    }
    pub fn icon_entries(&self) -> usize { 0 }
    pub fn clock(&self) -> u64 { self.global_clock }
    pub fn rows_uploaded(&mut self, page: usize, _rows: (u32, u32)) {
        if page == 0 {
            self.drained_rev = self.content_rev;
            self.needs_full_resend = false;
        }
    }
    pub fn has_pending_fills(&self) -> bool { false }
    pub fn flush_cpu_only_fills(&mut self) -> bool { false }
    pub fn flush_all_fills_on_cpu(&mut self) -> bool { false }
    pub fn take_fills(&mut self) -> Vec<(usize, Vec<QueuedFill>)> { Vec::new() }
    pub fn take_cpu_fills(&mut self) -> Vec<(usize, Vec<QueuedFill>)> { Vec::new() }
    pub fn refill_gpu_masks(&mut self) {}
    pub fn invalidate_outlines(&mut self) { let _ = self.outlines.invalidate(); }
    pub fn has_gpu_masks(&self) -> bool { false }
    pub fn has_gpu_masks_on_page(&self, _page: usize) -> bool { false }
    pub fn ensure_cpu_outlines(&mut self) -> bool { false }
    pub fn gpu_fills(&self) -> Vec<(u16, [u32; 4], Vec<u8>)> { Vec::new() }
    pub fn gpu_fills_with_unavailable(&self) -> (Vec<(u16, [u32; 4], Vec<u8>)>, usize) { (Vec::new(), 0) }
    pub fn gpu_page_evictable(&self, _page: usize) -> bool { false }
    pub fn backing(&self) -> AtlasBacking { self.backing }
    pub fn set_backing(&mut self, backing: AtlasBacking) { self.backing = backing; }
    pub fn cpu_bytes(&self) -> usize { self.data.capacity() }
    pub fn has_sparse_masks(&self, _page: usize) -> bool { false }
    pub fn page_epoch(&self, page: usize) -> u64 { if page == 0 { self.epoch } else { 0 } }
    pub fn page_needs_full_resend(&self, page: usize) -> bool { page == 0 && self.needs_full_resend }
    pub fn page_content_rev(&self, page: usize) -> u64 { if page == 0 { self.content_rev } else { 0 } }
    pub fn page_drained_rev(&self, page: usize) -> u64 { if page == 0 { self.drained_rev } else { 0 } }
    pub fn page_has_pending_fills(&self, _page: usize) -> bool { false }
    pub fn page_needs_upload(&self, page: usize) -> bool {
        page == 0
            && (self.dirty.is_some()
                || self.dirty_rect.is_some()
                || self.needs_full_resend
                || self.drained_rev != self.content_rev)
    }
    pub fn ensure_page_rows(&mut self, page: usize, need_rows: u32) {
        if page != 0 || need_rows == 0 {
            return;
        }
        let rows = need_rows.min(ATLAS_SIZE);
        let need_bytes = rows as usize * ATLAS_SIZE as usize;
        if self.data.len() < need_bytes {
            self.data.resize(need_bytes, 0);
        }
    }
    pub fn write_cpu_fill(&mut self, _page: usize, _rect: [u32; 4], _mask: &[u8]) {}
    pub fn merge_sparse_into_cpu_page(&mut self, _page: usize) {}
    pub fn release_cpu_pages(&mut self) {
        self.invalidate();
    }
    pub fn drain_sparse_uploads(
        &mut self,
        _page: usize,
        _force_full: bool,
        _scratch: &mut Vec<u8>,
        _upload: impl FnMut(u32, u32, u32, u32, &[u8]),
    ) -> bool {
        false
    }
    pub fn read_page_alpha(&self, page: usize) -> Vec<u8> {
        if page == 0 { self.data.clone() } else { Vec::new() }
    }
    pub fn page_used_rows(&self, page: usize) -> u32 {
        if page == 0 { self.used_rows } else { 0 }
    }
    pub fn cpu_residency(&self) -> AtlasCpuResidency {
        let allocated_bytes = self.data.capacity() as u64 + self.outlines.cpu_texel_bytes() as u64;
        let used_bytes = (self.used_rows as u64) * u64::from(ATLAS_SIZE);
        AtlasCpuResidency {
            allocated_bytes,
            used_bytes: used_bytes.min(allocated_bytes),
            pinned_bytes: 0,
            evictable_bytes: allocated_bytes.saturating_sub(used_bytes),
            allocations: u32::from(!self.data.is_empty()),
        }
    }
    pub fn copy_glyph_mask(&self, quad: &GlyphQuad, out: &mut Vec<u8>) -> Option<(u32, u32)> {
        let data = self.page_data(quad.atlas_page())?;
        let [ux, uy] = quad.atlas_uv();
        let x0 = ux.round().max(0.0) as usize;
        let y0 = uy.round().max(0.0) as usize;
        let w = quad.rect[2].round().max(0.0) as usize;
        let h = quad.rect[3].round().max(0.0) as usize;
        let stride = ATLAS_SIZE as usize;
        if w == 0 || h == 0 || x0.saturating_add(w) > stride || y0.saturating_add(h).saturating_mul(stride) > data.len() {
            return None;
        }
        out.clear();
        out.reserve(w * h);
        for row in 0..h {
            let at = (y0 + row) * stride + x0;
            out.extend_from_slice(&data[at..at + w]);
        }
        Some((w as u32, h as u32))
    }
}

impl GlyphAtlas for Atlas {
    fn invalidate(&mut self) { Atlas::invalidate(self); }
    fn resend_rows(&mut self) { Atlas::resend_rows(self); }
    fn resend_page(&mut self, page: usize) { Atlas::resend_page(self, page); }
    fn take_dirty_rect(&mut self, page: usize) -> Option<(u32, u32, u32, u32)> { Atlas::take_dirty_rect(self, page) }
    fn page_rows(&self, page: usize) -> u32 { Atlas::page_rows(self, page) }
    fn page_count(&self) -> usize { Atlas::page_count(self) }
    fn overflow_page_count(&self) -> usize { self.pages.len() }
    fn page_data(&self, page: usize) -> Option<&[u8]> { Atlas::page_data(self, page) }
    fn resets(&self) -> u64 { Atlas::resets(self) }
    fn global_clock(&self) -> u64 { Atlas::global_clock(self) }
    fn rows_uploaded(&mut self, page: usize, rows: (u32, u32)) { Atlas::rows_uploaded(self, page, rows); }
    fn has_pending_fills(&self) -> bool { Atlas::has_pending_fills(self) }
    fn flush_cpu_only_fills(&mut self) -> bool { Atlas::flush_cpu_only_fills(self) }
    fn flush_all_fills_on_cpu(&mut self) -> bool { Atlas::flush_all_fills_on_cpu(self) }
    fn take_fills(&mut self) -> Vec<(usize, Vec<QueuedFill>)> { Atlas::take_fills(self) }
    fn invalidate_outlines(&mut self) { Atlas::invalidate_outlines(self); }
    fn has_gpu_masks_on_page(&self, page: usize) -> bool { Atlas::has_gpu_masks_on_page(self, page) }
    fn ensure_cpu_outlines(&mut self) -> bool { Atlas::ensure_cpu_outlines(self) }
    fn gpu_fills_with_unavailable(&self) -> (Vec<(u16, [u32; 4], Vec<u8>)>, usize) { Atlas::gpu_fills_with_unavailable(self) }
    fn gpu_page_evictable(&self, page: usize) -> bool { Atlas::gpu_page_evictable(self, page) }
    fn page_epoch(&self, page: usize) -> u64 { Atlas::page_epoch(self, page) }
    fn page_needs_full_resend(&self, page: usize) -> bool { Atlas::page_needs_full_resend(self, page) }
    fn page_content_rev(&self, page: usize) -> u64 { Atlas::page_content_rev(self, page) }
    fn page_drained_rev(&self, page: usize) -> u64 { Atlas::page_drained_rev(self, page) }
    fn page_has_pending_fills(&self, page: usize) -> bool { Atlas::page_has_pending_fills(self, page) }
    fn page_needs_upload(&self, page: usize) -> bool { Atlas::page_needs_upload(self, page) }
    fn merge_sparse_into_cpu_page(&mut self, page: usize) { Atlas::merge_sparse_into_cpu_page(self, page); }
    fn release_cpu_pages(&mut self) { Atlas::release_cpu_pages(self); }
    fn drain_sparse_uploads(
        &mut self,
        page: usize,
        force_full: bool,
        scratch: &mut Vec<u8>,
        upload: &mut dyn FnMut(u32, u32, u32, u32, &[u8]),
    ) -> bool {
        Atlas::drain_sparse_uploads(self, page, force_full, scratch, upload)
    }
    fn page_used_rows(&self, page: usize) -> u32 { Atlas::page_used_rows(self, page) }
    fn cpu_residency(&self) -> AtlasCpuResidency { Atlas::cpu_residency(self) }
    fn lcd(&self) -> bool { self.lcd }
    fn lcd_wanted(&self) -> bool { self.lcd_wanted }
    fn outlines(&self) -> &dyn OutlineSurface { &self.outlines }
    fn outlines_mut(&mut self) -> &mut dyn OutlineSurface { &mut self.outlines }
    fn resident_caches_mut(&mut self) -> &mut HashMap<u64, u64> { &mut self.resident_caches }
    fn resident_cache_tiles_mut(&mut self) -> &mut HashMap<u64, ResidentTileEntry> { &mut self.resident_cache_tiles }
}
