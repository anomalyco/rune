//! Budgeted GPU head texture control (`ManagedHeadTexture` -> `MTLPurgeableState` + release) and
//! fixed-size block-compressed tail shelf page upload for [`Renderer`].

use std::sync::{Arc, Mutex, Weak};

use rune_image::pixels::ImageAtlas;
use rune_image::{BlockFormat, GpuHeadControl, GpuResidentSlot};

use crate::Renderer;
use crate::upload::compressed::{ImageSlotTexture, block_wgpu_format};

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

    pub(crate) fn unpin_all(&self) {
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
    fn drop(&mut self) {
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

/// Wrapper around `wgpu::Texture` so [`ManagedHeadTexture`] satisfies `Send + Sync` on
/// single-threaded `wasm32` where WebGPU handles contain `!Send` `Rc` / JS references.
struct HeadTexture(wgpu::Texture);

// SAFETY: `wasm32` without `atomics` is strictly single-threaded; all accesses and drops of the
// wrapped `wgpu::Texture` occur on that single thread.
#[cfg(all(target_arch = "wasm32", not(target_feature = "atomics")))]
#[allow(unsafe_code)]
unsafe impl Send for HeadTexture {}

// SAFETY: `wasm32` without `atomics` is strictly single-threaded; no cross-thread access to the
// wrapped `wgpu::Texture` can occur, and `ManagedHeadTexture` also serializes access behind a
// `Mutex`.
#[cfg(all(target_arch = "wasm32", not(target_feature = "atomics")))]
#[allow(unsafe_code)]
unsafe impl Sync for HeadTexture {}

/// Concrete [`GpuHeadControl`] owning a budgeted standalone head `wgpu::Texture` so the
/// process-wide residency coordinator can transition it between `NonVolatile`, `Volatile` (Metal
/// `MTLPurgeableState.volatile`), and `Empty`/released across windows and devices.
pub(crate) struct ManagedHeadTexture {
    texture: Mutex<Option<HeadTexture>>,
    slot: Option<Weak<GpuResidentSlot>>,
    device_key: u64,
    supports_purgeable: bool,
}

impl ManagedHeadTexture {
    pub(crate) fn new(
        texture: wgpu::Texture,
        slot: Option<Weak<GpuResidentSlot>>,
        device_key: u64,
        supports_purgeable: bool,
    ) -> Arc<dyn GpuHeadControl> {
        Arc::new(Self {
            texture: Mutex::new(Some(HeadTexture(texture))),
            slot,
            device_key,
            supports_purgeable,
        })
    }
}

impl GpuHeadControl for ManagedHeadTexture {
    fn set_volatile(&self) -> bool {
        if !self.supports_purgeable {
            return false;
        }
        let guard = self.texture.lock().unwrap_or_else(|e| e.into_inner());
        let Some(tex) = guard.as_ref() else {
            return false;
        };
        rune_gpu::set_texture_purgeable(&tex.0, rune_gpu::PurgeableState::Volatile).is_some()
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
            match rune_gpu::set_texture_purgeable(&tex.0, rune_gpu::PurgeableState::NonVolatile) {
                Some(rune_gpu::PurgeableState::Empty) => {
                    evicted_tex = guard.take();
                    false
                }
                Some(_) => true,
                None => false,
            }
        };
        if let Some(tex) = evicted_tex {
            tex.0.destroy();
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
        rune_gpu::set_texture_purgeable(&tex.0, rune_gpu::PurgeableState::Empty).is_some()
    }

    fn release(&self) {
        let tex = self.texture.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(tex) = tex {
            if self.supports_purgeable {
                let _prev = rune_gpu::set_texture_purgeable(&tex.0, rune_gpu::PurgeableState::Empty);
            }
            tex.0.destroy();
            drop(tex);
        }
        if let Some(slot) = self.slot.as_ref().and_then(Weak::upgrade) {
            slot.evict_device(self.device_key);
        }
    }
}

impl Renderer {
    /// Adopts a device-shared GPU tail pool page in O(1) with zero UI-thread texture creation and
    /// zero UI-thread pixel writes (#6505).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn adopt_shared_tail_page(
        &mut self,
        device: &wgpu::Device,
        images: &ImageAtlas,
        index: usize,
        shared: &rune_image::SharedTailPageRef,
        dropped_or_replaced: &mut bool,
    ) {
        if !shared.is_live() {
            if self.unbind_image_page(index) {
                self.layers.clear_image_version(index);
                self.layers.invalidate_caches_for_image_page(index);
                self.layers.bump_image_page_content(index);
                *dropped_or_replaced = true;
            }
            return;
        }
        let Ok(uploaded) = std::sync::Arc::clone(&shared.texture)
            .downcast::<crate::upload::tail_pool::UploadedTailTexture>()
        else {
            return;
        };
        if uploaded.device_key != shared.device_key || uploaded.page_id != shared.tail_page_id {
            return;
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
            return;
        }
        *dropped_or_replaced |= self.unbind_image_page(index);
        let bind = Self::image_bind_group_mip(
            device,
            &self.bind_layout,
            &self.globals,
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
        self.layers.bump_image_version(index);
        self.layers.sync_uploaded_image_slots(index, images);
        self.layers.invalidate_caches_for_image_page(index);
        self.layers.bump_image_page_content(index);
        #[cfg(any(test, feature = "test-hooks"))]
        crate::upload::worker::note_texture_adopted();
    }

    /// Uploads pending `<= 64 px` block-compressed tails into a fixed-size shared compressed
    /// texture (or a shared RGBA8 fallback texture when the GPU lacks ASTC/BC7).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn upload_block_tail_page(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        images: &mut ImageAtlas,
        index: usize,
        format: BlockFormat,
        srgb: bool,
        dropped_or_replaced: &mut bool,
    ) {
        if self.uploads.block_images.keys[index].is_some()
            || self.uploads.block_images.page_kinds[index].is_some()
        {
            *dropped_or_replaced |= self.unbind_image_page(index);
        }
        let (width, height) = {
            let page = &images.pages[index];
            (page.width, page.height)
        };
        let (bw, bh) = format.block_dimensions();
        let native_ok = self.supports_block_format_pub(device, format)
            && width.is_multiple_of(bw)
            && height.is_multiple_of(bh)
            && width.max(height) <= self.max_texture_dim;
        let target_format = if native_ok {
            block_wgpu_format(format, srgb)
        } else if srgb {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };
        let recreated = self.images[index].as_ref().is_none_or(|(t, _)| {
            t.width() != width
                || t.height() != height
                || t.format() != target_format
                || t.mip_level_count() != 1
        });
        if recreated {
            let prev = self.images[index].take();
            *dropped_or_replaced |= prev.is_some();
            let texture = if native_ok {
                Self::block_image_texture(device, target_format, width, height, 1)
            } else if srgb {
                Self::image_texture(device, width, height)
            } else {
                Self::standalone_image_texture(device, wgpu::TextureFormat::Rgba8Unorm, width, height, 1)
            };
            let bind = Self::image_bind_group_mip(
                device,
                &self.bind_layout,
                &self.globals,
                self.uber.outlines(),
                &self.atlas,
                &texture,
                &self.image_sampler,
                None,
                0,
            );
            self.images[index] = Some((ImageSlotTexture::Owned(texture.into()), bind));
            self.uploads.block_images.mip_levels[index] = 0;
            self.layers.bump_image_version(index);
        }
        let texture = &self.images[index].as_ref().unwrap().0;
        let uploaded = images.drain_block_tail_uploads(index, recreated, native_ok, |x, y, w, h, bytes| {
            #[cfg(any(test, feature = "test-hooks"))]
            crate::upload::worker::note_texture_write();
            let (bytes_per_row, rows_per_image) = if native_ok {
                ((w / bw) * 16, h / bh)
            } else {
                (w * 4, h)
            };
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x, y, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(rows_per_image),
                },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
        });
        if recreated || uploaded {
            self.layers.sync_uploaded_image_slots(index, images);
            self.layers.invalidate_caches_for_image_page(index);
            self.layers.bump_image_page_content(index);
        }
    }
}