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
use crate::upload::head_control::{
    checked_block_phys_dims, checked_block_write_layout, checked_rgba_write_layout,
    max_mip_level_count,
};

#[inline]
pub(crate) fn expected_tail_mip_dims(base_size: [u32; 2], level: u32) -> (u32, u32) {
    (
        base_size[0].checked_shr(level).unwrap_or(0).max(1),
        base_size[1].checked_shr(level).unwrap_or(0).max(1),
    )
}

/// Validates `meta`'s block format (if compressed) before computing fixed tail-page dimensions
/// bounded by `max_texture_dim`.
#[inline]
pub(crate) fn checked_tail_page_dims(
    meta: TailPageMeta,
    max_texture_dim: u32,
) -> Option<(u32, u32)> {
    if let TailPageMeta::Block { format, .. } = meta
        && !format.is_valid()
    {
        return None;
    }
    let (page_w, page_h) = tail_page_dimensions(meta);
    (page_w > 0 && page_h > 0 && page_w.max(page_h) <= max_texture_dim).then_some((page_w, page_h))
}

/// Validates a tail upload's copy layout against `(page_w, page_h)` and `max_texture_dim` before
/// allocating a shelf slot or creating a GPU texture, returning
/// `(copy_w, copy_h, bytes_per_row, rows_per_image)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_tail_write_layout(
    meta: TailPageMeta,
    native_block: bool,
    tw: u32,
    th: u32,
    page_w: u32,
    page_h: u32,
    max_texture_dim: u32,
    bytes_len: usize,
) -> Option<(u32, u32, u32, u32)> {
    if tw == 0
        || th == 0
        || page_w == 0
        || page_h == 0
        || page_w.max(page_h) > max_texture_dim
        || tw > page_w
        || th > page_h
        || !rune_image::is_budget_tail_level(tw, th)
    {
        return None;
    }
    let bound = max_texture_dim.min(page_w.max(page_h));
    match meta {
        TailPageMeta::Block { format, .. } if native_block => {
            if checked_block_phys_dims(format, page_w, page_h, max_texture_dim)
                != Some((page_w, page_h))
            {
                return None;
            }
            checked_block_write_layout(format, tw, th, bound, bytes_len)
                .filter(|&(pw, ph, _, _)| pw <= page_w && ph <= page_h)
        }
        TailPageMeta::Block { format, .. } => {
            let (aw, ah) = checked_block_phys_dims(format, tw, th, bound)?;
            if aw > page_w || ah > page_h {
                return None;
            }
            let bpr = checked_rgba_write_layout(tw, th, bound, bytes_len)?;
            Some((tw, th, bpr, th))
        }
        TailPageMeta::Rgba8 => {
            if native_block {
                return None;
            }
            let bpr = checked_rgba_write_layout(tw, th, bound, bytes_len)?;
            Some((tw, th, bpr, th))
        }
    }
}

/// Validates the compressed source slice length for a software-decoded block mip before calling
/// the ASTC/BC7 decoder (which silently skips truncated blocks). Uses `u32::MAX` for physical
/// block rounding because the decoded target texture is RGBA8 (`w × h <= max_dim`), not a
/// block-aligned GPU texture.
#[inline]
pub(crate) fn validate_block_fallback_source(
    format: BlockFormat,
    w: u32,
    h: u32,
    max_dim: u32,
    bytes_len: usize,
) -> bool {
    w > 0
        && h > 0
        && w.max(h) <= max_dim
        && checked_block_write_layout(format, w, h, u32::MAX, bytes_len).is_some()
}

/// Validates a compressed block tail's shelf bounds and source byte length before invoking the
/// software ASTC/BC7 decoder (which silently skips truncated blocks).
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) fn validate_tail_block_fallback_source(
    format: BlockFormat,
    tw: u32,
    th: u32,
    page_w: u32,
    page_h: u32,
    max_texture_dim: u32,
    block_len: usize,
) -> bool {
    if page_w == 0
        || page_h == 0
        || page_w.max(page_h) > max_texture_dim
        || tw > page_w
        || th > page_h
        || !rune_image::is_budget_tail_level(tw, th)
    {
        return false;
    }
    checked_block_write_layout(format, tw, th, max_texture_dim.min(page_w.max(page_h)), block_len)
        .is_some_and(|(aw, ah, _, _)| aw <= page_w && ah <= page_h)
}

/// Validates a software-decoded RGBA8 fallback tail against its expected mip dimensions and target
/// page bounds before allocating a shelf slot.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) fn validate_tail_decoded_fallback(
    meta: TailPageMeta,
    expected_w: u32,
    expected_h: u32,
    dw: u32,
    dh: u32,
    page_w: u32,
    page_h: u32,
    max_texture_dim: u32,
    rgba_len: usize,
) -> Option<(u32, u32, u32, u32)> {
    if dw != expected_w || dh != expected_h {
        return None;
    }
    validate_tail_write_layout(meta, false, dw, dh, page_w, page_h, max_texture_dim, rgba_len)
}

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

        let Some((page_w, page_h)) = checked_tail_page_dims(meta, self.max_texture_dim) else {
            return false;
        };
        let bytes_slice = if let Some(rgba) = owned_rgba.as_deref() {
            rgba
        } else if matches!(meta, TailPageMeta::Block { .. }) {
            let Some((lw, lh, bytes)) = payload.block_level(tail_lv) else {
                return false;
            };
            if (lw, lh) != (tw, th) {
                return false;
            }
            bytes
        } else {
            let Some((lw, lh, bytes)) = payload.rgba_mip(tail_lv) else {
                return false;
            };
            if (lw, lh) != (tw, th) {
                return false;
            }
            bytes
        };
        let Some((copy_w, copy_h, bpr, rows)) = validate_tail_write_layout(
            meta,
            native_block,
            tw,
            th,
            page_w,
            page_h,
            self.max_texture_dim,
            bytes_slice.len(),
        ) else {
            return false;
        };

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
                if page.meta != meta
                    || page.native_block != native_block
                    || page.width != page_w
                    || page.height != page_h
                {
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
        if !info.format.is_valid() {
            return None;
        }
        let (phys_base_w, phys_base_h) =
            checked_block_phys_dims(info.format, info.base_size[0], info.base_size[1], u32::MAX)?;
        if info.mip_count == 0 || info.mip_count > max_mip_level_count(phys_base_w, phys_base_h) {
            return None;
        }
        let meta = TailPageMeta::Block {
            format: info.format,
            srgb: info.srgb,
            premultiplied: info.premultiplied,
        };
        let (page_w, page_h) = checked_tail_page_dims(meta, max_texture_dim)?;
        let (tail_lv, tw, th, block_len) = match requested_level {
            Some(lv) => {
                let lv_u32 = u32::try_from(lv).ok()?;
                if lv_u32 >= info.mip_count {
                    return None;
                }
                let (w, h, bytes) = payload.block_level(lv)?;
                if (w, h) != expected_tail_mip_dims(info.base_size, lv_u32) {
                    return None;
                }
                (lv, w, h, bytes.len())
            }
            None => {
                let (lv, exp_w, exp_h) = first_tail_level(info.base_size, info.mip_count as usize)?;
                let (w, h, bytes) = payload.block_level(lv)?;
                if (w, h) != (exp_w, exp_h) {
                    return None;
                }
                (lv, w, h, bytes.len())
            }
        };
        if tw == 0
            || th == 0
            || tw > page_w
            || th > page_h
            || !rune_image::is_budget_tail_level(tw, th)
        {
            return None;
        }
        let native_ok = supports_block_format(device, info.format)
            && checked_block_phys_dims(info.format, page_w, page_h, max_texture_dim)
                == Some((page_w, page_h));
        if native_ok {
            validate_tail_write_layout(
                meta,
                true,
                tw,
                th,
                page_w,
                page_h,
                max_texture_dim,
                block_len,
            )?;
            let fmt = block_wgpu_format(info.format, info.srgb);
            Some((tail_lv, tw, th, meta, true, fmt, None))
        } else {
            if !validate_tail_block_fallback_source(
                info.format,
                tw,
                th,
                page_w,
                page_h,
                max_texture_dim,
                block_len,
            ) {
                return None;
            }
            let (dw, dh, rgba) = payload.decode_block_level_rgba(tail_lv)?;
            validate_tail_decoded_fallback(
                meta,
                tw,
                th,
                dw,
                dh,
                page_w,
                page_h,
                max_texture_dim,
                rgba.len(),
            )?;
            let fmt = if info.srgb {
                rune_gpu::TextureFormat::Rgba8UnormSrgb
            } else {
                rune_gpu::TextureFormat::Rgba8Unorm
            };
            Some((tail_lv, dw, dh, meta, false, fmt, Some(rgba)))
        }
    } else {
        let base = payload.size();
        let mip_count = payload.mip_count();
        if base[0] == 0
            || base[1] == 0
            || mip_count == 0
            || mip_count > max_mip_level_count(base[0], base[1]) as usize
        {
            return None;
        }
        let (page_w, page_h) = checked_tail_page_dims(TailPageMeta::Rgba8, max_texture_dim)?;
        let (tail_lv, exp_w, exp_h) = match requested_level {
            Some(lv) if lv < mip_count => {
                let (w, h) = expected_tail_mip_dims(base, u32::try_from(lv).ok()?);
                (lv, w, h)
            }
            Some(_) => return None,
            None => first_tail_level(base, mip_count)?,
        };
        let is_gpu_only = rune_image::place::is_gpu_only_payload(payload.source_id, payload.generation);
        let (tw, th, owned_rgba) = if tail_lv >= 1 && !is_gpu_only {
            let exp_len = usize::try_from(exp_w).ok()?.checked_mul(usize::try_from(exp_h).ok()?)?.checked_mul(4)?;
            validate_tail_write_layout(TailPageMeta::Rgba8, false, exp_w, exp_h, page_w, page_h, max_texture_dim, exp_len)?;
            let (bw, bh, mip0) = payload.rgba_mip(0)?;
            if [bw, bh] != base { return None; }
            checked_rgba_write_layout(bw, bh, u32::MAX, mip0.len())?;
            (exp_w, exp_h, Some(downsample_premul_srgb_area(bw, bh, mip0, exp_w, exp_h)?))
        } else {
            let (w, h, bytes) = payload.rgba_mip(tail_lv)?;
            if (w, h) != (exp_w, exp_h) { return None; }
            validate_tail_write_layout(TailPageMeta::Rgba8, false, w, h, page_w, page_h, max_texture_dim, bytes.len())?;
            (w, h, None)
        };
        Some((
            tail_lv,
            tw,
            th,
            TailPageMeta::Rgba8,
            false,
            rune_gpu::TextureFormat::Rgba8UnormSrgb,
            owned_rgba,
        ))
    }
}

static SRGB_DECODE_LUT: std::sync::LazyLock<[f64; 256]> = std::sync::LazyLock::new(|| {
    std::array::from_fn(|i| f64::from(rune_core::color::srgb_decode(i as f32 / 255.0)))
});

/// Directly area-downsamples linear-premultiplied sRGB `mip 0` (`sw × sh`) to `dw × dh` (`<= 16 KiB`
/// tail) without invoking `payload.rgba_mip(tail_lv)` or triggering lazy CPU `build_sub_mips`.
fn downsample_premul_srgb_area(sw: u32, sh: u32, src: &[u8], dw: u32, dh: u32) -> Option<Vec<u8>> {
    let (swu, shu, dwu, dhu) = (sw as usize, sh as usize, dw as usize, dh as usize);
    if swu == 0 || shu == 0 || dwu == 0 || dhu == 0 || dw > sw || dh > sh { return None; }
    if src.len() < swu.checked_mul(shu)?.checked_mul(4)? { return None; }
    let mut out = Vec::new();
    out.try_reserve_exact(dwu.checked_mul(dhu)?.checked_mul(4)?).ok()?;
    let mut row = Vec::new();
    row.try_reserve_exact(dwu).ok()?;
    row.resize(dwu, [0.0f64; 4]);
    let dec = &*SRGB_DECODE_LUT;
    let (sx_scale, sy_scale) = (f64::from(sw) / f64::from(dw), f64::from(sh) / f64::from(dh));
    for dy in 0..dhu {
        let y0 = dy as f64 * sy_scale;
        let y1 = if dy + 1 == dhu { f64::from(sh) } else { (dy + 1) as f64 * sy_scale };
        let sy0 = (y0.floor() as usize).min(shu - 1);
        let sy1 = (y1.ceil() as usize).min(shu).max(sy0 + 1);
        row.fill([0.0; 4]);
        let mut wy_sum = 0.0f64;
        for sy in sy0..sy1 {
            let wy = (y1.min((sy + 1) as f64) - y0.max(sy as f64)).max(0.0);
            if wy == 0.0 { continue; }
            wy_sum += wy;
            let line = &src[sy * swu * 4..(sy + 1) * swu * 4];
            for (dx, acc) in row.iter_mut().enumerate() {
                let x0 = dx as f64 * sx_scale;
                let x1 = if dx + 1 == dwu { f64::from(sw) } else { (dx + 1) as f64 * sx_scale };
                let sx0 = (x0.floor() as usize).min(swu - 1);
                let sx1 = (x1.ceil() as usize).min(swu).max(sx0 + 1);
                let (mut sr, mut sg, mut sb, mut sa) = (0.0, 0.0, 0.0, 0.0);
                for sx in sx0..sx1 {
                    let wx = (x1.min((sx + 1) as f64) - x0.max(sx as f64)).max(0.0);
                    let o = sx * 4;
                    sr += dec[line[o] as usize] * wx;
                    sg += dec[line[o + 1] as usize] * wx;
                    sb += dec[line[o + 2] as usize] * wx;
                    sa += f64::from(line[o + 3]) * wx;
                }
                let inv_x = wy / (x1 - x0);
                acc[0] += sr * inv_x; acc[1] += sg * inv_x; acc[2] += sb * inv_x; acc[3] += sa * inv_x;
            }
        }
        let inv_y = if wy_sum > 0.0 { 1.0 / wy_sum } else { 0.0 };
        for acc in &row {
            let a = (acc[3] * inv_y).clamp(0.0, 255.0).round() as u8;
            if a == 0 { out.extend_from_slice(&[0, 0, 0, 0]); continue; }
            let max_lin = f32::from(a) / 255.0;
            let enc = |c: f64| {
                let v = ((c * inv_y) as f32).clamp(0.0, max_lin);
                (rune_core::color::srgb_encode(v).clamp(0.0, 1.0) * 255.0).round() as u8
            };
            out.extend_from_slice(&[enc(acc[0]), enc(acc[1]), enc(acc[2]), a]);
        }
    }
    Some(out)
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