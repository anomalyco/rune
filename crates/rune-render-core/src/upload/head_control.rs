//! Budgeted GPU head texture control (`ManagedHeadTexture` -> `MTLPurgeableState` + release) and
//! fixed-size block-compressed tail shelf page upload for [`Renderer`].

#[cfg(target_arch = "wasm32")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use rune_image::pixels::ImageAtlas;
use rune_image::{BlockFormat, GpuHeadControl, GpuResidentSlot};

use crate::Renderer;
use crate::upload::compressed::{ImageSlotTexture, block_wgpu_format};

mod mip_group;
#[cfg(any(target_arch = "wasm32", test))]
mod pinned;

#[cfg(test)]
pub(crate) use mip_group::MipGroupProbe;
pub(crate) use mip_group::{
    OwnedMipGroupControl, OwnedMipGroupLease, checked_block_phys_dims, checked_block_write_layout,
    checked_rgba_write_layout, max_mip_level_count, validate_block_upload_mips,
};

/// Tracks `ImageAtlas` IDs whose drawn heads are pinned against background-upload eviction until
/// the current frame's `queue.submit` completes (or this renderer drops).
#[derive(Default)]
pub(crate) struct PinnedBudgetAtlases(Mutex<Vec<u64>>);

impl PinnedBudgetAtlases {
    pub(crate) fn pin(&self, atlas_id: u64) {
        if !rune_image::gpu_budget_active() {
            return;
        }
        rune_image::pin_atlas_for_submit(atlas_id);
        let mut list = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !list.contains(&atlas_id) {
            list.push(atlas_id);
        }
    }

    #[inline]
    pub(crate) fn unpin_all(&self) {
        if !rune_core::render_used::image_used() {
            return;
        }
        drain_pending_head_drops();
        let ids = {
            let mut list = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if list.is_empty() {
                return;
            }
            std::mem::take(&mut *list)
        };
        for id in ids {
            rune_image::unpin_atlas_after_submit(id);
        }
    }

    #[cfg(any(target_os = "macos", target_os = "android"))]
    pub(crate) fn take_guard(&self) -> PlainSubmitPinGuard {
        let mut list = self.0.lock().unwrap_or_else(|e| e.into_inner());
        PlainSubmitPinGuard(std::mem::take(&mut *list))
    }
}

/// Guard returned by [`Renderer::note_plain_submit`] that keeps drawn budgeted image heads pinned
/// across off-thread `PresentWorker` handoff until `queue.submit` finishes (or the guard drops).
#[cfg(any(target_os = "macos", target_os = "android"))]
#[must_use = "drop after queue.submit completes so drawn image heads stay pinned through handoff"]
pub struct PlainSubmitPinGuard(Vec<u64>);

#[cfg(any(target_os = "macos", target_os = "android"))]
impl Drop for PlainSubmitPinGuard {
    #[inline]
    fn drop(&mut self) {
        if !rune_core::render_used::image_used() {
            return;
        }
        for id in self.0.drain(..) {
            rune_image::unpin_atlas_after_submit(id);
        }
    }
}

impl Drop for PinnedBudgetAtlases {
    fn drop(&mut self) {
        self.unpin_all();
    }
}

#[cfg(target_arch = "wasm32")]
mod wasm_store {
    use std::cell::RefCell;
    use std::sync::Arc;

    use super::pinned::{self, Disposition, OwnerInbox, OwnerTable};

    rune_core::tls::thread_local! {
        static OWNER: RefCell<Option<OwnerTable<rune_gpu::Texture>>> = const { RefCell::new(None) };
    }

    pub(super) fn insert(texture: rune_gpu::Texture) -> (Arc<OwnerInbox>, u64) {
        pinned::insert(&OWNER, rune_staging::retire_texture, texture)
    }

    pub(super) fn dispose(inbox: &Arc<OwnerInbox>, id: u64, disposition: Disposition) {
        pinned::dispose(&OWNER, rune_staging::retire_texture, inbox, id, disposition);
    }

    pub(super) fn drain_current_thread() {
        pinned::drain_current_thread(&OWNER, rune_staging::retire_texture);
    }

    pub(super) fn clear_current_thread() {
        pinned::clear_current_thread(&OWNER);
    }
}

/// Drains any lock-free off-thread [`ManagedHeadTexture`] disposals targeting the current thread
/// on `wasm32` (wait-free O(1) null check when empty; no-op on native targets).
#[inline]
pub fn drain_pending_head_drops() {
    #[cfg(target_arch = "wasm32")]
    if rune_core::render_used::image_used() {
        wasm_store::drain_current_thread();
    }
}

/// Explicitly closes and reclaims the current thread's `wasm32` [`ManagedHeadTexture`] owner
/// table, running pending `Destroy` disposals and dropping any remaining cloned handles on this
/// thread without waiting for Wasm TLS destructors. No-op on native targets.
#[inline]
pub fn clear_current_thread_head_textures() {
    #[cfg(target_arch = "wasm32")]
    if rune_core::render_used::image_used() {
        wasm_store::clear_current_thread();
    }
}

/// Handles `wasm32` device teardown: drains pending off-thread disposals while another live device
/// remains on this thread, or explicitly clears the thread's owner table once the last device drops.
#[cfg(target_arch = "wasm32")]
pub(crate) fn on_wasm_device_teardown(has_other_live_device: bool) {
    if !rune_core::render_used::image_used() {
        return;
    }
    if has_other_live_device {
        wasm_store::drain_current_thread();
    } else {
        wasm_store::clear_current_thread();
    }
}

/// Thread-safe handle to a `wasm32` `wgpu::Texture` stored in its owning thread's `wasm_store`.
#[cfg(target_arch = "wasm32")]
struct WasmHeadTexture {
    inbox: Arc<pinned::OwnerInbox>,
    id: u64,
    live: AtomicBool,
}

#[cfg(target_arch = "wasm32")]
impl WasmHeadTexture {
    fn new(texture: rune_gpu::Texture) -> Self {
        let (inbox, id) = wasm_store::insert(texture);
        Self {
            inbox,
            id,
            live: AtomicBool::new(true),
        }
    }

    #[inline]
    fn is_live(&self) -> bool {
        self.live.load(Ordering::Acquire)
    }

    fn release(&self) {
        if self.live.swap(false, Ordering::AcqRel) {
            wasm_store::dispose(&self.inbox, self.id, pinned::Disposition::Destroy);
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for WasmHeadTexture {
    fn drop(&mut self) {
        if self.live.swap(false, Ordering::AcqRel) {
            wasm_store::dispose(&self.inbox, self.id, pinned::Disposition::DropOnly);
        }
    }
}

/// Concrete [`GpuHeadControl`] owning a budgeted standalone head `wgpu::Texture` so the
/// process-wide residency coordinator can transition it between `NonVolatile`, `Volatile` (Metal
/// `MTLPurgeableState.volatile`), and `Empty`/released across windows and devices.
///
/// On `wasm32` (both single-threaded and `+atomics`), WebGPU/WebGL2 `wgpu::Texture` handles are
/// `!Send + !Sync` and bound to the thread that owns the device. Storing the texture in a
/// thread-local table backed by a lock-free per-owner disposal inbox keeps `ManagedHeadTexture`
/// safely `Send + Sync` without `unsafe impl Send / Sync` or blocking locks, and ensures every
/// texture destruction or drop runs strictly on its owning thread.
pub(crate) struct ManagedHeadTexture {
    #[cfg(not(target_arch = "wasm32"))]
    texture: Mutex<Option<rune_gpu::Texture>>,
    #[cfg(target_arch = "wasm32")]
    texture: WasmHeadTexture,
    slot: Option<Weak<GpuResidentSlot>>,
    device_key: u64,
    supports_purgeable: bool,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    assert_send_sync::<ManagedHeadTexture>();
    assert_send_sync::<OwnedMipGroupControl>();
    assert_send_sync::<OwnedMipGroupLease>();
    assert_send_sync::<PinnedBudgetAtlases>();
};

impl ManagedHeadTexture {
    pub(crate) fn new_control(
        texture: rune_gpu::Texture,
        slot: Option<Weak<GpuResidentSlot>>,
        device_key: u64,
        supports_purgeable: bool,
    ) -> Arc<dyn GpuHeadControl> {
        #[cfg(not(target_arch = "wasm32"))]
        let texture = Mutex::new(Some(texture));
        #[cfg(target_arch = "wasm32")]
        let texture = WasmHeadTexture::new(texture);
        Arc::new(Self {
            texture,
            slot,
            device_key,
            supports_purgeable,
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl GpuHeadControl for ManagedHeadTexture {
    fn set_volatile(&self) -> bool {
        if !self.supports_purgeable {
            return false;
        }
        let guard = self.texture.lock().unwrap_or_else(|e| e.into_inner());
        let Some(tex) = guard.as_ref() else {
            return false;
        };
        rune_gpu::set_texture_purgeable(tex, rune_gpu::PurgeableState::Volatile).is_some()
    }

    fn make_non_volatile(&self) -> bool {
        let mut evicted_tex = None;
        let intact = {
            let mut guard = self.texture.lock().unwrap_or_else(|e| e.into_inner());
            let Some(tex) = guard.as_ref() else {
                return false;
            };
            if !self.supports_purgeable {
                return true;
            }
            match rune_gpu::set_texture_purgeable(tex, rune_gpu::PurgeableState::NonVolatile) {
                Some(rune_gpu::PurgeableState::Empty) => {
                    evicted_tex = guard.take();
                    false
                }
                Some(_) => true,
                None => false,
            }
        };
        if let Some(tex) = evicted_tex {
            tex.destroy();
            drop(tex);
            if let Some(slot) = self.slot.as_ref().and_then(Weak::upgrade) {
                slot.evict_device(self.device_key);
            }
        }
        intact
    }

    fn purge_empty_for_test(&self) -> bool {
        if !self.supports_purgeable {
            return false;
        }
        let guard = self.texture.lock().unwrap_or_else(|e| e.into_inner());
        let Some(tex) = guard.as_ref() else {
            return false;
        };
        rune_gpu::set_texture_purgeable(tex, rune_gpu::PurgeableState::Empty).is_some()
    }

    fn release(&self) {
        let tex = self.texture.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(tex) = tex {
            if self.supports_purgeable {
                let _prev = rune_gpu::set_texture_purgeable(&tex, rune_gpu::PurgeableState::Empty);
            }
            tex.destroy();
            drop(tex);
        }
        if let Some(slot) = self.slot.as_ref().and_then(Weak::upgrade) {
            slot.evict_device(self.device_key);
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl GpuHeadControl for ManagedHeadTexture {
    fn set_volatile(&self) -> bool {
        false
    }

    fn make_non_volatile(&self) -> bool {
        if !self.texture.is_live() {
            return false;
        }
        // WebGPU/WebGL2 lack purgeable texture storage; when `supports_purgeable` is false
        // (the normal case) the live texture remains intact, and if forced true the absent
        // backend purgeable API maps to `None` -> `false` just like native.
        !self.supports_purgeable
    }

    fn purge_empty_for_test(&self) -> bool {
        false
    }

    fn release(&self) {
        self.texture.release();
        if let Some(slot) = self.slot.as_ref().and_then(Weak::upgrade) {
            slot.evict_device(self.device_key);
        }
    }
}

impl Renderer {
    /// Adopts a device-shared GPU tail pool page in O(1) with zero UI-thread texture creation and
    /// zero UI-thread pixel writes (#6505). Returns `false` when the shared tail belongs to a
    /// different device/backend so the caller falls through cleanly to synchronous shelf/tail upload.
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn adopt_shared_tail_page(
        &mut self,
        device: &rune_gpu::Device,
        images: &ImageAtlas,
        index: usize,
        shared: &rune_image::SharedTailPageRef,
        uploader_key: Option<u64>,
        is_new_append: bool,
        dropped_or_replaced: &mut bool,
    ) -> bool {
        if uploader_key != Some(shared.device_key) {
            return false;
        }
        if !shared.is_live() {
            if self.unbind_image_page(index, images) {
                self.layers.clear_image_version(index);
                self.layers.invalidate_caches_for_image_page(index);
                self.layers.bump_image_page_content(index);
                *dropped_or_replaced = true;
            }
            return true;
        }
        let Ok(uploaded) = std::sync::Arc::clone(&shared.texture)
            .downcast::<crate::upload::tail_pool::UploadedTailTexture>()
        else {
            return false;
        };
        if uploaded.device_key != shared.device_key || uploaded.page_id != shared.tail_page_id {
            return false;
        }
        let kind = crate::upload::compressed::PageTexKind::SharedTail(
            shared.device_key,
            shared.tail_page_id,
        );
        let same_binding = self.uploads.block_images.page_kinds[index] == Some(kind)
            && self.images[index]
                .as_ref()
                .is_some_and(|(t, _)| *t == uploaded.texture);
        if same_binding {
            return true;
        }
        let replaced = self.unbind_image_page(index, images);
        *dropped_or_replaced |= replaced;
        let bind = Self::image_bind_group_mip(
            device,
            &self.bind_layout,
            &self.globals,
            &self.spatial_buf,
            self.uber.outlines(),
            &self.atlas,
            &uploaded.texture,
            &self.image_sampler,
            None,
            0,
        );
        self.images[index] = Some((ImageSlotTexture::Shared(uploaded.texture.clone()), bind));
        self.uploads.block_images.mip_levels[index] = 0;
        self.uploads.block_images.keys[index] = None;
        self.uploads.block_images.page_kinds[index] = Some(kind);
        if is_new_append && !replaced {
            self.layers.bump_image_version_preserving_uvs(index);
        } else {
            self.layers.bump_image_version(index);
        }
        self.layers.sync_uploaded_image_slots(index, images);
        self.layers.invalidate_caches_for_image_page(index);
        self.layers.bump_image_page_content(index);
        #[cfg(any(test, feature = "test-hooks"))]
        crate::upload::worker::note_texture_adopted();
        true
    }

    /// Uploads pending `<= 64 px` block-compressed tails into a fixed-size shared compressed
    /// texture (or a shared RGBA8 fallback texture when the GPU lacks ASTC/BC7). Returns `true`
    /// when a `with_gpu_only(true)` slot triggered an async reload and needs a retry on a future frame.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn upload_block_tail_page(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        images: &mut ImageAtlas,
        index: usize,
        format: BlockFormat,
        srgb: bool,
        is_new_append: bool,
        dropped_or_replaced: &mut bool,
    ) -> bool {
        let mut replaced = false;
        if self.uploads.block_images.keys[index].is_some()
            || self.uploads.block_images.page_kinds[index].is_some()
        {
            replaced |= self.unbind_image_page(index, images);
            *dropped_or_replaced |= replaced;
        }
        let (width, height) = {
            let page = &images.pages[index];
            (page.width, page.height)
        };
        const TAIL_MIP_COUNT: u32 = 1;
        if !format.is_valid()
            || width == 0
            || height == 0
            || width.max(height) > self.max_texture_dim
            || TAIL_MIP_COUNT > max_mip_level_count(width, height)
        {
            images.clear_page_uploads(index);
            return false;
        }
        let (bw, bh) = format.block_dimensions();
        let native_ok = checked_block_phys_dims(format, width, height, self.max_texture_dim)
            == Some((width, height))
            && self.supports_block_format_pub(device, format);
        let target_format = if native_ok {
            block_wgpu_format(format, srgb)
        } else if srgb {
            rune_gpu::TextureFormat::Rgba8UnormSrgb
        } else {
            rune_gpu::TextureFormat::Rgba8Unorm
        };
        let need_create = self.images[index].as_ref().is_none_or(|(t, _)| {
            t.width() != width
                || t.height() != height
                || t.format() != target_format
                || t.mip_level_count() != TAIL_MIP_COUNT
        });
        let force_full = need_create
            || images.pages[index].shared_tail_ref().is_some()
            || images.pages[index].needs_upload_retry();
        let max_dim = self.max_texture_dim;
        let check_layout = |x: u32, y: u32, w: u32, h: u32, byte_len: usize| {
            let layout = if native_ok {
                checked_block_write_layout(format, w, h, max_dim, byte_len).filter(|&(pw, ph, _, _)| {
                    pw == w && ph == h && x.is_multiple_of(bw) && y.is_multiple_of(bh)
                })
            } else {
                checked_rgba_write_layout(w, h, max_dim, byte_len).map(|bpr| (w, h, bpr, h))
            };
            layout.filter(|&(copy_w, copy_h, _, _)| {
                x.checked_add(copy_w).is_some_and(|end| end <= width)
                    && y.checked_add(copy_h).is_some_and(|end| end <= height)
            })
        };
        let mut recreated = false;
        let uploaded = images.drain_block_tail_uploads(
            index,
            force_full,
            native_ok,
            |x, y, w, h, len| !need_create || check_layout(x, y, w, h, len).is_some(),
            |x, y, w, h, bytes| {
                let Some((copy_w, copy_h, bytes_per_row, rows_per_image)) =
                    check_layout(x, y, w, h, bytes.len())
                else {
                    return false;
                };
                if need_create && !recreated {
                    let prev = self.images[index].take();
                    replaced |= prev.is_some();
                    *dropped_or_replaced |= prev.is_some();
                    let texture = if native_ok {
                        Self::block_image_texture(device, target_format, width, height, TAIL_MIP_COUNT)
                    } else if srgb {
                        Self::image_texture(device, width, height)
                    } else {
                        Self::standalone_image_texture(
                            device,
                            rune_gpu::TextureFormat::Rgba8Unorm,
                            width,
                            height,
                            TAIL_MIP_COUNT,
                        )
                    };
                    let bind = Self::image_bind_group_mip(
                        device,
                        &self.bind_layout,
                        &self.globals,
                        &self.spatial_buf,
                        self.uber.outlines(),
                        &self.atlas,
                        &texture,
                        &self.image_sampler,
                        None,
                        0,
                    );
                    self.images[index] = Some((ImageSlotTexture::Owned(texture.into()), bind));
                    self.uploads.block_images.mip_levels[index] = 0;
                    if is_new_append && !replaced {
                        self.layers.bump_image_version_preserving_uvs(index);
                    } else {
                        self.layers.bump_image_version(index);
                    }
                    recreated = true;
                }
                let Some((texture, _)) = self.images[index].as_ref() else {
                    return false;
                };
                #[cfg(any(test, feature = "test-hooks"))]
                crate::upload::worker::note_texture_write();
                queue.write_texture(
                    rune_gpu::TexelCopyTextureInfo {
                        texture,
                        mip_level: 0,
                        origin: rune_gpu::Origin3d { x, y, z: 0 },
                        aspect: rune_gpu::TextureAspect::All,
                    },
                    bytes,
                    rune_gpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(bytes_per_row),
                        rows_per_image: Some(rows_per_image),
                    },
                    rune_gpu::Extent3d { width: copy_w, height: copy_h, depth_or_array_layers: 1 },
                );
                true
            },
        );
        if recreated || uploaded {
            self.layers.sync_uploaded_image_slots(index, images);
            self.layers.invalidate_caches_for_image_page(index);
            self.layers.bump_image_page_content(index);
        }
        images.pages[index].needs_upload_retry()
    }
}

#[cfg(test)]
#[path = "head_control_tests.rs"]
mod tests;
