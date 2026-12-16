//! Per-device shared fixed-size GPU tail pool (`DeviceTailPool`) for budgeted `<= 64 px` mip
//! levels (#6505).
//!
//! Every window on a GPU device shares one `DeviceTailPool`, holding a single VRAM copy of each
//! live image's `<= 64 px` tail packed onto fixed-size textures (`256 × 256` RGBA8 or up to
//! `512 × 512`-aligned ASTC/BC7). All texture creation and region writes run off the UI thread
//! (with zero `MTLBlitCommandEncoder`s and zero GPU waits on physical Apple Silicon unified
//! memory). Dropping the last `Image` handle drops its [`TailSlotLease`], freeing the slot (and
//! immediately releasing the page texture and `GpuStats::tail_bytes` once empty).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use rune_image::{
    BlockFormat, GpuUploadPayload, PublishedTail, TailPageMeta, TailShelfAllocator,
    first_tail_level, tail_page_dimensions, tail_page_logical_bytes,
};

use crate::Renderer;
use crate::upload::compressed::block_wgpu_format;

/// Shared fixed-size GPU tail page texture referenced by every window's `ImageAtlas` on
/// `device_key`.
pub(crate) struct UploadedTailTexture {
    pub(crate) texture: rune_gpu::Texture,
    pub(crate) device_key: u64,
    pub(crate) page_id: u64,
}

struct TailPoolPage {
    page_id: u64,
    meta: TailPageMeta,
    native_block: bool,
    width: u32,
    height: u32,
    texture: Arc<UploadedTailTexture>,
    write_lock: Arc<Mutex<()>>,
    allocator: TailShelfAllocator,
    live_slots: usize,
    /// Freed slots paired with the per-submission completion fence captured at drop time;
    /// reclaimed individually back into `allocator` as soon as their captured GPU submission
    /// completes, even while newer frames keep sampling other slots on this same page.
    deferred_frees: Vec<(u32, u32, u32, rune_gpu::SharedTextureFence)>,
}

impl TailPoolPage {
    fn reclaim_completed_frees(&mut self) {
        if self.deferred_frees.is_empty() {
            return;
        }
        let tex = &self.texture.texture;
        let meta = self.meta;
        let page_w = self.width;
        let allocator = &mut self.allocator;
        self.deferred_frees.retain_mut(|(fx, fy, fw, fence)| {
            if rune_gpu::is_shared_texture_fence_complete(tex, fence) {
                allocator.free(meta, *fx, *fy, *fw, page_w);
                false
            } else {
                true
            }
        });
    }
}

struct TailPoolState {
    closed: bool,
    pages: Vec<TailPoolPage>,
}

/// Owned slot lease stored inside [`PublishedTail::lease`]. Dropping the last `Image` handle
/// drops the lease and frees the slot (and page texture if empty) immediately.
struct TailSlotLease {
    pool: Weak<DeviceTailPool>,
    page_id: u64,
    meta: TailPageMeta,
    x: u32,
    y: u32,
    w: u32,
}

impl Drop for TailSlotLease {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.upgrade() {
            pool.free_slot(self.page_id, self.meta, self.x, self.y, self.w);
        }
    }
}

pub(crate) struct DeviceTailPool {
    device_key: u64,
    max_texture_dim: u32,
    next_page_id: AtomicU64,
    state: Mutex<TailPoolState>,
}

impl DeviceTailPool {
    pub(crate) fn new(device_key: u64, max_texture_dim: u32) -> Arc<Self> {
        Arc::new(Self {
            device_key,
            max_texture_dim,
            next_page_id: AtomicU64::new(1),
            state: Mutex::new(TailPoolState { closed: false, pages: Vec::new() }),
        })
    }

    /// Drops every pooled tail page texture and clears this device's tail-byte accounting.
    pub(crate) fn clear(&self) {
        let dropped = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.closed = true;
            std::mem::take(&mut st.pages)
        };
        drop(dropped);
        rune_image::evict_device_tails(self.device_key);
    }

    fn free_slot(&self, page_id: u64, meta: TailPageMeta, x: u32, y: u32, w: u32) {
        let mut dropped_page = None;
        let mut unregistered = false;
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pos) = st.pages.iter().position(|p| p.page_id == page_id) {
                let page = &mut st.pages[pos];
                page.live_slots = page.live_slots.saturating_sub(1);
                if page.live_slots == 0 {
                    dropped_page = Some(st.pages.swap_remove(pos));
                    unregistered = true;
                } else {
                    page.reclaim_completed_frees();
                    let mut fence = rune_gpu::shared_texture_fence(&page.texture.texture);
                    if rune_gpu::is_shared_texture_fence_complete(&page.texture.texture, &mut fence) {
                        page.allocator.free(meta, x, y, w, page.width);
                    } else {
                        page.deferred_frees.push((x, y, w, fence));
                    }
                }
            }
        }
        drop(dropped_page);
        if unregistered {
            rune_image::unregister_device_tail_page(self.device_key, page_id);
        }
    }

    /// Allocates and writes the primary `<= 64 px` tail mip of `payload` into this device's
    /// shared tail pool off the UI thread, publishing a [`PublishedTail`] into `payload`'s slot.
    pub(crate) fn publish_tail(
        self: &Arc<Self>,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        alive: Weak<AtomicBool>,
        payload: &GpuUploadPayload,
    ) -> bool {
        self.publish_tail_level(device, queue, alive, payload, None)
    }

    /// Allocates and writes a specific `<= 64 px` tail mip `requested_level` (or the primary
    /// tail level when `None`) of `payload` into this device's shared tail pool off the UI thread.
    pub(crate) fn publish_tail_level(
        self: &Arc<Self>,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        alive: Weak<AtomicBool>,
        payload: &GpuUploadPayload,
        requested_level: Option<usize>,
    ) -> bool {
        if !payload.is_alive() {
            return false;
        }
        if let Some(lv) = requested_level {
            if payload.has_live_tail_level(self.device_key, lv) {
                return true;
            }
        } else if payload.has_live_tail(self.device_key) {
            return true;
        }
        let Some((tail_lv, tw, th, meta, native_block, target_format, owned_rgba)) =
            extract_tail_plan(device, self.max_texture_dim, payload, requested_level)
        else {
            return false;
        };

        let (bytes_slice, copy_w, copy_h, bpr, rows) = if let Some(rgba) = owned_rgba.as_deref() {
            (rgba, tw, th, tw * 4, th)
        } else if let TailPageMeta::Block { format, .. } = meta {
            let Some((_, _, bytes)) = payload.block_level(tail_lv) else {
                return false;
            };
            let (bw, bh) = format.block_dimensions();
            let pw = tw.next_multiple_of(bw);
            let ph = th.next_multiple_of(bh);
            (bytes, pw, ph, (pw / bw) * 16, ph / bh)
        } else {
            let Some((_, _, bytes)) = payload.rgba_mip(tail_lv) else {
                return false;
            };
            (bytes, tw, th, tw * 4, th)
        };

        let (page_w, page_h) = tail_page_dimensions(meta);
        if page_w.max(page_h) > self.max_texture_dim {
            return false;
        }

        // Try reusing an existing shared tail page of matching `(meta, native_block)` first.
        let existing = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed {
                return false;
            }
            // Reclaim completed per-slot fences on matching pages and pack fuller pages first
            // (descending `live_slots`) so sparse overflow pages drain and drop.
            let mut candidates: Vec<(usize, usize)> = Vec::new();
            for (idx, page) in st.pages.iter_mut().enumerate() {
                if page.meta != meta || page.native_block != native_block {
                    continue;
                }
                page.reclaim_completed_frees();
                candidates.push((idx, page.live_slots));
            }
            rune_core::sort::small_sort_unstable_by(&mut candidates, |a, b| b.1 < a.1);
            let mut found = None;
            for (idx, _) in candidates {
                let page = &mut st.pages[idx];
                if let Some((x, y)) = page.allocator.allocate(meta, tw, th, page.width, page.height) {
                    page.live_slots = page.live_slots.saturating_add(1);
                    found = Some((
                        page.page_id,
                        x,
                        y,
                        Arc::clone(&page.texture),
                        Arc::clone(&page.write_lock),
                    ));
                    break;
                }
            }
            found
        };

        let (page_id, x, y, page_texture) = if let Some((page_id, x, y, page_texture, write_lock)) =
            existing
        {
            let _guard = write_lock.lock().unwrap_or_else(|e| e.into_inner());
            write_tail_region(
                queue,
                &page_texture.texture,
                x,
                y,
                copy_w,
                copy_h,
                bpr,
                rows,
                bytes_slice,
            );
            (page_id, x, y, page_texture)
        } else {
            // Allocate a brand-new fixed-size shared tail page off the UI thread and write the
            // first slot BEFORE publishing it into `self.state.pages` so `uses == 0` for lazy zero.
            let mut allocator = TailShelfAllocator::new();
            let Some((x, y)) = allocator.allocate(meta, tw, th, page_w, page_h) else {
                return false;
            };
            let texture = create_tail_texture(device, target_format, native_block, page_w, page_h);
            let logical_bytes = if native_block || matches!(meta, TailPageMeta::Rgba8) {
                tail_page_logical_bytes(meta)
            } else {
                crate::residency::texture_logical_bytes(&texture)
            };
            write_tail_region(queue, &texture, x, y, copy_w, copy_h, bpr, rows, bytes_slice);
            let page_id = self.next_page_id.fetch_add(1, Ordering::Relaxed);
            let page_texture = Arc::new(UploadedTailTexture {
                texture,
                device_key: self.device_key,
                page_id,
            });
            let inserted = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.closed {
                    false
                } else {
                    st.pages.push(TailPoolPage {
                        page_id,
                        meta,
                        native_block,
                        width: page_w,
                        height: page_h,
                        texture: Arc::clone(&page_texture),
                        write_lock: Arc::new(Mutex::new(())),
                        allocator,
                        live_slots: 1,
                        deferred_frees: Vec::new(),
                    });
                    true
                }
            };
            if !inserted {
                return false;
            }
            rune_image::register_device_tail_page(self.device_key, page_id, logical_bytes);
            (page_id, x, y, page_texture)
        };

        let lease: Arc<dyn std::any::Any + Send + Sync> = Arc::new(TailSlotLease {
            pool: Arc::downgrade(self),
            page_id,
            meta,
            x,
            y,
            w: tw,
        });
        let published = PublishedTail {
            device_key: self.device_key,
            generation: payload.generation,
            level: tail_lv,
            page_id,
            page_size: [page_w, page_h],
            rect: [x, y, tw, th],
            meta,
            gamut: payload.gamut,
            page_texture,
            lease,
            alive,
        };
        payload.publish_tail(published)
    }
}

fn supports_block_format(device: &rune_gpu::Device, format: BlockFormat) -> bool {
    let feats = device.features();
    match format {
        BlockFormat::Bc7 => feats.contains(rune_gpu::Features::TEXTURE_COMPRESSION_BC),
        BlockFormat::Astc { .. } => feats.contains(rune_gpu::Features::TEXTURE_COMPRESSION_ASTC),
    }
}

#[allow(clippy::type_complexity)]
fn extract_tail_plan(
    device: &rune_gpu::Device,
    max_texture_dim: u32,
    payload: &GpuUploadPayload,
    requested_level: Option<usize>,
) -> Option<(usize, u32, u32, TailPageMeta, bool, rune_gpu::TextureFormat, Option<Vec<u8>>)> {
    if payload.is_blocks() {
        let info = payload.block_info()?;
        let (tail_lv, tw, th) = match requested_level {
            Some(lv) => {
                let (w, h, _) = payload.block_level(lv)?;
                if w == 0 || h == 0 || !rune_image::is_budget_tail_level(w, h) {
                    return None;
                }
                (lv, w, h)
            }
            None => first_tail_level(info.base_size, info.mip_count as usize)?,
        };
        let meta = TailPageMeta::Block {
            format: info.format,
            srgb: info.srgb,
            premultiplied: info.premultiplied,
        };
        let (page_w, page_h) = tail_page_dimensions(meta);
        let (bw, bh) = info.format.block_dimensions();
        let native_ok = supports_block_format(device, info.format)
            && page_w.is_multiple_of(bw)
            && page_h.is_multiple_of(bh)
            && page_w.max(page_h) <= max_texture_dim;
        if native_ok {
            let fmt = block_wgpu_format(info.format, info.srgb);
            Some((tail_lv, tw, th, meta, true, fmt, None))
        } else {
            let (dw, dh, rgba) = payload.decode_block_level_rgba(tail_lv)?;
            let fmt = if info.srgb {
                rune_gpu::TextureFormat::Rgba8UnormSrgb
            } else {
                rune_gpu::TextureFormat::Rgba8Unorm
            };
            Some((tail_lv, dw, dh, meta, false, fmt, Some(rgba)))
        }
    } else {
        let base = payload.size();
        let (tail_lv, tw, th) = match requested_level {
            Some(lv) => {
                let (w, h, _) = payload.rgba_mip(lv)?;
                if w == 0 || h == 0 || !rune_image::is_budget_tail_level(w, h) {
                    return None;
                }
                (lv, w, h)
            }
            None => first_tail_level(base, payload.mip_count())?,
        };
        Some((
            tail_lv,
            tw,
            th,
            TailPageMeta::Rgba8,
            false,
            rune_gpu::TextureFormat::Rgba8UnormSrgb,
            None,
        ))
    }
}

fn create_tail_texture(
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
    native_block: bool,
    width: u32,
    height: u32,
) -> rune_gpu::Texture {
    if native_block {
        Renderer::block_image_texture(device, format, width, height, 1)
    } else {
        Renderer::standalone_image_texture(device, format, width, height, 1)
    }
}

#[allow(clippy::too_many_arguments)]
fn write_tail_region(
    queue: &rune_gpu::Queue,
    texture: &rune_gpu::Texture,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    bytes_per_row: u32,
    rows_per_image: u32,
    bytes: &[u8],
) {
    #[cfg(any(test, feature = "test-hooks"))]
    super::worker::note_texture_write();
    let origin = rune_gpu::Origin3d { x, y, z: 0 };
    let layout = rune_gpu::TexelCopyBufferLayout {
        offset: 0,
        bytes_per_row: Some(bytes_per_row),
        rows_per_image: Some(rows_per_image),
    };
    let size = rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 };
    if rune_gpu::write_shared_texture_disjoint(texture, 0, origin, bytes, layout, size) {
        return;
    }
    queue.write_texture(
        rune_gpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin,
            aspect: rune_gpu::TextureAspect::All,
        },
        bytes,
        layout,
        size,
    );
}