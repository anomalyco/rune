//! Concrete zero-vtable `Queue`, `Surface`, `SurfaceTexture`, `CurrentSurfaceTexture`, and `util`
//! helpers for `vulkan::exports`.

use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use core::time::Duration;
use std::sync::{Arc, Mutex};

use rune_alloc::SmallBuf;
use super::super::vk_ffi as vk;

use crate::error_hub::ErrorHub;
use crate::types::{
    BufferAddress, BufferSize, DisplayHdrInfo, Extent3d, SubmissionIndex, SurfaceCapabilities,
    SurfaceConfiguration, SurfaceStatus, SurfaceTarget, TexelCopyBufferLayout,
    TexelCopyTextureInfo, TextureFormat, TextureUsages,
};

use super::super::device::VulkanDevice;
use super::super::surface::VulkanSurface;
use super::super::swapchain::{AcquireOutcome, VulkanSurfaceTexture};
use super::super::sync::VulkanQueue;
use super::command::CommandBuffer;
use super::resources::{self, Buffer, QueueWriteBufferView, Texture, TextureView};
use super::{Adapter, Device};

#[path = "surface_views.rs"]
mod views;

type SharedFrameSlot = Arc<Mutex<Option<VulkanSurfaceTexture>>>;
type LiveFrame = (SharedFrameSlot, Arc<AtomicBool>);

const LIVE_FRAME_ERR: &str =
    "Surface::get_current_texture: a previously acquired surface texture is still active or being acquired";

fn is_frame_live(entry: &LiveFrame) -> bool {
    entry.1.load(Ordering::Acquire) || entry.0.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

#[derive(Clone)]
pub struct Queue(pub(crate) VulkanQueue);

impl fmt::Debug for Queue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VulkanExportQueue")
    }
}

impl Queue {
    pub fn add_vk_wait_semaphore(&self, semaphore: vk::Semaphore, value: Option<u64>, stage_mask: vk::PipelineStageFlags) {
        self.0.add_vk_wait_semaphore(semaphore, value, stage_mask);
    }

    pub fn write_buffer(&self, buffer: &Buffer, offset: BufferAddress, data: &[u8]) {
        let Some(raw) = buffer.raw_vulkan() else { return };
        if let Err(err) = self.0.write_buffer(raw, offset, data) {
            resources::report_vk_error(&self.0.shared.error_hub, &err);
        }
    }

    #[must_use]
    pub fn write_buffer_with<'a>(
        &'a self,
        buffer: &'a Buffer,
        offset: BufferAddress,
        size: BufferSize,
    ) -> Option<QueueWriteBufferView<'a>> {
        QueueWriteBufferView::new(self, buffer, offset, size)
    }

    pub fn write_texture(
        &self,
        texture: TexelCopyTextureInfo<&Texture>,
        data: &[u8],
        layout: TexelCopyBufferLayout,
        size: Extent3d,
    ) {
        let Some(tex) = texture.texture.raw_vulkan() else { return };
        let Some(slice) = usize::try_from(layout.offset).ok().and_then(|s| data.get(s..)) else {
            resources::report_vk_error(&self.0.shared.error_hub, &super::super::VulkanError::InvalidArgument("write_texture data layout offset exceeds data length"));
            return;
        };
        if let Err(err) = self.0.write_texture_aspect(
            tex, texture.mip_level, texture.origin, texture.aspect, slice,
            layout.bytes_per_row.unwrap_or(0), layout.rows_per_image.unwrap_or(0), size,
        ) {
            resources::report_vk_error(&self.0.shared.error_hub, &err);
        }
    }

    /// Submits `command_buffers` to the Vulkan graphics queue and returns the submission index.
    ///
    /// After submission, earlier GPU-completed work is freed without waiting or running callbacks;
    /// map/work-done callbacks (and batches behind them) run during `Device::poll` or waits.
    #[inline]
    pub fn submit<I: IntoIterator<Item = CommandBuffer>>(&self, command_buffers: I) -> SubmissionIndex { self.submit_vec(command_buffers.into_iter().filter_map(|cb| cb.raw).collect()) }
    #[inline(never)]
    fn submit_vec(&self, cbs: Vec<super::super::command::VulkanCommandBuffer>) -> SubmissionIndex {
        // P0-2: ONLY attach swapchain acquire sync when the submitted command buffers actually
        // touch that exact swapchain `VkImage` — intervening uploads or other windows' submits
        // never steal an acquired frame. Peek without removing so failed submits (such as mapped
        // buffers) can retry and multi-submit frames share the slot until `present`, `Drop`, or
        // `invalidate_live_frame`; signal each target's present semaphore here when the batch
        // already ends in `PRESENT_SRC_KHR`, otherwise defer to `SurfaceTexture::present`.
        // Reject batches referencing ended swapchain acquisitions inside `submit_shared` (before
        // `pending_writes` and `vkQueueSubmit`) without locking or poisoning live surface slots.
        let has_stale = cbs.iter().any(super::super::sync::has_stale_swapchain_ref);
        let matched_slots = if has_stale { SmallBuf::new() } else { peek_matching_active_surfaces(&self.0.shared.active_surfaces, &cbs) };
        let res = if matched_slots.is_empty() {
            self.0.submit(cbs)
        } else {
            let mut guards: SmallBuf<_, 2> =
                matched_slots.iter().map(|s| s.lock().unwrap_or_else(|e| e.into_inner())).collect();
            let submitted = {
                let mut it = guards.iter_mut().filter_map(|g| g.as_mut());
                if let Some(a) = it.next() {
                    let (mut one, mut two, mut many);
                    let ts: &mut [&mut VulkanSurfaceTexture] = match it.next() {
                        None => { one = [a]; &mut one }
                        Some(b) => match it.next() {
                            None => { two = [a, b]; &mut two }
                            Some(c) => { many = vec![a, b, c]; many.extend(it); &mut many }
                        },
                    };
                    let out = self.0.submit_for_surfaces_with_mode(cbs, ts, super::super::sync::PresentSignalMode::WhenReady);
                    if out.0.is_err() { for t in ts { t.submit_failed = true; } }
                    Ok(out)
                } else { Err(cbs) }
            };
            drop(guards);
            match submitted {
                Ok((res, callbacks)) => { for cb in callbacks { cb(); } res }
                Err(cbs) => self.0.submit(cbs),
            }
        };
        match res {
            Ok(serial) => SubmissionIndex::new(serial),
            Err(err) => {
                resources::report_vk_error(&self.0.shared.error_hub, &err);
                SubmissionIndex::new(0)
            }
        }
    }

    pub fn present(&self, texture: SurfaceTexture) {
        texture.present();
    }

    #[must_use]
    pub fn get_timestamp_period(&self) -> f32 {
        self.0.get_timestamp_period()
    }

    pub fn on_submitted_work_done(&self, callback: impl FnOnce() + Send + 'static) {
        let cell = std::sync::Mutex::new(Some(callback));
        self.0.on_submitted_work_done(move || {
            if let Some(cb) = cell.lock().unwrap_or_else(|e| e.into_inner()).take() {
                cb();
            }
        });
    }
}

/// Shared surface state coordinating swapchain generation invalidation and deterministic teardown
/// before any owned window target drops (P0-1).
pub(crate) struct RawSurfaceSlot {
    pub(crate) surface: Option<Arc<VulkanSurface>>,
    pub(crate) configuring: usize,
}

struct ConfigureGuard<'a> {
    raw: &'a Mutex<RawSurfaceSlot>,
    active: bool,
}

impl Drop for ConfigureGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let mut slot = self.raw.lock().unwrap_or_else(|e| e.into_inner());
            slot.configuring = slot.configuring.saturating_sub(1);
        }
    }
}

struct AcquireGuard<'a> {
    acquiring: &'a AtomicBool,
}

impl Drop for AcquireGuard<'_> {
    fn drop(&mut self) {
        self.acquiring.store(false, Ordering::Release);
    }
}

pub(crate) struct SurfaceInner {
    /// Declared first so implicit drop order retires cached swapchain `VkImageView`s ahead of
    /// `raw` (`VulkanSurface`), `live_frame`, and `bound_device`.
    cached_views: Mutex<Option<views::SwapchainViewCache>>,
    pub(crate) raw: Mutex<RawSurfaceSlot>,
    pub(crate) swapchain_gen: AtomicU64,
    pub(crate) live_frame: Mutex<Option<LiveFrame>>,
    pub(crate) acquiring: AtomicBool,
    pub(crate) present_uncommitted: AtomicBool,
    pub(crate) bound_device: Mutex<Option<(VulkanDevice, TextureUsages, Arc<[TextureFormat]>)>>,
}

impl SurfaceInner {
    fn clone_raw(&self) -> Option<Arc<VulkanSurface>> {
        self.raw.lock().unwrap_or_else(|e| e.into_inner()).surface.clone()
    }

    fn invalidate_live_frame(&self) {
        self.swapchain_gen.fetch_add(1, Ordering::AcqRel);
        let live = self.live_frame.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some((_, frame_live)) = &live {
            frame_live.store(false, Ordering::Release);
        }
        let cached = self.cached_views.lock().unwrap_or_else(|e| e.into_inner()).take();
        let bound_dev = self
            .bound_device
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(d, _, _)| d.clone());
        if let (Some(dev), Some((slot, _))) = (bound_dev, live.as_ref()) {
            let mut active = dev.shared.active_surfaces.lock().unwrap_or_else(|e| e.into_inner());
            active.retain(|_, cur| !Arc::ptr_eq(cur, slot));
        }
        drop(cached);
        if let Some((slot, _)) = live {
            let taken = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(st) = taken {
                if let Some(surf) = self.clone_raw() {
                    surf.discard(st);
                }
            }
        }
    }
}

#[derive(Debug)]
pub enum CurrentSurfaceTexture {
    Success(SurfaceTexture),
    Suboptimal(SurfaceTexture),
    Timeout,
    Occluded,
    Outdated,
    Lost,
    Validation,
}

pub struct SurfaceTexture {
    pub texture: Texture,
    pub suboptimal: bool,
    inner: Arc<SurfaceInner>,
    swapchain_gen: u64,
    cache_slot: Option<u32>,
    image_info: Option<(u8, bool)>,
    device: VulkanDevice,
    hub: Arc<ErrorHub>,
    raw: SharedFrameSlot,
    frame_live: Option<Arc<AtomicBool>>,
}

impl PartialEq for SurfaceTexture { fn eq(&self, o: &Self) -> bool { self.texture == o.texture && self.suboptimal == o.suboptimal } }
impl Eq for SurfaceTexture {}
impl fmt::Debug for SurfaceTexture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportSurfaceTexture")
            .field("suboptimal", &self.suboptimal)
            .field("swapchain_gen", &self.swapchain_gen)
            .finish()
    }
}

pub(crate) fn peek_matching_active_surfaces(
    active_surfaces: &Mutex<rune_core::FxHashMap<vk::Image, SharedFrameSlot>>,
    cbs: &[super::super::command::VulkanCommandBuffer],
) -> SmallBuf<SharedFrameSlot, 2> {
    let map = active_surfaces.lock().unwrap_or_else(|e| e.into_inner());
    if map.is_empty() { return SmallBuf::new(); }
    let mut matched: SmallBuf<SharedFrameSlot, 2> = SmallBuf::new();
    let mut push_unique = |slot: &SharedFrameSlot| {
        if !matched.iter().any(|existing| Arc::ptr_eq(existing, slot)) {
            matched.push(Arc::clone(slot));
        }
    };
    for cb in cbs {
        for &img in &cb.uses.touched_images {
            if let Some(slot) = map.get(&img) {
                if !views::is_stale_swapchain_image(cb, img) { push_unique(slot); }
            }
        }
        for tr in &cb.uses.image_transitions {
            if let Some(slot) = map.get(&tr.texture.raw()) {
                if !views::is_stale_swapchain_texture(&tr.texture) { push_unique(slot); }
            }
        }
    }
    if matched.len() == 2 && Arc::as_ptr(&matched[1]).addr() < Arc::as_ptr(&matched[0]).addr() {
        let first = matched.remove(0);
        matched.push(first);
    } else if matched.len() > 2 {
        rune_core::sort::small_sort_unstable_by(matched.make_mut_slice(), |a, b| {
            Arc::as_ptr(a).addr() < Arc::as_ptr(b).addr()
        });
    }
    matched
}

#[cfg(test)]
pub(crate) fn take_matching_active_surfaces(
    active_surfaces: &Mutex<rune_core::FxHashMap<vk::Image, SharedFrameSlot>>,
    cbs: &[super::super::command::VulkanCommandBuffer],
) -> Vec<SharedFrameSlot> {
    let mut map = active_surfaces.lock().unwrap_or_else(|e| e.into_inner());
    if map.is_empty() {
        return Vec::new();
    }
    let mut matched = Vec::new();
    for cb in cbs {
        for &img in &cb.uses.touched_images {
            if let Some(slot) = map.remove(&img) {
                matched.push(slot);
            }
        }
        for tr in &cb.uses.image_transitions {
            if let Some(slot) = map.remove(&tr.texture.raw()) {
                matched.push(slot);
            }
        }
    }
    matched
}

impl SurfaceTexture {
    /// Returns `(image_index, image_preserved)` for an unclipped preserving swapchain image, or
    /// `None` when the swapchain is non-preserving (`clipped = VK_TRUE`) or its index exceeds `u8::MAX`.
    #[must_use]
    pub const fn swapchain_image_info(&self) -> Option<(u8, bool)> {
        self.image_info
    }

    /// Returns a cached whole-image 2D [`TextureView`] for this swapchain image and optional
    /// format override, invalidated before reconfigure, `unconfigure`, discard, or drop.
    #[must_use]
    pub fn cached_view(&self, format: Option<TextureFormat>) -> TextureView {
        views::cached_view(self, format)
    }

    fn release_frame(&mut self) -> Option<VulkanSurfaceTexture> {
        let frame_live = self.frame_live.take()?;
        frame_live.store(false, Ordering::Release);
        self.device
            .shared
            .active_surfaces
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, cur| !Arc::ptr_eq(cur, &self.raw));
        let taken = self.raw.lock().unwrap_or_else(|e| e.into_inner()).take();
        let cleared = {
            let mut live = self.inner.live_frame.lock().unwrap_or_else(|e| e.into_inner());
            if live.as_ref().is_some_and(|(slot, _)| Arc::ptr_eq(slot, &self.raw)) {
                live.take()
            } else {
                None
            }
        };
        drop(cleared);
        taken
    }

    pub fn present(mut self) {
        let taken = self.release_frame();
        if self.inner.swapchain_gen.load(Ordering::Acquire) != self.swapchain_gen {
            self.inner.present_uncommitted.store(true, Ordering::Release);
            if let Some(st) = taken {
                if let Some(surf) = self.inner.clone_raw() {
                    surf.discard(st);
                }
            }
            self.hub
                .report_validation("SurfaceTexture::present: surface was reconfigured or dropped");
            return;
        }
        let Some(mut st) = taken else {
            self.inner.present_uncommitted.store(true, Ordering::Release);
            return;
        };
        let queue = VulkanQueue::new(Arc::clone(&self.device.shared));
        if !st.acquire_consumed && !st.present_signaled { st.submit_failed = true; }
        if !st.present_signaled {
            if let Some(raw_tex) = self.texture.raw_vulkan() {
                st.generation.set_image_layout(st.index, raw_tex.committed_layout(0, 0));
            }
            let transition_cb = super::super::command::VulkanCommandEncoder::new(&self.device.shared)
                .and_then(|mut enc| {
                    enc.transition_surface_for_present(&st)?;
                    enc.finish()
                });
            let cb = match transition_cb {
                Ok(cb) => cb,
                Err(err) => {
                    self.inner.present_uncommitted.store(true, Ordering::Release);
                    resources::report_vk_error(&self.hub, &err);
                    if let Some(surf) = self.inner.clone_raw() {
                        surf.discard(st);
                    }
                    return;
                }
            };
            if let Err(err) = queue.submit_for_surface(vec![cb], &mut st) {
                self.inner.present_uncommitted.store(true, Ordering::Release);
                resources::report_vk_error(&self.hub, &err);
                if let Some(surf) = self.inner.clone_raw() {
                    surf.discard(st);
                }
                return;
            }
        }
        let Some(surf) = self.inner.clone_raw() else {
            self.inner.present_uncommitted.store(true, Ordering::Release);
            return;
        };
        match surf.present(&queue, st) {
            Ok(SurfaceStatus::Good | SurfaceStatus::Suboptimal) => {
                self.inner.present_uncommitted.store(false, Ordering::Release);
            }
            Ok(_) => self.inner.present_uncommitted.store(true, Ordering::Release),
            Err(err) => {
                self.inner.present_uncommitted.store(true, Ordering::Release);
                resources::report_vk_error(&self.hub, &err);
            }
        }
    }
}

impl Drop for SurfaceTexture {
    fn drop(&mut self) {
        if let Some(st) = self.release_frame() {
            let cached = {
                let mut g = self.inner.cached_views.lock().unwrap_or_else(|e| e.into_inner());
                if g.as_ref().is_some_and(|e| e.matches_generation(&st.generation)) { g.take() } else { None }
            };
            drop(cached);
            if let Some(surf) = self.inner.clone_raw() {
                surf.discard(st);
            }
        }
    }
}

/// Concrete Vulkan presentation surface retaining any owned window target until AFTER
/// `VkSwapchainKHR` and `VkSurfaceKHR` are synchronously destroyed in `Drop` (P0-1).
pub struct Surface<'window> {
    pub(crate) inner: Arc<SurfaceInner>,
    /// Serializes `configure` and `unconfigure` strictly outside `inner.raw` and
    /// `VulkanSurface::config_lock`; never acquired by `get_current_texture`, `present`, or `presents_rects`.
    config_lock: Mutex<()>,
    _target: Option<SurfaceTarget<'window>>,
}

impl Drop for Surface<'_> {
    fn drop(&mut self) {
        // P0-1: invalidate any acquired frame, retire swapchain before `VkSurfaceKHR`, and
        // drop `VulkanSurface` BEFORE Rust drops `_target` (the window owner).
        self.inner.invalidate_live_frame();
        if let Some(surf) = self.inner.clone_raw() {
            surf.unconfigure();
        }
        let bound = self
            .inner
            .bound_device
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some((dev, _, _)) = bound {
            if !dev.shared.is_hardware_lost() {
                let last = dev.shared.sync.last_submitted_serial();
                if last > 0 {
                    dev.shared
                        .sync
                        .wait_for_serial(&dev.shared, last, Some(Duration::from_secs(5)))
                        .ok();
                }
            }
        }
        let raw = self.inner.raw.lock().unwrap_or_else(|e| e.into_inner()).surface.take();
        drop(raw);
    }
}

impl fmt::Debug for Surface<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VulkanExportSurface")
    }
}

impl<'window> Surface<'window> {
    pub(crate) fn new(raw: VulkanSurface, target: Option<SurfaceTarget<'window>>) -> Self {
        Self {
            inner: Arc::new(SurfaceInner {
                cached_views: Mutex::new(None),
                raw: Mutex::new(RawSurfaceSlot { surface: Some(Arc::new(raw)), configuring: 0 }),
                swapchain_gen: AtomicU64::new(0),
                live_frame: Mutex::new(None),
                acquiring: AtomicBool::new(false),
                present_uncommitted: AtomicBool::new(false),
                bound_device: Mutex::new(None),
            }),
            config_lock: Mutex::new(()),
            _target: target,
        }
    }

    pub(crate) fn with_raw<R>(&self, f: impl FnOnce(&VulkanSurface) -> R) -> Option<R> {
        let surf = self.inner.clone_raw()?;
        Some(f(&surf))
    }

    #[must_use]
    pub fn get_capabilities(&self, adapter: &Adapter) -> SurfaceCapabilities {
        self.with_raw(|s| s.capabilities(&adapter.0).unwrap_or_default())
            .unwrap_or_default()
    }

    #[must_use]
    pub fn get_default_config(
        &self,
        adapter: &Adapter,
        width: u32,
        height: u32,
    ) -> Option<SurfaceConfiguration> {
        let caps = self.get_capabilities(adapter);
        let format = *caps.formats.first()?;
        let present_mode = *caps.present_modes.first()?;
        let alpha_mode = *caps.alpha_modes.first()?;
        Some(SurfaceConfiguration {
            usage: TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: Default::default(),
            width,
            height,
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: Vec::new(),
        })
    }

    #[must_use]
    pub fn display_hdr_info(&self, _adapter: &Adapter) -> DisplayHdrInfo {
        DisplayHdrInfo::default()
    }

    pub fn configure(&self, device: &Device, config: &SurfaceConfiguration) {
        if device.0.shared.error_hub.is_destroyed_or_lost() {
            return;
        }
        let cfg_guard = self.config_lock.lock().unwrap_or_else(|e| e.into_inner());
        // Lock order: `config_lock` -> `live_frame` -> `inner.raw` -> `bound_device` /
        // `VulkanSurface::state` (`cached_views` is a strict leaf lock; `VulkanSurface::config_lock`
        // stays outside `inner.raw` and `live_frame`). Reserve `configuring` before
        // `invalidate_live_frame()` so no acquire can slip in and repopulate `cached_views`.
        let (surf, mut guard) = {
            let mut slot = self.inner.raw.lock().unwrap_or_else(|e| e.into_inner());
            slot.configuring += 1;
            (slot.surface.clone(), ConfigureGuard { raw: &self.inner.raw, active: true })
        };
        self.inner.invalidate_live_frame();
        self.inner.present_uncommitted.store(false, Ordering::Release);
        let Some(surf) = surf else {
            return;
        };
        match surf.configure(&device.0, config) {
            Ok(()) => {
                let mut slot = self.inner.raw.lock().unwrap_or_else(|e| e.into_inner());
                let mut bound = self.inner.bound_device.lock().unwrap_or_else(|e| e.into_inner());
                let prev = bound.replace((device.0.clone(), config.usage, Arc::from(config.view_formats.as_slice())));
                self.inner.swapchain_gen.fetch_add(1, Ordering::AcqRel);
                slot.configuring = slot.configuring.saturating_sub(1);
                guard.active = false;
                drop((bound, slot, guard, cfg_guard));
                drop(prev);
            }
            Err(err) => {
                drop(guard);
                drop(cfg_guard);
                resources::report_vk_error(&device.0.shared.error_hub, &err);
            }
        }
    }

    pub fn unconfigure(&self) {
        let cfg_guard = self.config_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (surf, mut guard) = {
            let mut slot = self.inner.raw.lock().unwrap_or_else(|e| e.into_inner());
            slot.configuring += 1;
            (slot.surface.clone(), ConfigureGuard { raw: &self.inner.raw, active: true })
        };
        self.inner.invalidate_live_frame();
        if let Some(s) = surf {
            s.unconfigure();
        }
        let mut slot = self.inner.raw.lock().unwrap_or_else(|e| e.into_inner());
        let mut bound = self.inner.bound_device.lock().unwrap_or_else(|e| e.into_inner());
        let prev = bound.take();
        self.inner.swapchain_gen.fetch_add(1, Ordering::AcqRel);
        slot.configuring = slot.configuring.saturating_sub(1);
        guard.active = false;
        drop((bound, slot, guard, cfg_guard));
        drop(prev);
    }

    #[must_use]
    pub fn presents_rects(&self) -> bool {
        self.with_raw(VulkanSurface::presents_rects).unwrap_or(false)
    }

    pub fn set_present_rects(&self, rects: &[[i32; 4]]) {
        self.with_raw(|s| s.set_present_rects(rects));
    }

    #[must_use]
    pub fn take_present_uncommitted(&self) -> bool {
        self.inner.present_uncommitted.swap(false, Ordering::AcqRel)
    }

    pub fn set_next_acquire_timeout(&self, timeout: Option<Duration>) -> bool {
        self.with_raw(|s| s.set_next_acquire_timeout(timeout))
            .unwrap_or(false)
    }
    #[must_use] pub fn supports_display_timing(&self) -> bool { self.with_raw(VulkanSurface::supports_display_timing).unwrap_or(false) }
    pub fn set_next_present_id(&self, id: u32) { self.with_raw(|s| s.set_next_present_id(id)); }
    #[must_use] pub fn refresh_cycle_duration_ns(&self) -> Option<u64> { self.with_raw(VulkanSurface::refresh_cycle_duration_ns).flatten() }
    pub fn take_past_presentation_timings(&self, out: &mut Vec<crate::types::PastPresentationTiming>) { self.with_raw(|s| s.take_past_presentation_timings(out)); }

    #[must_use]
    pub fn get_current_texture(&self) -> CurrentSurfaceTexture {
        let (generation, device, usage, view_formats, surf, acquire_guard) = {
            let live_guard = self.inner.live_frame.lock().unwrap_or_else(|e| e.into_inner());
            let live_busy = live_guard.as_ref().is_some_and(is_frame_live);
            let slot = self.inner.raw.lock().unwrap_or_else(|e| e.into_inner());
            if slot.configuring > 0 {
                return CurrentSurfaceTexture::Outdated;
            }
            let Some(surf) = slot.surface.clone() else {
                return CurrentSurfaceTexture::Lost;
            };
            let bound = self
                .inner
                .bound_device
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let Some((device, usage, view_formats)) = bound else {
                return CurrentSurfaceTexture::Validation;
            };
            let generation = self.inner.swapchain_gen.load(Ordering::Acquire);
            // Atomically reserve acquisition under `live_frame` so a concurrent caller cannot pass
            // the check and block inside Vulkan before the acquired frame is published.
            let acquire_guard = if live_busy
                || self.inner.acquiring.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err()
            {
                None
            } else {
                Some(AcquireGuard { acquiring: &self.inner.acquiring })
            };
            (generation, device, usage, view_formats, surf, acquire_guard)
        };
        let Some(_acquire_guard) = acquire_guard else {
            drop(surf);
            device.shared.error_hub.report_validation(LIVE_FRAME_ERR);
            return CurrentSurfaceTexture::Validation;
        };
        // Release `live_frame`, `inner.raw`, and `bound_device` before acquiring so completion
        // callbacks invoked while polling semaphore fences can re-enter `Surface` freely.
        let outcome = surf.acquire_next_texture(None);
        drop(surf);
        match outcome {
            Ok(AcquireOutcome::Acquired(st)) => {
                self.finish_acquired_texture(generation, device, usage, view_formats, st)
            }
            Ok(AcquireOutcome::Status(SurfaceStatus::Timeout)) => CurrentSurfaceTexture::Timeout,
            Ok(AcquireOutcome::Status(SurfaceStatus::Occluded)) => CurrentSurfaceTexture::Occluded,
            Ok(AcquireOutcome::Status(SurfaceStatus::Outdated)) => CurrentSurfaceTexture::Outdated,
            Ok(AcquireOutcome::Status(SurfaceStatus::Validation)) => CurrentSurfaceTexture::Validation,
            Ok(AcquireOutcome::Status(_)) | Err(_) => CurrentSurfaceTexture::Lost,
        }
    }

    pub(crate) fn finish_acquired_texture(
        &self,
        generation: u64,
        device: VulkanDevice,
        usage: TextureUsages,
        view_formats: Arc<[TextureFormat]>,
        st: VulkanSurfaceTexture,
    ) -> CurrentSurfaceTexture {
        let suboptimal = st.is_suboptimal();
        let image_info = st.generation.allows_preserving.then(|| u8::try_from(st.image_index()).ok().map(|i| (i, st.image_preserved()))).flatten();
        let init_layout = st.generation.image_layout(st.index);
        let raw_image = st.raw_image();
        let format = st.format();
        let extent = st.extent();
        let mut live_guard = self.inner.live_frame.lock().unwrap_or_else(|e| e.into_inner());
        let (still_live, valid, cacheable) = {
            let slot = self.inner.raw.lock().unwrap_or_else(|e| e.into_inner());
            let still_live = slot.surface.is_some();
            let bound_matches = self
                .inner
                .bound_device
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .is_some_and(|(cur_dev, cur_usage, cur_vf)| {
                    Arc::ptr_eq(&cur_dev.shared, &device.shared)
                        && Arc::ptr_eq(&cur_dev.shared, &st.generation.device)
                        && *cur_usage == usage
                        && *cur_vf == view_formats
                });
            let valid = still_live
                && slot.configuring == 0
                && bound_matches
                && self.inner.swapchain_gen.load(Ordering::Acquire) == generation;
            let cacheable = valid && slot.surface.as_ref().is_some_and(|s| s.has_active_swapchain());
            (still_live, valid, cacheable)
        };
        if !valid {
            drop(live_guard);
            // Drains pending semaphores and marks the stale generation for recreation.
            drop(st);
            return if still_live {
                CurrentSurfaceTexture::Outdated
            } else {
                CurrentSurfaceTexture::Lost
            };
        }
        if live_guard.as_ref().is_some_and(is_frame_live) {
            drop(live_guard);
            // Drains pending semaphores so a concurrent acquire cannot overwrite the active slot.
            drop(st);
            device.shared.error_hub.report_validation(LIVE_FRAME_ERR);
            return CurrentSurfaceTexture::Validation;
        }
        let frame_live = Arc::new(AtomicBool::new(true));
        let cache_slot = (cacheable && (st.index as usize) < st.generation.images.len()).then_some(st.index);
        let tex = views::new_swapchain_texture(
            &device, &st.generation, raw_image, format, extent, usage, view_formats, init_layout,
            &frame_live,
        );
        let shared_st: SharedFrameSlot = Arc::new(Mutex::new(Some(st)));
        let prev_live = live_guard.replace((Arc::clone(&shared_st), Arc::clone(&frame_live)));
        device
            .shared
            .active_surfaces
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(tex.raw(), Arc::clone(&shared_st));
        drop(live_guard);
        drop(prev_live);
        let hub = Arc::clone(&device.shared.error_hub);
        let wrapped = SurfaceTexture {
            texture: Texture::valid(tex),
            suboptimal,
            inner: Arc::clone(&self.inner),
            swapchain_gen: generation,
            cache_slot,
            image_info,
            device,
            hub,
            raw: shared_st,
            frame_live: Some(frame_live),
        };
        if suboptimal {
            CurrentSurfaceTexture::Suboptimal(wrapped)
        } else {
            CurrentSurfaceTexture::Success(wrapped)
        }
    }
}

/// Utility compatibility helpers matching `wgpu::util`.
pub mod util {
    use crate::types::{BufferDescriptor, BufferUsages, Label};

    use super::{Buffer, Device};

    #[derive(Clone, Debug)]
    pub struct BufferInitDescriptor<'a> {
        pub label: Label<'a>,
        pub contents: &'a [u8],
        pub usage: BufferUsages,
    }

    pub trait DeviceExt {
        fn create_buffer_init(&self, descriptor: &BufferInitDescriptor<'_>) -> Buffer;
    }

    impl DeviceExt for Device {
        fn create_buffer_init(&self, descriptor: &BufferInitDescriptor<'_>) -> Buffer {
            let len = descriptor.contents.len() as u64;
            let padded = (len + 3) & !3;
            let buffer = self.create_buffer(&BufferDescriptor {
                label: descriptor.label,
                size: padded,
                usage: descriptor.usage,
                mapped_at_creation: true,
            });
            if buffer.raw_vulkan().is_none() {
                return buffer;
            }
            if padded > 0 {
                if let Ok(mut view) = buffer.slice(..padded).get_mapped_range_mut() {
                    view[..descriptor.contents.len()].copy_from_slice(descriptor.contents);
                    view[descriptor.contents.len()..].fill(0);
                }
            }
            buffer.unmap();
            buffer
        }
    }
}