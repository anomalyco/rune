//! Lightweight GPU upload, residency budgeting, and shared tail-shelf stubs compiled when
//! `runtime` is off.

pub(crate) mod gpu_upload {
    use std::any::Any;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Weak};

    use super::residency::GpuHeadControl;
    use super::shelf::TailPageMeta;
    use crate::{BlockFormat, ColorGamut, ImageId};

    pub const STANDALONE_IMAGE_THRESHOLD: u32 = 512;

    pub type GpuImageHandle = Arc<dyn Any + Send + Sync>;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct BlockUploadInfo {
        pub format: BlockFormat,
        pub srgb: bool,
        pub premultiplied: bool,
        pub base_size: [u32; 2],
        pub mip_count: u32,
        pub total_block_bytes: usize,
        pub max_alloc: u64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct StandalonePageMeta {
        pub source_id: u64,
        pub base_size: [u32; 2],
        pub mip_level: u32,
        pub mip_count: u32,
        pub gamut: ColorGamut,
        pub generation: u64,
        pub gpu_alloc_id: u64,
        pub level_bytes: usize,
    }

    #[derive(Clone)]
    pub struct PublishedTail {
        pub device_key: u64,
        pub generation: u64,
        pub level: usize,
        pub page_id: u64,
        pub page_size: [u32; 2],
        pub rect: [u32; 4],
        pub meta: TailPageMeta,
        pub gamut: ColorGamut,
        pub page_texture: GpuImageHandle,
        pub lease: Arc<dyn Any + Send + Sync>,
        pub alive: Weak<AtomicBool>,
    }

    impl PublishedTail {
        #[inline]
        pub fn is_live(&self) -> bool {
            self.alive
                .upgrade()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
        }
    }

    pub struct GpuResidentSlot {
        _private: (),
    }

    impl GpuResidentSlot {
        #[inline]
        pub fn evict_device(&self, _device_key: u64) {}
        #[doc(hidden)]
        #[inline]
        pub fn pin_for_device(&self, _device_key: u64) {}
        #[doc(hidden)]
        #[inline]
        pub fn unpin_for_device(&self, _device_key: u64) {}
        #[doc(hidden)]
        #[inline]
        pub fn has_any_pin(&self) -> bool {
            false
        }
        #[doc(hidden)]
        #[inline]
        pub fn is_pinned_for_device(&self, _device_key: u64) -> bool {
            false
        }
        #[doc(hidden)]
        #[inline]
        pub fn evict_device_if_unpinned(&self, _device_key: u64) -> bool {
            true
        }
    }

    pub trait GpuImageUploader: Send + Sync + 'static {
        fn device_key(&self) -> u64;
        fn max_texture_dim(&self) -> u32;
        fn is_live(&self) -> bool;
        fn enqueue(&self, payload: GpuUploadPayload) -> bool;
        fn publish_tail_sync(&self, _payload: &GpuUploadPayload) -> bool {
            false
        }
        #[doc(hidden)]
        fn on_slots_unpinned(&self, _slots: &[Arc<GpuResidentSlot>]) {}
    }

    pub struct GpuUploadPayload {
        pub id: ImageId,
        pub source_id: u64,
        pub generation: u64,
        pub gamut: ColorGamut,
        pub target_tail_level: Option<usize>,
        _private: (),
    }

    impl GpuUploadPayload {
        #[inline]
        pub fn is_alive(&self) -> bool {
            false
        }

        #[inline]
        pub fn size(&self) -> [u32; 2] {
            [0, 0]
        }

        #[inline]
        pub fn mip_count(&self) -> usize {
            0
        }

        #[inline]
        pub fn is_blocks(&self) -> bool {
            false
        }

        #[inline]
        pub fn block_info(&self) -> Option<BlockUploadInfo> {
            None
        }

        #[inline]
        pub fn block_level(&self, _level: usize) -> Option<(u32, u32, &[u8])> {
            None
        }

        #[inline]
        pub fn decode_block_level_rgba(&self, _level: usize) -> Option<(u32, u32, Vec<u8>)> {
            None
        }

        #[inline]
        pub fn rgba_mip(&self, _level: usize) -> Option<(u32, u32, &[u8])> {
            None
        }

        #[inline]
        pub fn has_live_tail(&self, _device_key: u64) -> bool {
            false
        }

        #[inline]
        pub fn has_live_tail_level(&self, _device_key: u64, _level: usize) -> bool {
            false
        }

        #[inline]
        pub fn notify_tail_published(&self) {}

        #[inline]
        pub fn publish_tail(&self, _tail: PublishedTail) -> bool {
            false
        }

        #[inline]
        pub fn release_gpu_only_cpu(&self) {}

        #[inline]
        pub fn publish(
            &self,
            _device_key: u64,
            _alive: Weak<AtomicBool>,
            _handle: GpuImageHandle,
        ) -> Option<Weak<GpuResidentSlot>> {
            None
        }

        #[inline]
        pub fn publish_with_budget(
            &self,
            _device_key: u64,
            _alive: Weak<AtomicBool>,
            _handle: GpuImageHandle,
            _budget_head: Option<(u64, Arc<dyn GpuHeadControl>, bool)>,
        ) -> Option<Weak<GpuResidentSlot>> {
            None
        }

        #[inline]
        pub fn slot_weak(&self) -> Weak<GpuResidentSlot> {
            Weak::new()
        }

        #[inline]
        pub fn register_budget_head(
            &self,
            _device_key: u64,
            _bytes: u64,
            _control: Arc<dyn GpuHeadControl>,
            _supports_purgeable: bool,
        ) {
        }

        #[inline]
        pub fn cancel(&self, _device_key: u64) {}
    }

    #[inline]
    pub fn register_gpu_uploader_no_flush(_uploader: Weak<dyn GpuImageUploader>) -> bool {
        false
    }

    #[inline]
    pub fn register_gpu_uploader(_uploader: Weak<dyn GpuImageUploader>) {}

    #[inline]
    pub fn unregister_gpu_uploader(_device_key: u64) {}

    #[inline]
    pub fn flush_pending_pre_device_tails() {}
}

pub(crate) mod residency {
    use std::sync::Arc;

    use super::super::mips::mip_dimensions;
    use crate::BlockFormat;

    pub const BUDGET_HEAD_THRESHOLD: u32 = 64;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct GpuBudget {
        pub resident: u64,
        pub volatile: u64,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct GpuStats {
        pub resident_bytes: u64,
        pub volatile_bytes: u64,
        pub tail_bytes: u64,
        pub textures: usize,
        pub unmanaged_bytes: u64,
    }

    #[doc(hidden)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum HeadState {
        Resident,
        Volatile,
    }

    #[doc(hidden)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum HeadLookup {
        Resident(u64),
        Purged,
        Missing,
    }

    #[doc(hidden)]
    pub trait GpuHeadControl: Send + Sync + 'static {
        fn set_volatile(&self) -> bool;
        fn make_non_volatile(&self) -> bool;
        fn purge_empty_for_test(&self) -> bool {
            false
        }
        fn release(&self);
    }

    #[doc(hidden)]
    pub struct HeadRegistration {
        pub scope: u64,
        pub source_id: u64,
        pub generation: u64,
        pub bytes: u64,
        pub atlas_id: Option<u64>,
        pub control: Option<Arc<dyn GpuHeadControl>>,
        pub supports_purgeable: bool,
        _private: (),
    }

    const DEVICE_SCOPE_BIT: u64 = 1u64 << 63;

    #[doc(hidden)]
    #[inline]
    pub const fn device_scope(device_key: u64) -> u64 {
        DEVICE_SCOPE_BIT | device_key
    }

    #[doc(hidden)]
    #[inline]
    pub const fn is_budget_head_level(w: u32, h: u32) -> bool {
        w > BUDGET_HEAD_THRESHOLD || h > BUDGET_HEAD_THRESHOLD
    }

    #[doc(hidden)]
    #[inline]
    pub const fn is_budget_tail_level(w: u32, h: u32) -> bool {
        !is_budget_head_level(w, h)
    }

    #[doc(hidden)]
    pub fn head_mip_count(base_size: [u32; 2], mip_count: usize) -> usize {
        let mut count = 0usize;
        while count < mip_count {
            let (mw, mh) = mip_dimensions(base_size[0], base_size[1], count);
            if !is_budget_head_level(mw, mh) {
                break;
            }
            count += 1;
        }
        count
    }

    #[doc(hidden)]
    pub fn first_tail_level(base_size: [u32; 2], mip_count: usize) -> Option<(usize, u32, u32)> {
        let head = head_mip_count(base_size, mip_count);
        if head < mip_count {
            let (mw, mh) = mip_dimensions(base_size[0], base_size[1], head);
            if mw > 0 && mh > 0 {
                return Some((head, mw, mh));
            }
        }
        None
    }

    #[doc(hidden)]
    pub fn rgba_head_bytes(base_size: [u32; 2], mip_count: usize) -> u64 {
        let head = head_mip_count(base_size, mip_count);
        let mut total = 0u64;
        for lv in 0..head {
            let (mw, mh) = mip_dimensions(base_size[0], base_size[1], lv);
            total = total.saturating_add(
                u64::from(mw)
                    .saturating_mul(u64::from(mh))
                    .saturating_mul(4),
            );
        }
        total
    }

    #[doc(hidden)]
    pub fn block_head_bytes(format: BlockFormat, base_size: [u32; 2], mip_count: usize) -> u64 {
        let head = head_mip_count(base_size, mip_count);
        let mut total = 0u64;
        for lv in 0..head {
            let (mw, mh) = mip_dimensions(base_size[0], base_size[1], lv);
            if let Some(bytes) = format.level_byte_len(mw, mh) {
                total = total.saturating_add(bytes as u64);
            }
        }
        total
    }

    #[doc(hidden)]
    #[inline]
    pub fn gpu_budget_active() -> bool {
        false
    }

    #[doc(hidden)]
    #[inline]
    pub fn pin_atlas_for_submit(_atlas_id: u64) {}

    #[doc(hidden)]
    #[inline]
    pub fn unpin_atlas_after_submit(_atlas_id: u64) {}

    #[doc(hidden)]
    #[inline]
    pub fn evict_device(_device_key: u64) {}

    #[doc(hidden)]
    #[inline]
    pub fn register_device_tail_page(_device_key: u64, _page_id: u64, _bytes: u64) {}

    #[doc(hidden)]
    #[inline]
    pub fn unregister_device_tail_page(_device_key: u64, _page_id: u64) {}

    #[doc(hidden)]
    #[inline]
    pub fn evict_device_tails(_device_key: u64) {}
}

pub(crate) mod shelf {
    use std::sync::Weak;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::gpu_upload::GpuImageHandle;
    use crate::BlockFormat;

    #[doc(hidden)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum TailPageMeta {
        Rgba8,
        Block {
            format: BlockFormat,
            srgb: bool,
            premultiplied: bool,
        },
    }

    #[doc(hidden)]
    pub fn tail_page_dimensions(meta: TailPageMeta) -> (u32, u32) {
        match meta {
            TailPageMeta::Rgba8 => (256, 256),
            TailPageMeta::Block { format, .. } => {
                let (bw, bh) = format.block_dimensions();
                (((512 / bw) * bw).max(bw), ((512 / bh) * bh).max(bh))
            }
        }
    }

    #[doc(hidden)]
    pub fn tail_page_logical_bytes(meta: TailPageMeta) -> u64 {
        let (w, h) = tail_page_dimensions(meta);
        match meta {
            TailPageMeta::Rgba8 => u64::from(w).saturating_mul(u64::from(h)).saturating_mul(4),
            TailPageMeta::Block { format, .. } => format.level_byte_len(w, h).unwrap_or(0) as u64,
        }
    }

    #[doc(hidden)]
    #[derive(Clone)]
    pub struct SharedTailPageRef {
        pub device_key: u64,
        pub tail_page_id: u64,
        pub texture: GpuImageHandle,
        pub alive: Weak<AtomicBool>,
    }

    impl SharedTailPageRef {
        #[inline]
        pub fn is_live(&self) -> bool {
            self.alive
                .upgrade()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
        }
    }

    #[doc(hidden)]
    #[derive(Default)]
    pub struct TailShelfAllocator {
        _private: (),
    }

    impl TailShelfAllocator {
        #[inline]
        pub fn new() -> Self {
            Self { _private: () }
        }

        #[inline]
        pub fn allocate(
            &mut self,
            _meta: TailPageMeta,
            _w: u32,
            _h: u32,
            _page_w: u32,
            _page_h: u32,
        ) -> Option<(u32, u32)> {
            None
        }

        #[inline]
        pub fn free(&mut self, _meta: TailPageMeta, _x: u32, _y: u32, _w: u32, _page_w: u32) {}
    }
}
