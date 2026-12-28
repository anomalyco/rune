//! Regression tests for standalone page bounds, deduplicated mip-chain byte accounting, and
//! non-standalone grace/cutoff separation (#8198).

use std::sync::Arc;

use super::super::{
    Backing, IMAGE_ATLAS_MAX_BYTES, IMAGE_ATLAS_MAX_PAGES, IMAGE_ATLAS_MAX_STANDALONE_PAGES,
    ImageAtlas, UNSHOWN_GRACE_FRAMES,
};
use crate::pixels::Pixels;
use crate::{ColorGamut, Decoded, Mip, MipChain};

fn make_decoded_mips(w: u32, h: u32) -> Arc<Decoded> {
    let mip0 = Mip {
        width: w,
        height: h,
        pixels: vec![128u8; (w as usize) * (h as usize) * 4].into_boxed_slice(),
    };
    Arc::new(Decoded {
        mips: MipChain::from_mip0(mip0),
        blocks: None,
        motion: None,
        intrinsic: None,
        gamut: ColorGamut::Srgb,
        opaque: true,
    })
}

fn make_standalone_photos(count: usize, w: u32, h: u32) -> Vec<Pixels> {
    let decoded = make_decoded_mips(w, h);
    (0..count)
        .map(|_| {
            let px = Pixels::new();
            px.store_mips(Arc::clone(&decoded));
            px
        })
        .collect()
}

fn make_rgba(w: u32, h: u32, fill: u8) -> Pixels {
    Pixels::from_rgba(w, h, vec![fill; (w as usize) * (h as usize) * 4])
}

#[test]
fn scrolling_16_standalone_960x540_photos_in_8_item_viewport_causes_zero_replacements() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    assert!(!atlas.gpu_budget_active());

    let photos = make_standalone_photos(16, 960, 540);
    let mut initial = vec![None; photos.len()];

    for start in (0..=8).chain((0..=8).rev()) {
        for i in start..start + 8 {
            let placed = atlas.place(&photos[i], [960.0, 540.0]).expect("place photo");
            assert!(atlas.pages[placed.page].is_standalone_rgba());
            match initial[i] {
                Some(prev) => assert_eq!(placed, prev, "photo {i} replaced/relocated mid-scroll"),
                None => initial[i] = Some(placed),
            }
        }
        atlas.end_frame();
    }

    assert_eq!(atlas.active_standalone_pages(), 16);
    assert_eq!(atlas.active_non_standalone_pages(), 0);
    assert_eq!(atlas.copies, 16, "no standalone photo should be re-uploaded during scroll");
    assert_eq!(atlas.total_bytes(), 16 * crate::mip_chain_bytes(960, 540));
    assert!(atlas.total_bytes() <= IMAGE_ATLAS_MAX_BYTES);
    assert!(photos.iter().all(|px| atlas.has_slot(px, 0)));
}

#[test]
fn forty_standalone_960x540_photos_evict_lru_to_48_mib_byte_cap() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    assert!(!atlas.gpu_budget_active());

    let photos = make_standalone_photos(40, 960, 540);
    let per_photo = crate::mip_chain_bytes(960, 540);
    let expected_kept = IMAGE_ATLAS_MAX_BYTES / per_photo;
    assert_eq!(expected_kept, 18);

    for px in &photos {
        let placed = atlas.place(px, [960.0, 540.0]).expect("place photo");
        assert!(atlas.pages[placed.page].is_standalone_rgba());
        atlas.end_frame();
        assert!(atlas.total_bytes() <= IMAGE_ATLAS_MAX_BYTES);
        assert!(atlas.active_standalone_pages() <= IMAGE_ATLAS_MAX_STANDALONE_PAGES);
    }

    assert_eq!(atlas.active_standalone_pages(), expected_kept);
    assert_eq!(atlas.total_bytes(), expected_kept * per_photo);
    let evicted = photos.len() - expected_kept;
    for (i, px) in photos.iter().enumerate() {
        assert_eq!(
            atlas.has_slot(px, 0),
            i >= evicted,
            "photo {i} residency mismatch (expected kept={})",
            i >= evicted,
        );
    }
}

#[test]
fn downsampled_1024x1024_thumbnails_charge_full_mip_chain_once_per_source() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    assert!(!atlas.gpu_budget_active());

    let photos = make_standalone_photos(10, 1024, 1024);
    let full_chain = crate::mip_chain_bytes(1024, 1024);

    let thumb0 = atlas.place(&photos[0], [128.0, 128.0]).expect("place thumb");
    assert_eq!(thumb0.rect, [0, 0, 128, 128]);
    assert_eq!(atlas.pages[thumb0.page].pixel_bytes(), 128 * 128 * 4);
    assert_eq!(atlas.standalone_source_gpu_bytes(photos[0].id), full_chain);
    assert_eq!(atlas.total_bytes(), full_chain);

    // A second mip level of the same source shares the underlying GPU texture and is charged once.
    let mid0 = atlas.place(&photos[0], [512.0, 512.0]).expect("place mid mip");
    assert_eq!(mid0.rect, [0, 0, 512, 512]);
    assert_ne!(mid0.page, thumb0.page);
    assert_eq!(atlas.active_standalone_pages(), 2);
    assert_eq!(atlas.total_bytes(), full_chain);

    atlas.place(&photos[1], [128.0, 128.0]).expect("place second source");
    assert_eq!(atlas.total_bytes(), 2 * full_chain);
    atlas.end_frame();

    // Advance photos[1] past photos[0]'s unshown level-3 thumbnail, then push total to 10 sources
    // (> 48 MiB). Evicting level 3 must not credit bytes while level 1 stays resident, so
    // photos[1] must also be evicted to bring total_bytes back to <= 48 MiB.
    atlas.place(&photos[1], [128.0, 128.0]).expect("refresh photo 1");
    atlas.end_frame();
    atlas.place(&photos[0], [512.0, 512.0]).expect("keep photo 0 level 1");
    for px in &photos[2..] {
        atlas.place(px, [128.0, 128.0]).expect("place burst source");
    }
    atlas.end_frame();

    assert!(!atlas.has_slot(&photos[0], 3), "oldest unshown sibling mip should evict first");
    assert!(atlas.has_slot(&photos[0], 1), "shown sibling mip must stay resident");
    assert!(!atlas.has_slot(&photos[1], 3), "next oldest source must evict once bytes stay over cap");
    assert_eq!(atlas.total_bytes(), 9 * full_chain);
    assert!(atlas.total_bytes() <= IMAGE_ATLAS_MAX_BYTES);
}

#[test]
fn standalone_pages_at_low_indices_preserve_shelf_page_grace_and_avoid_shelf_overwrite() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    assert!(!atlas.gpu_budget_active());

    let photos = make_standalone_photos(IMAGE_ATLAS_MAX_PAGES + 2, 600, 400);
    for px in &photos {
        atlas.place(px, [600.0, 400.0]).expect("place standalone");
    }
    let shelf_icon = make_rgba(64, 64, 200);
    let shelf_p = atlas.place(&shelf_icon, [64.0, 64.0]).expect("place shelf icon");
    assert!(atlas.pages[shelf_p.page].is_shelf());
    assert!(shelf_p.page >= IMAGE_ATLAS_MAX_PAGES);
    atlas.end_frame();

    for _ in 1..UNSHOWN_GRACE_FRAMES {
        for px in &photos {
            atlas.place(px, [600.0, 400.0]).expect("keep standalone active");
        }
        atlas.end_frame();
    }
    assert!(atlas.has_slot(&shelf_icon, 0), "shelf page past index 11 must keep full grace window");
    for px in &photos {
        atlas.place(px, [600.0, 400.0]).expect("keep standalone active");
    }
    atlas.end_frame();
    assert!(!atlas.has_slot(&shelf_icon, 0), "shelf page should expire after UNSHOWN_GRACE_FRAMES");

    // Idle standalone page 0 must neither be overwritten by shelf allocation reclamation nor
    // evicted solely because non-standalone pages exceed IMAGE_ATLAS_MAX_PAGES.
    let mut reclaim = ImageAtlas::default();
    reclaim.set_backing(Backing::Gpu);
    let standalone = make_standalone_photos(1, 600, 400);
    let sp = reclaim.place(&standalone[0], [600.0, 400.0]).expect("place standalone");
    reclaim.end_frame();

    let non_standalone: Vec<Pixels> = (0..IMAGE_ATLAS_MAX_PAGES)
        .map(|i| make_rgba(1100, 64, i as u8))
        .collect();
    for px in &non_standalone {
        reclaim.place(px, [1100.0, 64.0]).expect("place non-standalone");
    }
    reclaim.end_frame();

    let extra_shelf = make_rgba(64, 64, 99);
    let ep = reclaim.place(&extra_shelf, [64.0, 64.0]).expect("place extra shelf");
    assert_ne!(ep.page, sp.page, "shelf allocation must not overwrite idle standalone page");
    assert!(reclaim.has_slot(&standalone[0], 0));
    assert!(reclaim.pages[sp.page].is_standalone_rgba());
    reclaim.end_frame();

    assert!(reclaim.has_slot(&standalone[0], 0), "non-standalone page pressure must skip standalone");
    assert_eq!(reclaim.active_non_standalone_pages(), IMAGE_ATLAS_MAX_PAGES);
}

#[test]
fn replaced_higher_generation_standalone_sibling_charges_newer_mip_chain() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    assert!(!atlas.gpu_budget_active());

    let photo = Pixels::new();
    photo.store_mips(make_decoded_mips(1024, 1024));
    let small_chain = crate::mip_chain_bytes(1024, 1024);
    let old_thumb = atlas.place(&photo, [128.0, 128.0]).expect("place 1024x1024 thumb");
    assert_eq!(old_thumb.rect, [0, 0, 128, 128]);
    assert_eq!(atlas.standalone_source_gpu_bytes(photo.id), small_chain);
    atlas.end_frame();

    // Replace the source with 2048x2048 and place mip 0 while the older 1024x1024 level-3 sibling
    // remains first in `head_slots_by_source` during its grace window.
    photo.store_mips(make_decoded_mips(2048, 2048));
    let large_chain = crate::mip_chain_bytes(2048, 2048);
    let new_base = atlas.place(&photo, [2048.0, 2048.0]).expect("place 2048x2048 base");
    assert_eq!(new_base.rect, [0, 0, 2048, 2048]);
    assert_ne!(new_base.page, old_thumb.page);
    let old_gen = atlas.pages[old_thumb.page].standalone_meta().expect("old meta").generation;
    let new_gen = atlas.pages[new_base.page].standalone_meta().expect("new meta").generation;
    assert!(new_gen > old_gen);
    assert_eq!(atlas.active_standalone_pages(), 2);
    assert_eq!(atlas.standalone_source_gpu_bytes(photo.id), large_chain);
    assert_eq!(atlas.total_bytes(), large_chain);

    atlas.end_frame();
    assert!(atlas.has_slot(&photo, 3), "older 1024x1024 sibling stays retained within grace");
    assert!(atlas.has_slot(&photo, 0));
    assert_eq!(atlas.standalone_source_gpu_bytes(photo.id), large_chain);
    assert_eq!(atlas.total_bytes(), large_chain);
}

#[test]
fn expired_standalone_page_clears_before_bounds_so_128_valid_photos_survive() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    assert!(!atlas.gpu_budget_active());

    let (w, h) = (520u32, 8u32);
    let per_photo = crate::mip_chain_bytes(w, h);
    let photos = make_standalone_photos(IMAGE_ATLAS_MAX_STANDALONE_PAGES + 1, w, h);
    assert!(photos.len() * per_photo <= IMAGE_ATLAS_MAX_BYTES);

    let expired = atlas.place(&photos[0], [w as f32, h as f32]).expect("place expiring photo");
    assert!(atlas.pages[expired.page].is_standalone_rgba());
    atlas.end_frame();

    for px in &photos[1..IMAGE_ATLAS_MAX_STANDALONE_PAGES] {
        let placed = atlas.place(px, [w as f32, h as f32]).expect("place valid photo");
        assert!(atlas.pages[placed.page].is_standalone_rgba());
    }
    atlas.end_frame();

    // Advance until photos[0] expires on the next end_frame while photos[1..128] stay unshown and
    // within grace (evictable if enforce_bounds still counted the newly empty expired page).
    for _ in 2..UNSHOWN_GRACE_FRAMES {
        atlas.end_frame();
    }
    assert!(atlas.has_slot(&photos[0], 0));
    assert_eq!(atlas.active_standalone_pages(), IMAGE_ATLAS_MAX_STANDALONE_PAGES);

    let newest = atlas
        .place(&photos[IMAGE_ATLAS_MAX_STANDALONE_PAGES], [w as f32, h as f32])
        .expect("place 129th photo");
    assert!(atlas.pages[newest.page].is_standalone_rgba());
    assert_eq!(atlas.active_standalone_pages(), IMAGE_ATLAS_MAX_STANDALONE_PAGES + 1);
    assert!(atlas.total_bytes() <= IMAGE_ATLAS_MAX_BYTES);

    atlas.end_frame();

    assert!(!atlas.has_slot(&photos[0], 0), "expired photo past grace must be dropped");
    assert!(!atlas.pages[expired.page].is_active(), "expired page must be emptied");
    assert_eq!(atlas.active_standalone_pages(), IMAGE_ATLAS_MAX_STANDALONE_PAGES);
    assert_eq!(atlas.total_bytes(), IMAGE_ATLAS_MAX_STANDALONE_PAGES * per_photo);
    for (i, px) in photos.iter().enumerate().skip(1) {
        assert!(atlas.has_slot(px, 0), "valid standalone photo {i} was unnecessarily evicted");
    }
}
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod gpu_pin_tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, Weak};

    use super::super::{Backing, ImageAtlas};
    use crate::gpu_upload::{
        GpuImageUploader, GpuResidentSlot, GpuUploadPayload, register_gpu_uploader_no_flush,
        unregister_gpu_uploader,
    };
    use crate::{ImageCache, ImageFilter, ImageId};

    struct RecordingUploader {
        device_key: u64,
        alive: Arc<AtomicBool>,
        enqueued: Mutex<Vec<GpuUploadPayload>>,
        unpinned_ptrs: Mutex<Vec<usize>>,
        sync_publish: Mutex<Option<Arc<u8>>>,
    }

    impl RecordingUploader {
        fn new(device_key: u64) -> Arc<Self> {
            Arc::new(Self {
                device_key,
                alive: Arc::new(AtomicBool::new(true)),
                enqueued: Mutex::new(Vec::new()),
                unpinned_ptrs: Mutex::new(Vec::new()),
                sync_publish: Mutex::new(None),
            })
        }

        fn take_enqueued(&self) -> Vec<GpuUploadPayload> {
            std::mem::take(&mut *self.enqueued.lock().unwrap_or_else(|e| e.into_inner()))
        }

        fn take_unpinned(&self) -> Vec<usize> {
            std::mem::take(&mut *self.unpinned_ptrs.lock().unwrap_or_else(|e| e.into_inner()))
        }
    }

    impl GpuImageUploader for RecordingUploader {
        fn device_key(&self) -> u64 {
            self.device_key
        }

        fn max_texture_dim(&self) -> u32 {
            4096
        }

        fn is_live(&self) -> bool {
            self.alive.load(Ordering::Acquire)
        }

        fn enqueue(&self, payload: GpuUploadPayload) -> bool {
            if !self.is_live() || payload.target_tail_level.is_some() {
                return false;
            }
            if let Some(tag) = self.sync_publish.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                let _ = payload.publish(self.device_key, Arc::downgrade(&self.alive), tag);
            }
            self.enqueued.lock().unwrap_or_else(|e| e.into_inner()).push(payload);
            true
        }

        fn on_slots_unpinned(&self, slots: &[Arc<GpuResidentSlot>]) {
            let mut out = self.unpinned_ptrs.lock().unwrap_or_else(|e| e.into_inner());
            out.extend(slots.iter().map(|s| Arc::as_ptr(s) as usize));
        }
    }

    struct UploaderGuard(Arc<RecordingUploader>);
    impl Drop for UploaderGuard {
        fn drop(&mut self) {
            self.0.alive.store(false, Ordering::Release);
            unregister_gpu_uploader(self.0.device_key);
        }
    }

    fn make_standalone_image(cache: &ImageCache, tag: u8) -> (crate::Image, ImageId, Arc<GpuResidentSlot>) {
        let mut px = vec![tag; 520 * 64 * 4];
        px[0] = tag.wrapping_add(17);
        let img = cache.rgba(520, 64, px);
        assert_eq!(img.wait(), Ok([520, 64]));
        let id = img.id();
        let slot = Arc::clone(img.pixels().gpu_slot().expect("cached image has gpu_slot"));
        (img, id, slot)
    }

    #[test]
    fn visible_standalone_images_stay_pinned_across_end_frame_hold_all_and_trim_on_unmount() {
        const DEV_KEY: u64 = 0x11446_01;
        let _scope = crate::gpu_upload::test_scope::enter();
        let uploader = RecordingUploader::new(DEV_KEY);
        let _guard = UploaderGuard(Arc::clone(&uploader));
        assert!(register_gpu_uploader_no_flush(
            Arc::downgrade(&uploader) as Weak<dyn GpuImageUploader>,
        ));

        let cache = ImageCache::new(Arc::new(|| {}));
        let (img0, id0, slot0) = make_standalone_image(&cache, 1);
        let (img1, id1, slot1) = make_standalone_image(&cache, 2);
        let (img2, id2, slot2) = make_standalone_image(&cache, 3);

        let mut atlas = ImageAtlas::default();
        atlas.set_backing(Backing::Gpu);
        atlas.set_gpu_device_key(Some(DEV_KEY));

        assert!(atlas.place(img0.pixels(), [520.0, 64.0]).is_none());
        assert!(atlas.place(img1.pixels(), [520.0, 64.0]).is_none());
        assert!(atlas.place(img2.pixels(), [520.0, 64.0]).is_none());
        atlas.end_frame();
        assert_eq!(
            (
                slot0.pin_count_for_device(DEV_KEY),
                slot1.pin_count_for_device(DEV_KEY),
                slot2.pin_count_for_device(DEV_KEY),
            ),
            (1, 1, 1)
        );
        assert!(uploader.take_unpinned().is_empty());

        let alive = Arc::new(AtomicBool::new(true));
        for payload in uploader.take_enqueued() {
            if [id0, id1, id2].contains(&payload.id) {
                assert!(payload.publish(DEV_KEY, Arc::downgrade(&alive), Arc::new(1u8)).is_some());
            }
        }

        let h0 = atlas.place_at_filtered_held(img0.pixels(), [520.0, 64.0], None, ImageFilter::Linear).unwrap().2.unwrap();
        let h1 = atlas.place_at_filtered_held(img1.pixels(), [520.0, 64.0], None, ImageFilter::Linear).unwrap().2.unwrap();
        let h2 = atlas.place_at_filtered_held(img2.pixels(), [520.0, 64.0], None, ImageFilter::Linear).unwrap().2.unwrap();
        atlas.end_frame();
        assert_eq!(
            (
                slot0.pin_count_for_device(DEV_KEY),
                slot1.pin_count_for_device(DEV_KEY),
                slot2.pin_count_for_device(DEV_KEY),
            ),
            (1, 1, 1)
        );
        assert!(uploader.take_unpinned().is_empty());

        assert!(atlas.hold_all(&[h0, h1, h2]));
        atlas.end_frame();
        assert_eq!(
            (
                slot0.pin_count_for_device(DEV_KEY),
                slot1.pin_count_for_device(DEV_KEY),
                slot2.pin_count_for_device(DEV_KEY),
            ),
            (1, 1, 1)
        );
        assert!(uploader.take_unpinned().is_empty());

        {
            let mut atlas2 = ImageAtlas::default();
            atlas2.set_backing(Backing::Gpu);
            atlas2.set_gpu_device_key(Some(DEV_KEY));
            assert!(atlas2.place(img0.pixels(), [520.0, 64.0]).is_some());
            atlas2.end_frame();
            assert_eq!(slot0.pin_count_for_device(DEV_KEY), 2);
        }
        assert_eq!(slot0.pin_count_for_device(DEV_KEY), 1);
        assert!(uploader.take_unpinned().contains(&(Arc::as_ptr(&slot0) as usize)));

        assert!(atlas.place(img0.pixels(), [520.0, 64.0]).is_some());
        atlas.end_frame();
        assert_eq!(
            (
                slot0.pin_count_for_device(DEV_KEY),
                slot1.pin_count_for_device(DEV_KEY),
                slot2.pin_count_for_device(DEV_KEY),
            ),
            (1, 0, 0)
        );
        let unpinned = uploader.take_unpinned();
        assert_eq!(unpinned.len(), 2);
        assert!(unpinned.contains(&(Arc::as_ptr(&slot1) as usize)));
        assert!(unpinned.contains(&(Arc::as_ptr(&slot2) as usize)));
    }

    #[test]
    fn defer_standalone_upload_keeps_uploaded_sibling_and_adopts_replacement() {
        const DEV_KEY: u64 = 0x11446_02;
        let _scope = crate::gpu_upload::test_scope::enter();
        let uploader = RecordingUploader::new(DEV_KEY);
        let _guard = UploaderGuard(Arc::clone(&uploader));
        assert!(register_gpu_uploader_no_flush(
            Arc::downgrade(&uploader) as Weak<dyn GpuImageUploader>,
        ));

        let cache = ImageCache::new(Arc::new(|| {}));
        let (img, id, slot) = make_standalone_image(&cache, 9);
        let mut atlas = ImageAtlas::default();
        atlas.set_backing(Backing::Gpu);
        atlas.set_gpu_device_key(Some(DEV_KEY));

        assert!(atlas.place(img.pixels(), [520.0, 64.0]).is_none());
        let alive = Arc::new(AtomicBool::new(true));
        for payload in uploader.take_enqueued() {
            if payload.id == id {
                assert!(payload.publish(DEV_KEY, Arc::downgrade(&alive), Arc::new(1u8)).is_some());
            }
        }
        let placed1 = atlas.place(img.pixels(), [520.0, 64.0]).expect("initial adopt");
        let mut dirty = Vec::new();
        atlas.take_dirty_pages(&mut dirty);
        atlas.mark_standalone_page_uploaded(placed1.page);
        atlas.end_frame();
        assert!(uploader.take_enqueued().is_empty());

        // Evict shared slot; placing again retains the bound sibling without blanking or marking
        // dirty while dispatching a replacement upload.
        slot.evict_device(DEV_KEY);
        let epoch_before = atlas.dirty_epoch();
        let placed2 = atlas.place(img.pixels(), [520.0, 64.0]).expect("sibling retained");
        assert_eq!(placed2.page, placed1.page);
        assert_eq!(atlas.dirty_epoch(), epoch_before);
        assert!(!atlas.pages[placed2.page].pending_adopt);
        assert_eq!(slot.pin_count_for_device(DEV_KEY), 1);
        let replacement_payloads = uploader.take_enqueued();
        assert!(replacement_payloads.iter().any(|p| p.id == id));
        atlas.end_frame();

        // Publish replacement handle #2 at the SAME generation; idle currency reports stale and
        // placing marks `pending_adopt = true` and queues the page for renderer adoption.
        for payload in replacement_payloads {
            if payload.id == id {
                assert!(payload.publish(DEV_KEY, Arc::downgrade(&alive), Arc::new(2u8)).is_some());
            }
        }
        assert!(!atlas.all_shown_current(), "ready replacement must invalidate idle skip");
        let epoch_ready = atlas.dirty_epoch();
        let (placed3, _, held3) = atlas
            .place_at_filtered_held(img.pixels(), [520.0, 64.0], None, ImageFilter::Linear)
            .expect("replacement placed");
        assert_eq!(placed3.page, placed1.page);
        assert!(atlas.dirty_epoch() > epoch_ready, "replacement must advance dirty_epoch");
        assert!(atlas.pages[placed3.page].pending_adopt);
        atlas.take_dirty_pages(&mut dirty);
        assert!(dirty.contains(&placed3.page));
        let handle = atlas.page_gpu_handle(placed3.page, DEV_KEY).expect("new handle");
        assert_eq!(*handle.downcast::<u8>().unwrap(), 2u8);
        atlas.mark_standalone_page_uploaded(placed3.page);
        atlas.end_frame();

        // Once adopted, the next placement must not re-dirty the page.
        let epoch_steady = atlas.dirty_epoch();
        assert!(atlas.hold(&held3.expect("held token")));
        assert_eq!(atlas.dirty_epoch(), epoch_steady);
        assert!(!atlas.pages[placed3.page].pending_adopt);
        atlas.end_frame();

        // PaintKeep hold path also triggers adoption when a replacement publishes.
        slot.evict_device(DEV_KEY);
        assert!(atlas.place(img.pixels(), [520.0, 64.0]).is_some());
        let p3 = uploader.take_enqueued();
        let (_, _, held4) = atlas
            .place_at_filtered_held(img.pixels(), [520.0, 64.0], None, ImageFilter::Linear)
            .unwrap();
        atlas.end_frame();
        for payload in p3 {
            if payload.id == id {
                assert!(payload.publish(DEV_KEY, Arc::downgrade(&alive), Arc::new(3u8)).is_some());
            }
        }
        let epoch_hold = atlas.dirty_epoch();
        assert!(atlas.hold(&held4.unwrap()));
        assert!(atlas.dirty_epoch() > epoch_hold);
        assert!(atlas.pages[placed3.page].pending_adopt);
        atlas.take_dirty_pages(&mut dirty);
        assert!(dirty.contains(&placed3.page));
        atlas.mark_standalone_page_uploaded(placed3.page);

        // Synchronous publish inside dispatch adopts on the same frame without dropping sibling.
        slot.evict_device(DEV_KEY);
        *uploader.sync_publish.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(4u8));
        let epoch_sync = atlas.dirty_epoch();
        let placed4 = atlas.place(img.pixels(), [520.0, 64.0]).expect("sync replacement retained");
        assert!(atlas.dirty_epoch() > epoch_sync);
        assert!(atlas.pages[placed4.page].pending_adopt);
        let h4 = atlas.page_gpu_handle(placed4.page, DEV_KEY).expect("sync handle");
        assert_eq!(*h4.downcast::<u8>().unwrap(), 4u8);
    }

    #[test]
    fn rest_dropping_standalone_page_preserves_co_visible_deferred_pin() {
        const DEV_KEY: u64 = 0x11446_04;
        let _scope = crate::gpu_upload::test_scope::enter();
        let uploader = RecordingUploader::new(DEV_KEY);
        let _guard = UploaderGuard(Arc::clone(&uploader));
        assert!(register_gpu_uploader_no_flush(
            Arc::downgrade(&uploader) as Weak<dyn GpuImageUploader>,
        ));

        let cache = ImageCache::new(Arc::new(|| {}));
        let (img_shown, id_shown, slot_shown) = make_standalone_image(&cache, 21);
        let (img_deferred, id_deferred, slot_deferred) = make_standalone_image(&cache, 22);

        let mut atlas = ImageAtlas::default();
        atlas.set_backing(Backing::Gpu);
        atlas.set_gpu_device_key(Some(DEV_KEY));

        assert!(atlas.place(img_shown.pixels(), [520.0, 64.0]).is_none());
        let alive = Arc::new(AtomicBool::new(true));
        for payload in uploader.take_enqueued() {
            if payload.id == id_shown {
                assert!(payload.publish(DEV_KEY, Arc::downgrade(&alive), Arc::new(1u8)).is_some());
            }
        }
        assert!(atlas.place(img_shown.pixels(), [520.0, 64.0]).is_some());
        assert!(atlas.place(img_deferred.pixels(), [520.0, 64.0]).is_none());
        atlas.end_frame();
        assert_eq!(slot_shown.pin_count_for_device(DEV_KEY), 1);
        assert_eq!(slot_deferred.pin_count_for_device(DEV_KEY), 1);

        // Drop the shown image's owner so `rest()` drops its standalone page while `img_deferred`
        // is still live and waiting without an allocated page.
        drop(img_shown);
        atlas.rest();
        assert_eq!(slot_shown.pin_count_for_device(DEV_KEY), 0, "dropped shown slot must unpin");
        assert_eq!(
            slot_deferred.pin_count_for_device(DEV_KEY),
            1,
            "co-visible deferred upload must stay pinned across rest()"
        );

        // Once adopted and placed into a page, `deferred` clears so a subsequent drop + rest unpins it.
        for payload in uploader.take_enqueued() {
            if payload.id == id_deferred {
                assert!(payload.publish(DEV_KEY, Arc::downgrade(&alive), Arc::new(2u8)).is_some());
            }
        }
        assert!(atlas.place(img_deferred.pixels(), [520.0, 64.0]).is_some());
        atlas.end_frame();
        assert_eq!(slot_deferred.pin_count_for_device(DEV_KEY), 1);
        drop(img_deferred);
        atlas.rest();
        assert_eq!(slot_deferred.pin_count_for_device(DEV_KEY), 0);
    }

    #[test]
    fn rest_releases_orphaned_deferred_pin_with_no_allocated_standalone_page() {
        const DEV_KEY: u64 = 0x11446_06;
        let _scope = crate::gpu_upload::test_scope::enter();
        let saw_unpinned_zero = Arc::new(AtomicBool::new(false));
        struct CheckUploader {
            inner: Arc<RecordingUploader>,
            saw_unpinned_zero: Arc<AtomicBool>,
        }
        impl GpuImageUploader for CheckUploader {
            fn device_key(&self) -> u64 { self.inner.device_key() }
            fn max_texture_dim(&self) -> u32 { self.inner.max_texture_dim() }
            fn is_live(&self) -> bool { self.inner.is_live() }
            fn enqueue(&self, payload: GpuUploadPayload) -> bool { self.inner.enqueue(payload) }
            fn on_slots_unpinned(&self, slots: &[Arc<GpuResidentSlot>]) {
                if slots.iter().all(|s| !s.is_pinned_for_device(DEV_KEY) && s.pin_count_for_device(DEV_KEY) == 0) {
                    self.saw_unpinned_zero.store(true, Ordering::Release);
                }
                self.inner.on_slots_unpinned(slots);
            }
        }
        let rec = RecordingUploader::new(DEV_KEY);
        let uploader = Arc::new(CheckUploader { inner: Arc::clone(&rec), saw_unpinned_zero: Arc::clone(&saw_unpinned_zero) });
        let _guard = UploaderGuard(Arc::clone(&rec));
        assert!(register_gpu_uploader_no_flush(
            Arc::downgrade(&uploader) as Weak<dyn GpuImageUploader>,
        ));

        let cache = ImageCache::new(Arc::new(|| {}));
        let (img_only, _, slot) = make_standalone_image(&cache, 33);
        let ptr = Arc::as_ptr(&slot) as usize;
        let weak = Arc::downgrade(&slot);
        drop(slot);

        let mut atlas = ImageAtlas::default();
        atlas.set_backing(Backing::Gpu);
        atlas.set_gpu_device_key(Some(DEV_KEY));
        assert!(atlas.place(img_only.pixels(), [520.0, 64.0]).is_none());
        assert!(atlas.pages.is_empty());
        atlas.end_frame();
        assert_eq!(weak.upgrade().expect("pinned in atlas").pin_count_for_device(DEV_KEY), 1);

        // Drop the sole owner (and cache handle); `rest()` must still reconcile and release the
        // orphaned deferred pin even though no standalone page was ever allocated or dropped.
        drop(img_only);
        drop(cache);
        atlas.rest();
        assert_eq!(rec.take_unpinned(), vec![ptr], "orphaned deferred pin must notify unpin on rest()");
        assert!(saw_unpinned_zero.load(Ordering::Acquire), "slot must be unpinned before callback");
        assert!(weak.upgrade().is_none(), "orphaned deferred GpuResidentSlot must be released");
        assert!(!atlas.gpu_pins.has_deferred());
    }

    #[test]
    fn clear_device_change_unbound_bind_and_drop_release_gpu_pins() {
        const DEV_A: u64 = 0x11446_03;
        const DEV_B: u64 = 0x11446_05;
        let _scope = crate::gpu_upload::test_scope::enter();
        let up_a = RecordingUploader::new(DEV_A);
        let up_b = RecordingUploader::new(DEV_B);
        let _guard_a = UploaderGuard(Arc::clone(&up_a));
        let _guard_b = UploaderGuard(Arc::clone(&up_b));
        assert!(register_gpu_uploader_no_flush(Arc::downgrade(&up_a) as Weak<dyn GpuImageUploader>));
        assert!(register_gpu_uploader_no_flush(Arc::downgrade(&up_b) as Weak<dyn GpuImageUploader>));

        let cache = ImageCache::new(Arc::new(|| {}));
        let (img, _, slot) = make_standalone_image(&cache, 15);
        let ptr = Arc::as_ptr(&slot) as usize;

        // Placing before binding a device key pins once `set_gpu_device_key(Some(DEV_A))` runs.
        let mut atlas = ImageAtlas::default();
        atlas.set_backing(Backing::Gpu);
        let _ = atlas.place(img.pixels(), [520.0, 64.0]);
        assert_eq!(slot.pin_count_for_device(DEV_A), 0);
        atlas.set_gpu_device_key(Some(DEV_A));
        assert_eq!(slot.pin_count_for_device(DEV_A), 1);
        assert_eq!(slot.pin_count_for_device(DEV_B), 0);

        let _ = atlas.clear();
        assert_eq!(slot.pin_count_for_device(DEV_A), 0);
        assert_eq!(up_a.take_unpinned(), vec![ptr]);

        let _ = atlas.place(img.pixels(), [520.0, 64.0]);
        assert_eq!(slot.pin_count_for_device(DEV_A), 1);
        atlas.set_gpu_device_key(Some(DEV_B));
        assert_eq!(slot.pin_count_for_device(DEV_A), 0);
        assert_eq!(slot.pin_count_for_device(DEV_B), 0);
        assert_eq!(up_a.take_unpinned(), vec![ptr]);

        let _ = atlas.place(img.pixels(), [520.0, 64.0]);
        assert_eq!(slot.pin_count_for_device(DEV_B), 1);
        drop(atlas);
        assert_eq!(slot.pin_count_for_device(DEV_B), 0);
        assert_eq!(up_b.take_unpinned(), vec![ptr]);
    }

    #[test]
    fn end_overlay_frame_preserves_and_merges_gpu_pins_without_unpinning() {
        const DEV_KEY: u64 = 0x11536_01;
        let _scope = crate::gpu_upload::test_scope::enter();
        let uploader = RecordingUploader::new(DEV_KEY);
        let _guard = UploaderGuard(Arc::clone(&uploader));
        assert!(register_gpu_uploader_no_flush(
            Arc::downgrade(&uploader) as Weak<dyn GpuImageUploader>,
        ));

        let cache = ImageCache::new(Arc::new(|| {}));
        let (img0, id0, slot0) = make_standalone_image(&cache, 11);
        let (img1, _id1, slot1) = make_standalone_image(&cache, 22);

        let mut atlas = ImageAtlas::default();
        atlas.set_backing(Backing::Gpu);
        atlas.set_gpu_device_key(Some(DEV_KEY));

        assert!(atlas.place(img0.pixels(), [520.0, 64.0]).is_none());
        let alive = Arc::new(AtomicBool::new(true));
        for payload in uploader.take_enqueued() {
            if payload.id == id0 {
                assert!(payload.publish(DEV_KEY, Arc::downgrade(&alive), Arc::new(1u8)).is_some());
            }
        }
        assert!(atlas.place(img0.pixels(), [520.0, 64.0]).is_some());
        atlas.end_frame();
        assert_eq!(slot0.pin_count_for_device(DEV_KEY), 1);
        assert!(uploader.take_unpinned().is_empty());

        for _ in 0..95 {
            atlas.end_overlay_frame();
        }
        assert!(slot0.is_pinned_for_device(DEV_KEY));
        assert_eq!(slot0.pin_count_for_device(DEV_KEY), 1);
        assert!(uploader.take_unpinned().is_empty());
        assert!(atlas.has_slot(img0.pixels(), 0));

        // Overlay touches a deferred standalone upload (`img1`) and re-touches already-shown `img0`.
        assert!(atlas.place(img1.pixels(), [520.0, 64.0]).is_none());
        assert!(atlas.place(img0.pixels(), [520.0, 64.0]).is_some());
        atlas.end_overlay_frame();
        assert!(!atlas.gpu_pins.has_drawn());
        assert_eq!(slot0.pin_count_for_device(DEV_KEY), 1);
        assert_eq!(slot1.pin_count_for_device(DEV_KEY), 1);
        assert!(uploader.take_unpinned().is_empty());

        // Visible rest keeps both the settled on-screen slot and the live deferred overlay pin.
        atlas.rest();
        assert_eq!(slot0.pin_count_for_device(DEV_KEY), 1);
        assert_eq!(slot1.pin_count_for_device(DEV_KEY), 1);
        assert!(uploader.take_unpinned().is_empty());

        // Next full frame without `img1` releases `slot1` while keeping `slot0` pinned.
        assert!(atlas.place(img0.pixels(), [520.0, 64.0]).is_some());
        atlas.end_frame();
        assert_eq!(slot0.pin_count_for_device(DEV_KEY), 1);
        assert_eq!(slot1.pin_count_for_device(DEV_KEY), 0);
        assert_eq!(uploader.take_unpinned(), vec![Arc::as_ptr(&slot1) as usize]);
    }

    #[test]
    fn note_cached_pixels_keeps_standalone_gpu_slot_pinned_across_elided_frames_and_rest() {
        const DEV_KEY: u64 = 0x11924_01;
        let _scope = crate::gpu_upload::test_scope::enter();
        let uploader = RecordingUploader::new(DEV_KEY);
        let _guard = UploaderGuard(Arc::clone(&uploader));
        assert!(register_gpu_uploader_no_flush(
            Arc::downgrade(&uploader) as Weak<dyn GpuImageUploader>,
        ));

        let cache = ImageCache::new(Arc::new(|| {}));
        let (img, id, slot) = make_standalone_image(&cache, 33);
        let sig = img.pixels().cache_signature().expect("still standalone image");

        let mut atlas = ImageAtlas::default();
        atlas.set_backing(Backing::Gpu);
        atlas.set_gpu_device_key(Some(DEV_KEY));

        assert!(atlas.place(img.pixels(), [520.0, 64.0]).is_none());
        let alive = Arc::new(AtomicBool::new(true));
        for payload in uploader.take_enqueued() {
            if payload.id == id {
                assert!(payload.publish(DEV_KEY, Arc::downgrade(&alive), Arc::new(1u8)).is_some());
            }
        }
        assert!(atlas.place(img.pixels(), [520.0, 64.0]).is_some());
        atlas.note_cached_pixels(&[(img.pixels().clone(), sig.1)]);
        atlas.end_frame();
        assert_eq!(slot.pin_count_for_device(DEV_KEY), 1);
        assert!(uploader.take_unpinned().is_empty());

        // Elided cached-layer frames only call note_cached_pixels; the standalone slot must stay
        // touched and pinned past the unshown grace window and across visible idle rest.
        for _ in 0..=crate::atlas::UNSHOWN_GRACE_FRAMES + 5 {
            atlas.note_cached_pixels(&[(img.pixels().clone(), sig.1)]);
            atlas.end_frame();
        }
        assert!(atlas.has_slot(img.pixels(), 0));
        assert!(slot.is_pinned_for_device(DEV_KEY));
        assert_eq!(slot.pin_count_for_device(DEV_KEY), 1);
        assert!(uploader.take_unpinned().is_empty());

        // Elided layers emit no image instance, so settled visibility marks the slot off-screen;
        // rest must still keep the standalone slot active and pinned.
        atlas.mark_settled_visibility(|_, _| false);
        atlas.rest();
        assert!(atlas.has_slot(img.pixels(), 0));
        assert_eq!(slot.pin_count_for_device(DEV_KEY), 1);
        assert!(atlas.active_gpu_slot_ptrs().contains(&(Arc::as_ptr(&slot) as usize)));
        assert!(uploader.take_unpinned().is_empty());

        // A mismatched generation must not keep the stale standalone slot pinned.
        atlas.note_cached_pixels(&[(img.pixels().clone(), sig.1.wrapping_add(1))]);
        atlas.end_frame();
        assert_eq!(slot.pin_count_for_device(DEV_KEY), 0);
        assert_eq!(uploader.take_unpinned(), vec![Arc::as_ptr(&slot) as usize]);
    }

    #[test]
    fn evicted_standalone_picture_reuploads_synchronously_on_return() {
        const DEV_A: u64 = 0x13087_01;
        const DEV_B: u64 = 0x13087_02;
        let _scope = crate::gpu_upload::test_scope::enter();
        let up_a = RecordingUploader::new(DEV_A);
        let up_b = RecordingUploader::new(DEV_B);
        let _ga = UploaderGuard(Arc::clone(&up_a));
        let _gb = UploaderGuard(Arc::clone(&up_b));
        assert!(register_gpu_uploader_no_flush(Arc::downgrade(&up_a) as Weak<dyn GpuImageUploader>));
        assert!(register_gpu_uploader_no_flush(Arc::downgrade(&up_b) as Weak<dyn GpuImageUploader>));

        let cache = ImageCache::new(Arc::new(|| {}));
        let (img, id, slot) = make_standalone_image(&cache, 41);
        let mut atlas = ImageAtlas::default();
        atlas.set_backing(Backing::Gpu);
        atlas.set_gpu_device_key(Some(DEV_A));

        assert!(atlas.place(img.pixels(), [520.0, 64.0]).is_none(), "first upload stays on worker");
        let alive = Arc::new(AtomicBool::new(true));
        let mut generation = 0u64;
        for payload in up_a.take_enqueued() {
            if payload.id == id {
                generation = payload.generation;
                assert!(payload.publish(DEV_A, Arc::downgrade(&alive), Arc::new(1u8)).is_some());
            }
        }
        assert!(atlas.place(img.pixels(), [520.0, 64.0]).is_some());
        atlas.end_frame();

        for round in 0..2 {
            atlas.end_frame();
            assert!(slot.evict_device_if_unpinned(DEV_A));
            atlas.clear();
            assert!(!img.is_resident_on(DEV_A));

            let placed = atlas.place(img.pixels(), [520.0, 64.0])
                .unwrap_or_else(|| panic!("blank on return {round}"));
            assert!(atlas.take_standalone_upload(placed.page).is_some());
            // A second placement in the same frame reuses the pending page without enqueueing.
            assert_eq!(atlas.place(img.pixels(), [520.0, 64.0]).map(|p| p.page), Some(placed.page));
            assert!(up_a.take_enqueued().is_empty(), "return {round} must not enqueue worker upload");

            // Republishing rejects mismatched generation/device and restores residency on match.
            assert!(atlas.publish_standalone_page_handle(
                placed.page, DEV_A, generation.wrapping_add(1), Arc::downgrade(&alive), Arc::new(2u8),
            ).is_none());
            assert!(atlas.publish_standalone_page_handle(
                placed.page, DEV_B, generation, Arc::downgrade(&alive), Arc::new(2u8),
            ).is_none());
            if round == 1 {
                assert!(atlas.publish_standalone_page_handle(
                    placed.page, DEV_A, generation, Arc::downgrade(&alive), Arc::new(3u8),
                ).is_some());
                assert!(img.is_resident_on(DEV_A));
            }
            atlas.end_frame();
        }

        // Another device that never published this image still defers to its worker.
        let mut other = ImageAtlas::default();
        other.set_backing(Backing::Gpu);
        other.set_gpu_device_key(Some(DEV_B));
        assert!(other.place(img.pixels(), [520.0, 64.0]).is_none());
        assert!(!up_b.take_enqueued().is_empty());
    }

    #[test]
    fn evicted_standalone_reupload_enforces_byte_cap_and_respects_budget() {
        struct BudgetReset;
        impl Drop for BudgetReset {
            fn drop(&mut self) { crate::reset_residency_for_test(); }
        }
        const DEV_KEY: u64 = 0x13087_03;
        let _scope = crate::gpu_upload::test_scope::enter();
        let _reset = BudgetReset;
        let uploader = RecordingUploader::new(DEV_KEY);
        let _guard = UploaderGuard(Arc::clone(&uploader));
        assert!(register_gpu_uploader_no_flush(Arc::downgrade(&uploader) as Weak<dyn GpuImageUploader>));

        let cache = ImageCache::new(Arc::new(|| {}));
        let make = |side: u32, tag: u8| {
            let img = cache.rgba(side, side, vec![tag; (side as usize) * (side as usize) * 4]);
            assert_eq!(img.wait(), Ok([side, side]));
            let slot = Arc::clone(img.pixels().gpu_slot().expect("gpu_slot"));
            (img, slot)
        };
        // 2048x2048 RGBA8 mip chain is ~21.3 MiB (<= 32 MiB); two together exceed 32 MiB.
        let (a, slot_a) = make(2048, 10);
        let (b, slot_b) = make(2048, 20);
        // 3072x3072 RGBA8 mip 0 alone is 36 MiB (> 32 MiB).
        let (huge, slot_huge) = make(3072, 30);

        let mut atlas = ImageAtlas::default();
        atlas.set_backing(Backing::Gpu);
        atlas.set_gpu_device_key(Some(DEV_KEY));
        let alive = Arc::new(AtomicBool::new(true));
        for img in [&a, &b, &huge] {
            assert!(atlas.place(img.pixels(), [2048.0, 2048.0]).is_none());
        }
        for payload in uploader.take_enqueued() {
            assert!(payload.publish(DEV_KEY, Arc::downgrade(&alive), Arc::new(1u8)).is_some());
        }
        for slot in [&slot_a, &slot_b, &slot_huge] {
            slot.evict_device(DEV_KEY);
        }
        atlas.clear();

        // Huge image exceeds the per-image cap and stays on the worker without consuming budget.
        assert!(atlas.place(huge.pixels(), [3072.0, 3072.0]).is_none());
        // First 2048x2048 fits; second exceeds the per-frame cap and spills to the worker.
        assert!(atlas.place(a.pixels(), [2048.0, 2048.0]).is_some());
        assert!(atlas.place(a.pixels(), [2048.0, 2048.0]).is_some());
        assert!(atlas.place(b.pixels(), [2048.0, 2048.0]).is_none());
        let queued: Vec<_> = uploader.take_enqueued().into_iter().map(|p| p.id).collect();
        assert!(queued.contains(&huge.id()) && queued.contains(&b.id()) && !queued.contains(&a.id()));

        // Next frame resets the per-frame cap, so `b` can re-upload synchronously.
        atlas.end_frame();
        assert!(atlas.place(b.pixels(), [2048.0, 2048.0]).is_some());

        // Active GpuBudget keeps evicted standalone images on the worker.
        atlas.clear();
        slot_a.evict_device(DEV_KEY);
        ImageCache::set_gpu_budget(Some(crate::GpuBudget { resident: 64 * 1024 * 1024, volatile: 0 }));
        assert!(atlas.place(a.pixels(), [2048.0, 2048.0]).is_none());
        assert!(uploader.take_enqueued().iter().any(|p| p.id == a.id()));
    }
}
