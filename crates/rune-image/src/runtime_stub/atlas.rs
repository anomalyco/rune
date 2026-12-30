//! Lightweight `ImageAtlas`, `ImagePage`, and upload-snapshot stubs compiled when `runtime` is off.

use rune_core::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use super::blocks::BlockPageMeta;
use super::gpu::gpu_upload::{GpuImageHandle, StandalonePageMeta};
use super::gpu::residency::{GpuBudget, GpuHeadControl};
use super::gpu::shelf::{SharedTailPageRef, TailPageMeta};
use super::pixels::Pixels;
use crate::{ColorGamut, ImageFilter};

pub const IMAGE_ATLAS_SIZE: u32 = 1024;
pub const IMAGE_ATLAS_MAX_PAGES: usize = 12;
pub const IMAGE_ATLAS_MAX_BYTES: usize = 48 * 1024 * 1024;
pub const IMAGE_ATLAS_MAX_STANDALONE_PAGES: usize = 128;
pub const IMAGE_ATLAS_MAX_SLOTS: usize = 3072;
#[doc(hidden)]
pub const IMAGE_PAGE_START_ROWS: u32 = 64;
#[doc(hidden)]
pub const SHELF_UPLOAD_BUDGET_BYTES: usize = 2 * 1024 * 1024;

static LIMIT: AtomicU32 = AtomicU32::new(crate::MAX_SIDE);

pub fn limit_side(side: u32) {
    LIMIT.fetch_min(side.max(1), Ordering::Relaxed);
}

pub fn max_side() -> u32 {
    LIMIT.load(Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    pub rect: [u32; 4],
    pub page: usize,
    pub premultiplied: bool,
    pub gamut: ColorGamut,
    pub linear: bool,
    pub opaque: bool,
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelocatedSlot {
    pub old_page: usize,
    pub new_page: usize,
    pub old: [u32; 4],
    pub new: [u32; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Held {
    _private: (),
}

impl Held {
    #[doc(hidden)]
    #[inline]
    pub fn signature(&self) -> (u64, u64) {
        (0, 0)
    }

    #[doc(hidden)]
    #[inline]
    pub fn refresh_generation(&mut self, _id: u64, _generation: u64) {}
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Backing {
    #[default]
    Cpu,
    Gpu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirtyAtlasRect {
    pub page: usize,
    pub rect: [u32; 4],
    pub slot: [u32; 4],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirtyImages {
    None,
    Rects(Vec<DirtyAtlasRect>),
    Whole,
}

impl DirtyImages {
    #[inline]
    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    #[inline]
    pub fn is_whole(&self) -> bool {
        matches!(self, Self::Whole)
    }

    #[inline]
    pub fn as_rects(&self) -> &[DirtyAtlasRect] {
        match self {
            Self::Rects(rects) => rects.as_slice(),
            Self::None | Self::Whole => &[],
        }
    }
}

#[doc(hidden)]
pub struct BlockUpload {
    _private: (),
}

impl BlockUpload {
    #[inline]
    pub fn level(&self, _level: usize) -> Option<(u32, u32, &[u8])> {
        None
    }

    #[inline]
    pub fn decode_level_rgba(&self, _level: usize) -> Option<(u32, u32, Vec<u8>)> {
        None
    }
}

#[doc(hidden)]
pub struct StandaloneUpload {
    _private: (),
}

impl StandaloneUpload {
    #[inline]
    pub fn size(&self) -> [u32; 2] {
        [0, 0]
    }

    #[inline]
    pub fn mip_count(&self) -> usize {
        0
    }

    #[inline]
    pub fn mip_dimensions(&self, _level: usize) -> Option<(u32, u32)> {
        None
    }

    #[inline]
    pub fn mip(&self, _level: usize) -> Option<(u32, u32, &[u8])> {
        None
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[inline]
    pub fn has_external_gpu_source(&self) -> bool {
        false
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[inline]
    pub fn take_external_gpu_source(
        &self,
        _target_w: u32,
        _target_h: u32,
    ) -> Option<Box<dyn std::any::Any>> {
        None
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[inline]
    pub fn release_external_gpu_source(&self) {}
}

pub struct ImagePage {
    pub width: u32,
    pub height: u32,
    pub dirty: Option<(u32, u32)>,
    data: Vec<u8>,
}

impl ImagePage {
    #[inline]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    #[inline]
    pub fn data_mut(&mut self) -> &mut Vec<u8> {
        &mut self.data
    }

    #[inline]
    pub fn data_capacity(&self) -> usize {
        self.data.capacity()
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        false
    }

    #[inline]
    pub fn page_id(&self) -> u64 {
        0
    }

    #[inline]
    pub fn content_gen(&self) -> u64 {
        0
    }

    #[inline]
    pub fn bump_content_gen(&mut self) {}

    #[inline]
    pub fn block_meta(&self) -> Option<BlockPageMeta> {
        None
    }

    #[inline]
    pub fn standalone_meta(&self) -> Option<StandalonePageMeta> {
        None
    }

    #[inline]
    pub fn pixel_bytes(&self) -> usize {
        0
    }

    #[inline]
    pub fn cpu_bytes(&self) -> usize {
        0
    }

    #[inline]
    pub fn used_pixel_bytes(&self) -> usize {
        0
    }

    #[inline]
    pub fn is_shown(&self) -> bool {
        false
    }

    #[doc(hidden)]
    #[inline]
    pub fn tail_meta(&self) -> Option<TailPageMeta> {
        None
    }

    #[doc(hidden)]
    #[inline]
    pub fn shared_tail_ref(&self) -> Option<&SharedTailPageRef> {
        None
    }

    #[doc(hidden)]
    #[inline]
    pub fn needs_upload_retry(&self) -> bool {
        false
    }
}

#[derive(Default)]
pub struct ImageAtlas {
    pub pages: Vec<ImagePage>,
    backing: Backing,
    gpu_device_key: Option<u64>,
    animated_paused: bool,
    dirty_epoch: u64,
    full_sync_epoch: u64,
    #[doc(hidden)]
    pub copies: u64,
}

impl ImageAtlas {
    #[inline]
    pub fn set_animated_images_paused(&mut self, paused: bool) -> bool {
        let changed = self.animated_paused != paused;
        self.animated_paused = paused;
        changed
    }

    #[inline]
    pub fn animated_images_paused(&self) -> bool {
        self.animated_paused
    }

    #[doc(hidden)]
    #[inline]
    pub fn set_gpu_device_key(&mut self, key: Option<u64>) {
        self.gpu_device_key = key;
    }

    #[doc(hidden)]
    #[inline]
    pub fn gpu_device_key(&self) -> Option<u64> {
        self.gpu_device_key
    }

    #[inline]
    pub fn place(&mut self, pixels: &Pixels, drawn: [f32; 2]) -> Option<Placed> {
        self.place_at(pixels, drawn, None).map(|(placed, _)| placed)
    }

    #[inline]
    pub fn place_at(
        &mut self,
        _pixels: &Pixels,
        _drawn: [f32; 2],
        _now: Option<f64>,
    ) -> Option<(Placed, Option<f64>)> {
        None
    }

    #[inline]
    pub fn place_at_filtered(
        &mut self,
        _pixels: &Pixels,
        _drawn: [f32; 2],
        _now: Option<f64>,
        _filter: ImageFilter,
    ) -> Option<(Placed, Option<f64>)> {
        None
    }

    #[inline]
    pub fn place_at_filtered_held(
        &mut self,
        _pixels: &Pixels,
        _drawn: [f32; 2],
        _now: Option<f64>,
        _filter: ImageFilter,
    ) -> Option<(Placed, Option<f64>, Option<Held>)> {
        None
    }

    #[doc(hidden)]
    #[inline]
    pub fn take_block_upload(&self, _index: usize) -> Option<BlockUpload> {
        None
    }

    #[doc(hidden)]
    #[inline]
    pub fn finish_block_upload(&mut self, _index: usize, _upload: BlockUpload) {}

    #[doc(hidden)]
    #[inline]
    pub fn mark_block_page_uploaded(&mut self, _index: usize) {}

    #[doc(hidden)]
    #[inline]
    pub fn request_block_reload(&mut self, _index: usize) {}

    #[doc(hidden)]
    #[inline]
    pub fn is_gpu_budget_active(&self) -> bool {
        false
    }

    #[inline]
    pub fn resident_bytes(&self) -> u64 {
        0
    }

    #[inline]
    pub fn residency_budget(&self) -> Option<GpuBudget> {
        None
    }

    #[doc(hidden)]
    #[inline]
    pub fn attach_budget_head_control(
        &self,
        _source_id: u64,
        _generation: u64,
        _bytes: u64,
        _control: Arc<dyn GpuHeadControl>,
        _supports_purgeable: bool,
    ) {
    }

    #[doc(hidden)]
    #[inline]
    pub fn rest_unseen(&mut self) {
        let _cleared = self.clear();
    }

    #[doc(hidden)]
    #[inline]
    pub fn on_memory_pressure(&mut self, _critical: bool, _unseen: bool) {}

    #[doc(hidden)]
    #[inline]
    pub fn on_memory_pressure_with_moves(
        &mut self,
        _critical: bool,
        _unseen: bool,
        _pinned: impl Fn(usize, [u32; 4]) -> bool,
    ) -> Vec<RelocatedSlot> {
        Vec::new()
    }

    #[inline]
    pub fn dirty_images(&self) -> DirtyImages {
        DirtyImages::None
    }

    #[doc(hidden)]
    #[inline]
    pub fn try_refresh_shown_in_place(&mut self) -> Option<Vec<(u64, u64)>> {
        None
    }

    #[doc(hidden)]
    #[inline]
    pub fn has_any_unsealed_frees(&self) -> bool {
        false
    }

    #[doc(hidden)]
    #[inline]
    pub fn page_has_unsealed_frees(&self, _index: usize) -> bool {
        false
    }

    #[doc(hidden)]
    #[inline]
    pub fn seal_page_free_serial(&mut self, _index: usize) -> Option<u64> {
        None
    }

    #[doc(hidden)]
    #[inline]
    pub fn advance_page_retired_serial(&mut self, _index: usize, _completed: u64) {}

    #[doc(hidden)]
    #[inline]
    pub fn retire_all_page_frees(&mut self, _index: usize) {}

    #[doc(hidden)]
    #[inline]
    pub fn page_needs_upload_retry(&self, _index: usize) -> bool {
        false
    }

    #[doc(hidden)]
    #[inline]
    pub fn page_can_budget_incremental(&self, _index: usize) -> bool {
        false
    }

    #[doc(hidden)]
    #[inline]
    pub fn peek_budgeted_pending_write_rects(
        &mut self,
        _index: usize,
        _budget_remaining: usize,
        _deferred_uploaded_any: bool,
        out: &mut Vec<[u32; 4]>,
    ) -> bool {
        out.clear();
        false
    }

    #[doc(hidden)]
    #[inline]
    pub fn drain_page_uploads_budgeted(
        &mut self,
        _index: usize,
        _force_full: bool,
        _budget_remaining: &mut usize,
        _deferred_uploaded_any: &mut bool,
        _upload: impl FnMut(u32, u32, u32, u32, &[u8]),
    ) -> bool {
        false
    }

    #[doc(hidden)]
    #[inline]
    pub fn placed_version(&self, pixels: &Pixels, _placed: &Placed) -> (u64, u64) {
        (pixels.signature().0, 0)
    }

    #[doc(hidden)]
    #[inline]
    pub fn collect_page_slot_tags(&self, _page: usize, out: &mut Vec<(u64, u64)>) {
        out.clear();
    }

    #[inline]
    pub fn can_hold(&self, _held: &Held) -> bool {
        false
    }

    #[inline]
    pub fn hold(&mut self, _held: &Held) -> bool {
        false
    }

    #[doc(hidden)]
    #[inline]
    pub fn hold_all(&mut self, held: &[Held]) -> bool {
        held.is_empty()
    }

    #[doc(hidden)]
    #[inline]
    pub fn has_slot(&self, _pixels: &Pixels, _level: usize) -> bool {
        false
    }

    #[doc(hidden)]
    #[inline]
    pub fn layout_gen(&self) -> u64 {
        0
    }

    #[doc(hidden)]
    #[inline]
    pub fn note_cached_pixels(&mut self, _pixels: &[(Pixels, u64)]) {}

    #[doc(hidden)]
    #[inline]
    pub fn all_shown_current(&self) -> bool {
        true
    }

    #[inline]
    pub fn clear(&mut self) -> bool {
        self.dirty_epoch = self.dirty_epoch.wrapping_add(1).max(1);
        self.full_sync_epoch = self.full_sync_epoch.wrapping_add(1).max(1);
        false
    }

    #[doc(hidden)]
    #[inline]
    pub fn clear_defer_reloads(&mut self) -> bool {
        self.clear()
    }

    #[inline]
    pub fn page_needs_upload(&self, _index: usize) -> bool {
        false
    }

    #[doc(hidden)]
    #[inline]
    pub fn page_writes_all_disjoint(&self, _index: usize) -> bool {
        true
    }

    #[doc(hidden)]
    #[inline]
    pub fn peek_pending_write_rects(&self, _index: usize, out: &mut Vec<[u32; 4]>) -> bool {
        out.clear();
        false
    }

    #[doc(hidden)]
    #[inline]
    pub fn page_slots_covered_by(&self, _index: usize, _rects: &[[u32; 4]]) -> bool {
        false
    }

    #[inline]
    pub fn page_used_rows(&self, _index: usize) -> u32 {
        0
    }

    #[doc(hidden)]
    #[inline]
    pub fn atlas_id(&self) -> u64 {
        0
    }

    #[doc(hidden)]
    #[inline]
    pub fn dirty_epoch(&self) -> u64 {
        self.dirty_epoch
    }

    #[doc(hidden)]
    #[inline]
    pub fn full_sync_epoch(&self) -> u64 {
        self.full_sync_epoch
    }

    #[doc(hidden)]
    #[inline]
    pub fn take_dirty_pages(&mut self, out: &mut Vec<usize>) {
        out.clear();
    }

    #[inline]
    pub fn set_backing(&mut self, backing: Backing) {
        self.backing = backing;
    }

    #[inline]
    pub fn release_cpu_pages(&mut self) {
        self.backing = Backing::Gpu;
    }

    #[inline]
    pub fn cpu_bytes(&self) -> usize {
        0
    }

    #[inline]
    pub fn read_page_rgba(&self, _index: usize) -> Vec<u8> {
        Vec::new()
    }

    #[doc(hidden)]
    #[inline]
    pub fn read_pages_rgba_for_capture(
        &self,
        _requests: &[(usize, Vec<[u32; 4]>)],
        _timeout: std::time::Duration,
    ) -> Result<Vec<(usize, Vec<u8>)>, String> {
        Ok(Vec::new())
    }

    #[inline]
    pub fn invalidate(&mut self) {
        self.full_sync_epoch = self.full_sync_epoch.wrapping_add(1).max(1);
        self.dirty_epoch = self.dirty_epoch.wrapping_add(1).max(1);
    }

    #[inline]
    pub fn end_frame(&mut self) {}

    #[doc(hidden)]
    #[inline]
    pub fn end_overlay_frame(&mut self) {}

    #[doc(hidden)]
    #[inline]
    pub fn active_gpu_slot_ptrs(&self) -> HashSet<usize> {
        Default::default()
    }

    #[doc(hidden)]
    #[inline]
    pub fn place_offscreen(&mut self, _pixels: &Pixels, _drawn: [f32; 2]) -> Option<Placed> {
        None
    }

    #[doc(hidden)]
    #[inline]
    pub fn rect_is_dirty(&self, _page: usize, _uv: [f32; 4]) -> bool {
        true
    }

    #[doc(hidden)]
    #[inline]
    pub fn mark_settled_visibility(&mut self, _on_screen: impl FnMut(usize, [u32; 4]) -> bool) {}

    #[inline]
    pub fn rest(&mut self) {}

    #[doc(hidden)]
    #[inline]
    pub fn rest_with_moves(&mut self) -> Vec<RelocatedSlot> {
        Vec::new()
    }

    #[doc(hidden)]
    #[inline]
    pub fn rest_with_moves_pinned_quiet(
        &mut self,
        _pinned: impl Fn(usize, [u32; 4]) -> bool,
    ) -> Vec<RelocatedSlot> {
        Vec::new()
    }

    #[doc(hidden)]
    #[inline]
    pub fn rest_with_moves_pinned(
        &mut self,
        _pinned: impl Fn(usize, [u32; 4]) -> bool,
    ) -> Vec<RelocatedSlot> {
        Vec::new()
    }

    #[inline]
    pub fn trim_unused(&mut self) {}

    #[doc(hidden)]
    #[inline]
    pub fn page_gpu_handle(&self, _index: usize, _device_key: u64) -> Option<GpuImageHandle> {
        None
    }

    #[doc(hidden)]
    #[inline]
    pub fn publish_standalone_page_handle(
        &self,
        _index: usize,
        _device_key: u64,
        _generation: u64,
        _alive: std::sync::Weak<std::sync::atomic::AtomicBool>,
        _handle: GpuImageHandle,
    ) -> Option<std::sync::Weak<super::gpu::gpu_upload::GpuResidentSlot>> {
        None
    }

    #[doc(hidden)]
    #[inline]
    pub fn take_standalone_upload(&self, _index: usize) -> Option<StandaloneUpload> {
        None
    }

    #[doc(hidden)]
    #[inline]
    pub fn finish_standalone_upload(&mut self, _index: usize, _upload: StandaloneUpload) {}

    #[doc(hidden)]
    #[inline]
    pub fn mark_standalone_page_uploaded(&mut self, _index: usize) {}

    #[doc(hidden)]
    #[inline]
    pub fn request_standalone_reload(&mut self, _index: usize) {}

    #[doc(hidden)]
    #[inline]
    pub fn drain_block_tail_uploads(
        &mut self,
        _index: usize,
        _force_full: bool,
        _native_ok: bool,
        _check_rect: impl FnMut(u32, u32, u32, u32, usize) -> bool,
        _write_rect: impl FnMut(u32, u32, u32, u32, &[u8]) -> bool,
    ) -> bool {
        false
    }

    #[inline]
    pub fn backing(&self) -> Backing {
        self.backing
    }

    #[inline]
    pub fn can_copy_rows_on_grow(&self, _index: usize) -> bool {
        false
    }

    #[inline]
    pub fn clear_page_uploads(&mut self, _index: usize) {}

    #[inline]
    pub fn drain_page_uploads(
        &mut self,
        _index: usize,
        _force_full: bool,
        _upload: impl FnMut(u32, u32, u32, u32, &[u8]),
    ) {
    }
}
