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
