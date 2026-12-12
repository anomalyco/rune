//! Budgeted GPU head texture control (`ManagedHeadTexture` -> `MTLPurgeableState` + release) and
//! fixed-size block-compressed tail shelf page upload for [`Renderer`].

#[cfg(target_arch = "wasm32")]
use std::sync::atomic::{AtomicBool, Ordering};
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
        #[cfg(target_arch = "wasm32")]
        drain_deferred_wasm_releases();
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

/// Thread-local handle table and cross-thread deferred disposal queue used on `wasm32` (and in
/// multi-threaded unit tests) so `!Send + !Sync` `wgpu::Texture` handles remain strictly pinned to
/// the thread that owns the WebGPU/WebGL2 device while [`ManagedHeadTexture`] stays `Send + Sync`
/// without `unsafe`.
#[cfg(any(target_arch = "wasm32", test))]
mod pinned {
    use std::cell::RefCell;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::thread::LocalKey;

    use rustc_hash::{FxHashMap, FxHashSet};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Disposition {
        /// Explicit `GpuHeadControl::release()`: retire/destroy the GPU texture on its owning thread.
        Destroy,
        /// Dropped without `release()`: drop the cloned handle on its owning thread without
        /// destroying a texture that `Renderer` may still be drawing.
        DropOnly,
    }

    #[derive(Default)]
    struct PendingState {
        live_owners: FxHashSet<u64>,
        queues: FxHashMap<u64, Vec<(u64, Disposition)>>,
    }

    pub(super) struct PendingDisposals {
        pending_count: AtomicUsize,
        next_thread: AtomicU64,
        next_id: AtomicU64,
        state: Mutex<Option<PendingState>>,
    }

    impl PendingDisposals {
        pub(super) const fn new() -> Self {
            Self {
                pending_count: AtomicUsize::new(0),
                next_thread: AtomicU64::new(1),
                next_id: AtomicU64::new(1),
                state: Mutex::new(None),
            }
        }

        #[inline]
        pub(super) fn has_pending(&self) -> bool {
            self.pending_count.load(Ordering::Acquire) != 0
        }

        pub(super) fn alloc_id(&self) -> u64 {
            self.next_id.fetch_add(1, Ordering::Relaxed)
        }

        pub(super) fn register_owner_thread(&self) -> u64 {
            let key = self.next_thread.fetch_add(1, Ordering::Relaxed);
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.get_or_insert_with(PendingState::default).live_owners.insert(key);
            key
        }

        pub(super) fn enqueue(&self, owner_thread: u64, id: u64, disposition: Disposition) {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(state) = guard.as_mut() else {
                return;
            };
            if !state.live_owners.contains(&owner_thread) {
                return;
            }
            state.queues.entry(owner_thread).or_default().push((id, disposition));
            self.pending_count.fetch_add(1, Ordering::Release);
        }

        pub(super) fn take_pending(&self, owner_thread: u64) -> Vec<(u64, Disposition)> {
            if !self.has_pending() {
                return Vec::new();
            }
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(state) = guard.as_mut() else {
                return Vec::new();
            };
            let batch = state.queues.remove(&owner_thread).unwrap_or_default();
            if !batch.is_empty() {
                self.pending_count.fetch_sub(batch.len(), Ordering::AcqRel);
            }
            batch
        }

        pub(super) fn unregister_owner_thread(&self, owner_thread: u64) -> Vec<(u64, Disposition)> {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(state) = guard.as_mut() else {
                return Vec::new();
            };
            state.live_owners.remove(&owner_thread);
            let batch = state.queues.remove(&owner_thread).unwrap_or_default();
            if !batch.is_empty() {
                self.pending_count.fetch_sub(batch.len(), Ordering::AcqRel);
            }
            batch
        }

        #[cfg(test)]
        pub(super) fn pending_count(&self) -> usize {
            self.pending_count.load(Ordering::Acquire)
        }
    }

    pub(super) struct OwnerTable<T> {
        domain: &'static PendingDisposals,
        thread_key: u64,
        items: FxHashMap<u64, T>,
        destroy: fn(T),
    }

    impl<T> OwnerTable<T> {
        pub(super) fn new(domain: &'static PendingDisposals, destroy: fn(T)) -> Self {
            Self {
                domain,
                thread_key: domain.register_owner_thread(),
                items: FxHashMap::default(),
                destroy,
            }
        }

        #[inline]
        pub(super) fn thread_key(&self) -> u64 {
            self.thread_key
        }

        pub(super) fn insert(&mut self, id: u64, item: T) {
            self.items.insert(id, item);
        }

        pub(super) fn remove(&mut self, id: u64) -> Option<T> {
            self.items.remove(&id)
        }

        pub(super) fn take_batch(
            &mut self,
            pending: Vec<(u64, Disposition)>,
        ) -> Vec<(T, Disposition)> {
            let mut out = Vec::with_capacity(pending.len());
            for (id, disp) in pending {
                if let Some(item) = self.items.remove(&id) {
                    out.push((item, disp));
                }
            }
            out
        }
    }

    impl<T> Drop for OwnerTable<T> {
        fn drop(&mut self) {
            let pending = self.domain.unregister_owner_thread(self.thread_key);
            let destroy = self.destroy;
            for (id, disp) in pending {
                if let Some(item) = self.items.remove(&id) {
                    match disp {
                        Disposition::Destroy => destroy(item),
                        Disposition::DropOnly => drop(item),
                    }
                }
            }
            self.items.clear();
        }
    }

    pub(super) fn drain_current_thread<T: 'static>(
        domain: &'static PendingDisposals,
        owner: &'static LocalKey<RefCell<Option<OwnerTable<T>>>>,
        destroy: fn(T),
    ) {
        if !domain.has_pending() {
            return;
        }
        let Ok(Some(thread_key)) =
            owner.try_with(|cell| cell.borrow().as_ref().map(OwnerTable::thread_key))
        else {
            return;
        };
        let pending = domain.take_pending(thread_key);
        if pending.is_empty() {
            return;
        }
        let batch = owner
            .try_with(|cell| {
                cell.borrow_mut()
                    .as_mut()
                    .map(|table| table.take_batch(pending))
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        for (item, disp) in batch {
            match disp {
                Disposition::Destroy => destroy(item),
                Disposition::DropOnly => drop(item),
            }
        }
    }

    pub(super) fn insert<T: 'static>(
        domain: &'static PendingDisposals,
        owner: &'static LocalKey<RefCell<Option<OwnerTable<T>>>>,
        destroy: fn(T),
        item: T,
    ) -> (u64, u64) {
        drain_current_thread(domain, owner, destroy);
        let existing_key =
            owner.with(|cell| cell.borrow().as_ref().map(OwnerTable::thread_key));
        let owner_thread = if let Some(key) = existing_key {
            key
        } else {
            let table = OwnerTable::new(domain, destroy);
            let key = table.thread_key();
            owner.with(|cell| *cell.borrow_mut() = Some(table));
            key
        };
        let id = domain.alloc_id();
        owner.with(|cell| {
            if let Some(table) = cell.borrow_mut().as_mut() {
                table.insert(id, item);
            }
        });
        (owner_thread, id)
    }

    pub(super) fn dispose<T: 'static>(
        domain: &'static PendingDisposals,
        owner: &'static LocalKey<RefCell<Option<OwnerTable<T>>>>,
        destroy: fn(T),
        owner_thread: u64,
        id: u64,
        disposition: Disposition,
    ) {
        let on_owner_thread = owner
            .try_with(|cell| {
                cell.borrow()
                    .as_ref()
                    .is_some_and(|table| table.thread_key() == owner_thread)
            })
            .unwrap_or(false);
        if on_owner_thread {
            drain_current_thread(domain, owner, destroy);
            let item = owner
                .try_with(|cell| cell.borrow_mut().as_mut().and_then(|table| table.remove(id)))
                .ok()
                .flatten();
            if let Some(item) = item {
                match disposition {
                    Disposition::Destroy => destroy(item),
                    Disposition::DropOnly => drop(item),
                }
            }
        } else {
            domain.enqueue(owner_thread, id, disposition);
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod wasm_store {
    use std::cell::RefCell;

    use super::pinned::{self, Disposition, OwnerTable, PendingDisposals};

    static PENDING: PendingDisposals = PendingDisposals::new();

    thread_local! {
        static OWNER: RefCell<Option<OwnerTable<wgpu::Texture>>> = const { RefCell::new(None) };
    }

    pub(super) fn insert(texture: wgpu::Texture) -> (u64, u64) {
        pinned::insert(&PENDING, &OWNER, rune_staging::retire_texture, texture)
    }

    pub(super) fn dispose(owner_thread: u64, id: u64, disposition: Disposition) {
        pinned::dispose(
            &PENDING,
            &OWNER,
            rune_staging::retire_texture,
            owner_thread,
            id,
            disposition,
        );
    }

    pub(super) fn drain_current_thread() {
        pinned::drain_current_thread(&PENDING, &OWNER, rune_staging::retire_texture);
    }
}

/// Drains any cross-thread deferred [`ManagedHeadTexture`] disposals targeting the current render
/// thread on `wasm32` (fast-path single atomic load when empty).
#[cfg(target_arch = "wasm32")]
pub(crate) fn drain_deferred_wasm_releases() {
    wasm_store::drain_current_thread();
}

/// Thread-safe handle to a `wasm32` `wgpu::Texture` stored in its owning thread's `wasm_store`.
#[cfg(target_arch = "wasm32")]
struct WasmHeadTexture {
    owner_thread: u64,
    id: u64,
    live: AtomicBool,
}

#[cfg(target_arch = "wasm32")]
impl WasmHeadTexture {
    fn new(texture: wgpu::Texture) -> Self {
        let (owner_thread, id) = wasm_store::insert(texture);
        Self {
            owner_thread,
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
            wasm_store::dispose(self.owner_thread, self.id, pinned::Disposition::Destroy);
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for WasmHeadTexture {
    fn drop(&mut self) {
        if self.live.swap(false, Ordering::AcqRel) {
            wasm_store::dispose(self.owner_thread, self.id, pinned::Disposition::DropOnly);
        }
    }
}

/// Concrete [`GpuHeadControl`] owning a budgeted standalone head `wgpu::Texture` so the
/// process-wide residency coordinator can transition it between `NonVolatile`, `Volatile` (Metal
/// `MTLPurgeableState.volatile`), and `Empty`/released across windows and devices.
///
/// On `wasm32` (both single-threaded and `+atomics`), WebGPU/WebGL2 `wgpu::Texture` handles are
/// `!Send + !Sync` and bound to the thread that owns the device. Storing the texture in a
/// thread-local table keyed by `(owner_thread, id)` with an off-thread disposal queue keeps
/// `ManagedHeadTexture` safely `Send + Sync` without `unsafe`, and ensures every texture
/// destruction or drop runs strictly on its owning thread.
pub(crate) struct ManagedHeadTexture {
    #[cfg(not(target_arch = "wasm32"))]
    texture: Mutex<Option<wgpu::Texture>>,
    #[cfg(target_arch = "wasm32")]
    texture: WasmHeadTexture,
    slot: Option<Weak<GpuResidentSlot>>,
    device_key: u64,
    supports_purgeable: bool,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    assert_send_sync::<ManagedHeadTexture>();
    assert_send_sync::<PinnedBudgetAtlases>();
};

impl ManagedHeadTexture {
    pub(crate) fn new(
        texture: wgpu::Texture,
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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::marker::PhantomData;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread::ThreadId;

    use super::{GpuHeadControl, ManagedHeadTexture, PinnedBudgetAtlases, pinned};

    /// `!Send + !Sync` mock GPU texture verifying every destroy and drop executes strictly on its
    /// owning thread.
    struct NonSendTex {
        _not_send: PhantomData<Rc<()>>,
        owner_tid: ThreadId,
        destroyed: Arc<AtomicUsize>,
        dropped: Arc<AtomicUsize>,
    }

    impl NonSendTex {
        fn new(
            owner_tid: ThreadId,
            destroyed: Arc<AtomicUsize>,
            dropped: Arc<AtomicUsize>,
        ) -> Self {
            Self {
                _not_send: PhantomData,
                owner_tid,
                destroyed,
                dropped,
            }
        }
    }

    impl Drop for NonSendTex {
        fn drop(&mut self) {
            assert_eq!(
                std::thread::current().id(),
                self.owner_tid,
                "NonSendTex must only drop on its owning thread"
            );
            self.dropped.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn destroy_non_send_tex(tex: NonSendTex) {
        assert_eq!(
            std::thread::current().id(),
            tex.owner_tid,
            "NonSendTex must only destroy on its owning thread"
        );
        tex.destroyed.fetch_add(1, Ordering::AcqRel);
        drop(tex);
    }

    struct PinnedTestControl {
        owner_thread: u64,
        id: u64,
        live: AtomicBool,
        supports_purgeable: bool,
        dispose: fn(u64, u64, pinned::Disposition),
    }

    impl PinnedTestControl {
        fn new(
            owner_thread: u64,
            id: u64,
            supports_purgeable: bool,
            dispose: fn(u64, u64, pinned::Disposition),
        ) -> Self {
            Self {
                owner_thread,
                id,
                live: AtomicBool::new(true),
                supports_purgeable,
                dispose,
            }
        }
    }

    impl GpuHeadControl for PinnedTestControl {
        fn set_volatile(&self) -> bool {
            false
        }

        fn make_non_volatile(&self) -> bool {
            if !self.live.load(Ordering::Acquire) {
                return false;
            }
            !self.supports_purgeable
        }

        fn purge_empty_for_test(&self) -> bool {
            false
        }

        fn release(&self) {
            if self.live.swap(false, Ordering::AcqRel) {
                (self.dispose)(self.owner_thread, self.id, pinned::Disposition::Destroy);
            }
        }
    }

    impl Drop for PinnedTestControl {
        fn drop(&mut self) {
            if self.live.swap(false, Ordering::AcqRel) {
                (self.dispose)(self.owner_thread, self.id, pinned::Disposition::DropOnly);
            }
        }
    }

    #[test]
    fn managed_head_texture_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync + 'static>() {}
        assert_send_sync::<ManagedHeadTexture>();
        assert_send_sync::<PinnedBudgetAtlases>();
        assert_send_sync::<PinnedTestControl>();
    }

    #[test]
    fn pinned_same_thread_release_and_drop_only() {
        static PENDING: pinned::PendingDisposals = pinned::PendingDisposals::new();
        thread_local! {
            static OWNER: RefCell<Option<pinned::OwnerTable<NonSendTex>>> = const { RefCell::new(None) };
        }
        fn dispose_entry(owner_thread: u64, id: u64, disp: pinned::Disposition) {
            pinned::dispose(&PENDING, &OWNER, destroy_non_send_tex, owner_thread, id, disp);
        }

        let tid = std::thread::current().id();
        let destroyed = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));

        // 1. Explicit `release()` destroys and drops once on the owning thread.
        let (ot1, id1) = pinned::insert(
            &PENDING,
            &OWNER,
            destroy_non_send_tex,
            NonSendTex::new(tid, Arc::clone(&destroyed), Arc::clone(&dropped)),
        );
        let h1: Arc<dyn GpuHeadControl> =
            Arc::new(PinnedTestControl::new(ot1, id1, false, dispose_entry));
        assert!(!h1.set_volatile());
        assert!(!h1.purge_empty_for_test());
        assert!(h1.make_non_volatile());

        h1.release();
        assert_eq!(destroyed.load(Ordering::Acquire), 1);
        assert_eq!(dropped.load(Ordering::Acquire), 1);
        assert!(!h1.make_non_volatile());

        // Second release and final Drop are idempotent.
        h1.release();
        drop(h1);
        assert_eq!(destroyed.load(Ordering::Acquire), 1);
        assert_eq!(dropped.load(Ordering::Acquire), 1);

        // 2. Dropping without `release()` drops the handle without destroying the texture.
        let (ot2, id2) = pinned::insert(
            &PENDING,
            &OWNER,
            destroy_non_send_tex,
            NonSendTex::new(tid, Arc::clone(&destroyed), Arc::clone(&dropped)),
        );
        let h2: Arc<dyn GpuHeadControl> =
            Arc::new(PinnedTestControl::new(ot2, id2, true, dispose_entry));
        assert!(!h2.make_non_volatile());
        drop(h2);
        assert_eq!(destroyed.load(Ordering::Acquire), 1);
        assert_eq!(dropped.load(Ordering::Acquire), 2);
        assert_eq!(PENDING.pending_count(), 0);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn pinned_off_thread_release_defers_destroy_to_owner_thread() {
        static PENDING: pinned::PendingDisposals = pinned::PendingDisposals::new();
        thread_local! {
            static OWNER: RefCell<Option<pinned::OwnerTable<NonSendTex>>> = const { RefCell::new(None) };
        }
        fn dispose_entry(owner_thread: u64, id: u64, disp: pinned::Disposition) {
            pinned::dispose(&PENDING, &OWNER, destroy_non_send_tex, owner_thread, id, disp);
        }

        let tid = std::thread::current().id();
        let destroyed = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        let (ot, id) = pinned::insert(
            &PENDING,
            &OWNER,
            destroy_non_send_tex,
            NonSendTex::new(tid, Arc::clone(&destroyed), Arc::clone(&dropped)),
        );
        let ctrl: Arc<dyn GpuHeadControl> =
            Arc::new(PinnedTestControl::new(ot, id, false, dispose_entry));

        let worker = std::thread::spawn(move || {
            assert!(ctrl.make_non_volatile());
            ctrl.release();
            assert!(!ctrl.make_non_volatile());
            drop(ctrl);
        });
        worker.join().unwrap();

        // Off-thread release never touched the `!Send` payload; it queued it for the owner thread.
        assert_eq!(destroyed.load(Ordering::Acquire), 0);
        assert_eq!(dropped.load(Ordering::Acquire), 0);
        assert_eq!(PENDING.pending_count(), 1);

        pinned::drain_current_thread(&PENDING, &OWNER, destroy_non_send_tex);
        assert_eq!(destroyed.load(Ordering::Acquire), 1);
        assert_eq!(dropped.load(Ordering::Acquire), 1);
        assert_eq!(PENDING.pending_count(), 0);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn pinned_off_thread_drop_without_release_drops_without_destroy() {
        static PENDING: pinned::PendingDisposals = pinned::PendingDisposals::new();
        thread_local! {
            static OWNER: RefCell<Option<pinned::OwnerTable<NonSendTex>>> = const { RefCell::new(None) };
        }
        fn dispose_entry(owner_thread: u64, id: u64, disp: pinned::Disposition) {
            pinned::dispose(&PENDING, &OWNER, destroy_non_send_tex, owner_thread, id, disp);
        }

        let tid = std::thread::current().id();
        let destroyed = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        let (ot, id) = pinned::insert(
            &PENDING,
            &OWNER,
            destroy_non_send_tex,
            NonSendTex::new(tid, Arc::clone(&destroyed), Arc::clone(&dropped)),
        );
        let ctrl: Arc<dyn GpuHeadControl> =
            Arc::new(PinnedTestControl::new(ot, id, false, dispose_entry));

        std::thread::spawn(move || {
            drop(ctrl);
        })
        .join()
        .unwrap();

        assert_eq!(destroyed.load(Ordering::Acquire), 0);
        assert_eq!(dropped.load(Ordering::Acquire), 0);
        assert_eq!(PENDING.pending_count(), 1);

        pinned::drain_current_thread(&PENDING, &OWNER, destroy_non_send_tex);
        assert_eq!(destroyed.load(Ordering::Acquire), 0);
        assert_eq!(dropped.load(Ordering::Acquire), 1);
        assert_eq!(PENDING.pending_count(), 0);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn pinned_owner_thread_exit_reclaims_and_ignores_late_off_thread_release() {
        static PENDING: pinned::PendingDisposals = pinned::PendingDisposals::new();
        thread_local! {
            static OWNER: RefCell<Option<pinned::OwnerTable<NonSendTex>>> = const { RefCell::new(None) };
        }
        fn dispose_entry(owner_thread: u64, id: u64, disp: pinned::Disposition) {
            pinned::dispose(&PENDING, &OWNER, destroy_non_send_tex, owner_thread, id, disp);
        }

        let d1_destroyed = Arc::new(AtomicUsize::new(0));
        let d1_dropped = Arc::new(AtomicUsize::new(0));
        let d2_destroyed = Arc::new(AtomicUsize::new(0));
        let d2_dropped = Arc::new(AtomicUsize::new(0));

        let (tx_handles, rx_handles) = std::sync::mpsc::channel();
        let (tx_exit, rx_exit) = std::sync::mpsc::channel();

        let owner_handle = std::thread::spawn({
            let d1_destroyed = Arc::clone(&d1_destroyed);
            let d1_dropped = Arc::clone(&d1_dropped);
            let d2_destroyed = Arc::clone(&d2_destroyed);
            let d2_dropped = Arc::clone(&d2_dropped);
            move || {
                let tid = std::thread::current().id();
                let (ot1, id1) = pinned::insert(
                    &PENDING,
                    &OWNER,
                    destroy_non_send_tex,
                    NonSendTex::new(tid, d1_destroyed, d1_dropped),
                );
                let (ot2, id2) = pinned::insert(
                    &PENDING,
                    &OWNER,
                    destroy_non_send_tex,
                    NonSendTex::new(tid, d2_destroyed, d2_dropped),
                );
                let h1: Arc<dyn GpuHeadControl> =
                    Arc::new(PinnedTestControl::new(ot1, id1, false, dispose_entry));
                let h2: Arc<dyn GpuHeadControl> =
                    Arc::new(PinnedTestControl::new(ot2, id2, false, dispose_entry));
                tx_handles.send((h1, h2)).unwrap();
                rx_exit.recv().unwrap();
            }
        });

        let (h1, h2) = rx_handles.recv().unwrap();
        h1.release();
        drop(h1);
        assert_eq!(PENDING.pending_count(), 1);
        assert_eq!(d1_destroyed.load(Ordering::Acquire), 0);
        assert_eq!(d1_dropped.load(Ordering::Acquire), 0);

        tx_exit.send(()).unwrap();
        owner_handle.join().unwrap();

        assert_eq!(d1_destroyed.load(Ordering::Acquire), 1);
        assert_eq!(d1_dropped.load(Ordering::Acquire), 1);
        assert_eq!(d2_destroyed.load(Ordering::Acquire), 0);
        assert_eq!(d2_dropped.load(Ordering::Acquire), 1);
        assert_eq!(PENDING.pending_count(), 0);

        // Late off-thread release/drop after owner exit must neither panic nor leak pending entries.
        h2.release();
        drop(h2);
        assert_eq!(d2_destroyed.load(Ordering::Acquire), 0);
        assert_eq!(d2_dropped.load(Ordering::Acquire), 1);
        assert_eq!(PENDING.pending_count(), 0);
    }
}
