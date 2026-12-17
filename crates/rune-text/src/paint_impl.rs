//! Implementations of `rune_paint::atlas` bridge traits for `OutlineStore`, `Atlas`, and
//! `TextSystem` so `rune-render` operates without depending on `rune-text`.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use rune_paint::atlas::{
    AtlasCpuResidency, FillDriftSource, GlyphAtlas, OutlineBacking, OutlineSupport, OutlineSurface,
    QueuedFill, ResidentTileEntry,
};

use crate::atlas::Atlas;
use crate::outline::OutlineStore;
use crate::TextSystem;

impl OutlineSurface for OutlineStore {
    fn backing(&self) -> OutlineBacking {
        OutlineStore::backing(self)
    }

    fn set_backing(&mut self, backing: OutlineBacking) -> bool {
        OutlineStore::set_backing(self, backing)
    }

    fn has_full_cpu_texels(&self) -> bool {
        OutlineStore::has_full_cpu_texels(self)
    }

    fn gpu_uploaded_texels(&self) -> usize {
        OutlineStore::gpu_uploaded_texels(self)
    }

    fn gpu_uploaded_rows(&self) -> u32 {
        OutlineStore::gpu_uploaded_rows(self)
    }

    fn used_len(&self) -> usize {
        OutlineStore::used_len(self)
    }

    fn cpu_texel_bytes(&self) -> usize {
        OutlineStore::cpu_texel_bytes(self)
    }

    fn has_records(&self) -> bool {
        OutlineStore::has_records(self)
    }

    fn support(&self) -> OutlineSupport {
        OutlineStore::support(self)
    }

    fn set_support(&mut self, support: OutlineSupport) {
        OutlineStore::set_support(self, support);
    }

    fn limit_rows(&mut self, rows: u32) {
        OutlineStore::limit_rows(self, rows);
    }

    fn rows(&self) -> u32 {
        OutlineStore::rows(self)
    }

    fn has_dirty_texels(&self) -> bool {
        OutlineStore::has_dirty_texels(self)
    }

    fn clear_dirty(&mut self) {
        OutlineStore::clear_dirty(self);
    }

    fn invalidate(&mut self) -> bool {
        OutlineStore::invalidate(self)
    }

    fn drain_dirty_rects(&mut self, upload: &mut dyn FnMut(u32, u32, u32, u32, &[u8])) {
        OutlineStore::drain_dirty_rects(self, upload);
    }
}

impl GlyphAtlas for Atlas {
    fn invalidate(&mut self) {
        Atlas::invalidate(self);
    }

    fn resend_rows(&mut self) {
        Atlas::resend_rows(self);
    }

    fn resend_page(&mut self, page: usize) {
        Atlas::resend_page(self, page);
    }

    fn take_dirty_rect(&mut self, page: usize) -> Option<(u32, u32, u32, u32)> {
        Atlas::take_dirty_rect(self, page)
    }

    fn page_rows(&self, page: usize) -> u32 {
        Atlas::page_rows(self, page)
    }

    fn page_count(&self) -> usize {
        Atlas::page_count(self)
    }

    fn overflow_page_count(&self) -> usize {
        self.pages.len()
    }

    fn page_data(&self, page: usize) -> Option<&[u8]> {
        Atlas::page_data(self, page)
    }

    fn resets(&self) -> u64 {
        Atlas::resets(self)
    }

    fn global_clock(&self) -> u64 {
        Atlas::global_clock(self)
    }

    fn rows_uploaded(&mut self, page: usize, rows: (u32, u32)) {
        Atlas::rows_uploaded(self, page, rows);
    }

    fn has_pending_fills(&self) -> bool {
        Atlas::has_pending_fills(self)
    }

    fn flush_cpu_only_fills(&mut self) -> bool {
        Atlas::flush_cpu_only_fills(self)
    }

    fn flush_all_fills_on_cpu(&mut self) -> bool {
        Atlas::flush_all_fills_on_cpu(self)
    }

    fn take_fills(&mut self) -> Vec<(usize, Vec<QueuedFill>)> {
        Atlas::take_fills(self)
    }

    fn invalidate_outlines(&mut self) {
        Atlas::invalidate_outlines(self);
    }

    fn has_gpu_masks_on_page(&self, page: usize) -> bool {
        Atlas::has_gpu_masks_on_page(self, page)
    }

    fn ensure_cpu_outlines(&mut self) -> bool {
        Atlas::ensure_cpu_outlines(self)
    }

    fn gpu_fills_with_unavailable(&self) -> (Vec<(u16, [u32; 4], Vec<u8>)>, usize) {
        Atlas::gpu_fills_with_unavailable(self)
    }

    fn gpu_page_evictable(&self, page: usize) -> bool {
        Atlas::gpu_page_evictable(self, page)
    }

    fn page_epoch(&self, page: usize) -> u64 {
        Atlas::page_epoch(self, page)
    }

    fn page_needs_full_resend(&self, page: usize) -> bool {
        Atlas::page_needs_full_resend(self, page)
    }

    fn page_content_rev(&self, page: usize) -> u64 {
        Atlas::page_content_rev(self, page)
    }

    fn page_drained_rev(&self, page: usize) -> u64 {
        Atlas::page_drained_rev(self, page)
    }

    fn page_has_pending_fills(&self, page: usize) -> bool {
        Atlas::page_has_pending_fills(self, page)
    }

    fn page_needs_upload(&self, page: usize) -> bool {
        Atlas::page_needs_upload(self, page)
    }

    fn merge_sparse_into_cpu_page(&mut self, page: usize) {
        Atlas::merge_sparse_into_cpu_page(self, page);
    }

    fn release_cpu_pages(&mut self) {
        Atlas::release_cpu_pages(self);
    }

    fn drain_sparse_uploads(
        &mut self,
        page: usize,
        force_full: bool,
        scratch: &mut Vec<u8>,
        upload: &mut dyn FnMut(u32, u32, u32, u32, &[u8]),
    ) -> bool {
        Atlas::drain_sparse_uploads(self, page, force_full, scratch, upload)
    }

    fn page_used_rows(&self, page: usize) -> u32 {
        Atlas::page_used_rows(self, page)
    }

    fn cpu_residency(&self) -> AtlasCpuResidency {
        Atlas::cpu_residency(self)
    }

    fn lcd(&self) -> bool {
        self.lcd
    }

    fn lcd_wanted(&self) -> bool {
        self.lcd_wanted
    }

    fn outlines(&self) -> &dyn OutlineSurface {
        &self.outlines
    }

    fn outlines_mut(&mut self) -> &mut dyn OutlineSurface {
        &mut self.outlines
    }

    fn resident_caches_mut(&mut self) -> &mut HashMap<u64, u64> {
        &mut self.resident_caches
    }

    fn resident_cache_tiles_mut(&mut self) -> &mut HashMap<u64, ResidentTileEntry> {
        &mut self.resident_cache_tiles
    }
}

impl FillDriftSource for TextSystem {
    fn gpu_fills_reconstructed(&self) -> (Vec<(u16, [u32; 4], Vec<u8>)>, usize) {
        TextSystem::gpu_fills_reconstructed(self)
    }
}
