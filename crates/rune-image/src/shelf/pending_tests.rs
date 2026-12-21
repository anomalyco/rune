//! Parity and threshold tests for [`PendingFullIndex`], [`PlacementIndex`], and
//! [`ImagePage::remap_pending`].

use std::sync::Weak;

use super::{
    DeferredGpuOnlyRelease, DeferredGpuOnlyTarget, INDEX_THRESHOLD, PendingData, PendingFullIndex,
    PendingWrite, PlacementIndex,
};
use crate::atlas::{Backing, ImageAtlas};
use crate::pixels::{FrameData, Pixels};
use crate::shelf::ImagePage;

fn full_write(rect: [u32; 4], slot: [u32; 4]) -> PendingWrite {
    PendingWrite {
        x: rect[0],
        y: rect[1],
        w: rect[2],
        h: rect[3],
        slot_x: slot[0],
        slot_y: slot[1],
        slot_w: slot[2],
        slot_h: slot[3],
        level: 0,
        frame: 0,
        disjoint: false,
        data: PendingData::Frame(FrameData::Empty),
    }
}

fn patch_write(rect: [u32; 4], slot: [u32; 4], bytes: Vec<u8>) -> PendingWrite {
    PendingWrite {
        x: rect[0],
        y: rect[1],
        w: rect[2],
        h: rect[3],
        slot_x: slot[0],
        slot_y: slot[1],
        slot_w: slot[2],
        slot_h: slot[3],
        level: 0,
        frame: 0,
        disjoint: false,
        data: PendingData::Patch(bytes),
    }
}

fn deferred_release(rect: [u32; 4], uploaded: bool) -> DeferredGpuOnlyRelease {
    DeferredGpuOnlyRelease {
        x: rect[0],
        y: rect[1],
        w: rect[2],
        h: rect[3],
        uploaded,
        target: DeferredGpuOnlyTarget::Pixels(Weak::new()),
    }
}

fn make_pixels(w: u32, h: u32, rgba: [u8; 4]) -> Pixels {
    let pixels = Pixels::new();
    pixels.set(w, h, rgba.repeat((w * h) as usize));
    pixels
}

fn assert_pending_parity(pending: &[PendingWrite], queries: &[[u32; 4]]) {
    let indexed = PendingFullIndex::new(pending);
    for &[x, y, w, h] in queries {
        let expect_full = pending.iter().any(|p| p.is_full_slot(x, y, w, h));
        assert_eq!(
            indexed.has_full_slot(x, y, w, h),
            expect_full,
            "has_full_slot({x}, {y}, {w}, {h}) for len {}",
            pending.len(),
        );
        let expect_same = pending.iter().any(|q| !q.data.is_patch() && q.same_slot(x, y, w));
        assert_eq!(
            indexed.has_full_same_slot(x, y, w),
            expect_same,
            "has_full_same_slot({x}, {y}, {w}) for len {}",
            pending.len(),
        );
    }
}

#[test]
fn pending_full_index_threshold_lazy_slots_and_empty_fast_path() {
    assert_eq!(INDEX_THRESHOLD, 8);
    for len in [0, 1, 7, 8] {
        let entries: Vec<_> = (0..len as u32)
            .map(|i| full_write([i * 16, 0, 16, 16], [i * 16, 0, 16, 16]))
            .collect();
        assert!(
            matches!(PendingFullIndex::new(&entries), PendingFullIndex::Linear(s) if s.len() == len),
            "len {len} should stay linear",
        );
    }

    let nine_full: Vec<_> = (0..9_u32)
        .map(|i| full_write([i * 16, 0, 16, 16], [i * 16, 0, 16, 16]))
        .collect();
    let idx = PendingFullIndex::new(&nine_full);
    match &idx {
        PendingFullIndex::Hashed { full_slots, .. } => {
            assert!(full_slots.get().is_none(), "full_slots must initialize lazily");
        }
        PendingFullIndex::Linear(_) => panic!("len 9 with full writes should hash"),
    }
    assert!(idx.has_full_slot(64, 0, 16, 16));
    match &idx {
        PendingFullIndex::Hashed { full_slots, .. } => {
            assert!(full_slots.get().is_none(), "has_full_slot must not build full_slots");
        }
        PendingFullIndex::Linear(_) => panic!("expected hashed variant"),
    }
    assert!(idx.has_full_same_slot(64, 0, 16));
    match &idx {
        PendingFullIndex::Hashed { full_slots, .. } => {
            assert!(full_slots.get().is_some(), "has_full_same_slot should populate full_slots");
        }
        PendingFullIndex::Linear(_) => panic!("expected hashed variant"),
    }

    for len in [9, 32] {
        let patches: Vec<_> = (0..len as u32)
            .map(|i| patch_write([i * 8, 0, 4, 4], [i * 8, 0, 8, 8], Vec::new()))
            .collect();
        let patch_idx = PendingFullIndex::new(&patches);
        assert!(
            matches!(patch_idx, PendingFullIndex::Linear(s) if s.is_empty()),
            "patch-only len {len} should use empty linear fast path",
        );
        assert!(!patch_idx.has_full_slot(0, 0, 4, 4));
        assert!(!patch_idx.has_full_same_slot(0, 0, 8));
    }

    let mut mixed: Vec<_> = (0..8_u32)
        .map(|i| patch_write([i * 8, 0, 4, 4], [i * 8, 0, 8, 8], Vec::new()))
        .collect();
    mixed.push(full_write([128, 32, 16, 16], [128, 32, 16, 16]));
    assert!(matches!(PendingFullIndex::new(&mixed), PendingFullIndex::Hashed { .. }));
}

#[test]
fn pending_full_index_matches_linear_across_boundaries_and_overlaps() {
    for count in [0, 1, 2, 7, 8, 9, 10, 16, 64, 300] {
        let mut pending = Vec::with_capacity(count);
        for i in 0..count as u32 {
            let x = (i % 17) * 16;
            let y = (i / 17) * 32;
            let w = 8 + (i % 3) * 4;
            let h = 8 + (i % 5) * 4;
            match i % 5 {
                0 => pending.push(full_write([x, y, w, h], [x, y, w, h])),
                1 => pending.push(patch_write([x, y, 4, 4], [x, y, w, h], Vec::new())),
                2 => pending.push(full_write([x, y, w, h], [x + 1024, y, w, h + 8])),
                3 => pending.push(patch_write([x + 1, y + 1, 2, 2], [x, y, w, h], Vec::new())),
                _ => pending.push(full_write([x, y, w, h + 4], [x, y, w, h + 12])),
            }
        }
        let mut queries = vec![
            [0, 0, 8, 8],
            [0, 0, 8, 12],
            [0, 0, 12, 8],
            [16, 0, 8, 8],
            [0, 32, 8, 8],
            [u32::MAX, u32::MAX, u32::MAX, u32::MAX],
        ];
        for p in &pending {
            queries.push([p.x, p.y, p.w, p.h]);
            queries.push([p.x, p.y, p.w, p.h.wrapping_add(1)]);
            queries.push([p.slot_x, p.slot_y, p.slot_w, p.slot_h]);
            queries.push([p.slot_x, p.slot_y, p.slot_w.wrapping_add(1), p.slot_h]);
            queries.push([p.slot_x, p.slot_y.wrapping_add(1), p.slot_w, p.slot_h]);
        }
        assert_pending_parity(&pending, &queries);
    }

    // Order independence across the whole slice: patch before full and patch after full, plus
    // distinct slots sharing x or y, mismatched rect vs slot_rect, duplicates, and patch-only.
    let order_cases = vec![
        patch_write([0, 0, 4, 4], [0, 0, 16, 16], Vec::new()),
        full_write([0, 0, 16, 16], [0, 0, 16, 16]),
        full_write([32, 0, 16, 16], [32, 0, 16, 16]),
        patch_write([34, 2, 4, 4], [32, 0, 16, 16], Vec::new()),
        full_write([64, 0, 16, 16], [64, 0, 16, 16]),
        full_write([64, 32, 16, 16], [64, 32, 16, 16]),
        full_write([96, 0, 16, 12], [96, 0, 16, 16]),
        full_write([128, 0, 16, 16], [256, 0, 16, 20]),
        full_write([160, 0, 16, 16], [160, 0, 16, 16]),
        full_write([0, 0, 16, 16], [0, 0, 16, 16]),
        patch_write([192, 0, 16, 16], [192, 0, 16, 16], Vec::new()),
        full_write([u32::MAX, 0, 1, 2], [u32::MAX, 0, 1, 9]),
    ];
    let queries = [
        [0, 0, 16, 16],
        [32, 0, 16, 16],
        [64, 0, 16, 16],
        [64, 16, 16, 16],
        [64, 32, 16, 16],
        [96, 0, 16, 12],
        [96, 0, 16, 16],
        [128, 0, 16, 16],
        [256, 0, 16, 20],
        [192, 0, 16, 16],
        [u32::MAX, 0, 1, 2],
        [u32::MAX, 0, 1, 9],
    ];
    assert_pending_parity(&order_cases, &queries);
    let idx = PendingFullIndex::new(&order_cases);
    assert!(matches!(idx, PendingFullIndex::Hashed { .. }));
    assert!(idx.has_full_same_slot(0, 0, 16));
    assert!(idx.has_full_same_slot(32, 0, 16));
    assert!(!idx.has_full_slot(96, 0, 16, 16));
    assert!(idx.has_full_same_slot(96, 0, 16));
    assert!(idx.has_full_slot(128, 0, 16, 16));
    assert!(!idx.has_full_same_slot(128, 0, 16));
    assert!(!idx.has_full_slot(256, 0, 16, 20));
    assert!(idx.has_full_same_slot(256, 0, 16));
    assert!(!idx.has_full_slot(192, 0, 16, 16));
    assert!(!idx.has_full_same_slot(192, 0, 16));
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn pending_full_index_treats_stream_frame_as_full() {
    let mut entries: Vec<_> = (0..10_u32)
        .map(|i| patch_write([i * 16, 0, 8, 8], [i * 16, 0, 16, 16], Vec::new()))
        .collect();
    entries.push(PendingWrite {
        x: 320,
        y: 64,
        w: 32,
        h: 24,
        slot_x: 320,
        slot_y: 64,
        slot_w: 32,
        slot_h: 24,
        level: 0,
        frame: 2,
        disjoint: false,
        data: PendingData::StreamFrame(std::sync::Arc::<[crate::Mip]>::from([])),
    });
    let idx = PendingFullIndex::new(&entries);
    assert!(matches!(idx, PendingFullIndex::Hashed { .. }));
    assert!(idx.has_full_slot(320, 64, 32, 24));
    assert!(idx.has_full_same_slot(320, 64, 32));
    assert!(!idx.has_full_slot(0, 0, 8, 8));
}

#[test]
fn placement_index_threshold_and_first_match_semantics() {
    let nine: Vec<_> = (0..9_u32)
        .map(|i| ([i * 16, 0, 16, 16], [i * 8, 64, 16, 16]))
        .collect();
    for len in [0, 1, 8] {
        assert!(matches!(PlacementIndex::new(&nine[..len], 32), PlacementIndex::Linear(_)));
    }
    assert!(matches!(PlacementIndex::new(&nine, 0), PlacementIndex::Linear(_)));
    assert!(matches!(PlacementIndex::new(&nine, 1), PlacementIndex::Linear(_)));
    assert!(matches!(PlacementIndex::new(&nine, 2), PlacementIndex::Hashed(_)));

    for count in [0, 1, 8, 9, 17, 300] {
        let mut placements: Vec<([u32; 4], [u32; 4])> = (0..count as u32)
            .map(|i| {
                let src = [(i % 13) * 16, (i / 13) * 16, 16, 16];
                let dst = [i * 4, i * 2 + 128, 16, 16];
                (src, dst)
            })
            .collect();
        if count >= 2 {
            // Duplicate the very first source key at the end; first match must win.
            let first_src = placements[0].0;
            placements[count - 1].0 = first_src;
            placements[count - 1].1 = [9999, 8888, 16, 16];
        }
        let idx = PlacementIndex::new(&placements, count.max(2));
        for &(src, _) in &placements {
            let expected = placements
                .iter()
                .find(|&&(old, _)| old == src)
                .map(|&(_, [nx, ny, _, _])| [nx, ny]);
            assert_eq!(idx.new_origin(src), expected, "count {count}, src {src:?}");
            for miss in [
                [src[0].wrapping_add(1), src[1], src[2], src[3]],
                [src[0], src[1].wrapping_add(1), src[2], src[3]],
                [src[0], src[1], src[2].wrapping_add(1), src[3]],
                [src[0], src[1], src[2], src[3].wrapping_add(1)],
            ] {
                let expect_miss = placements
                    .iter()
                    .find(|&&(old, _)| old == miss)
                    .map(|&(_, [nx, ny, _, _])| [nx, ny]);
                assert_eq!(idx.new_origin(miss), expect_miss);
            }
        }
        assert_eq!(idx.new_origin([u32::MAX, u32::MAX, 1, 1]), None);
    }
}

#[test]
fn remap_pending_matches_linear_for_small_and_large_batches() {
    let mut empty_page = ImagePage::new(64, 64, false);
    empty_page.remap_pending(&[([0, 0, 8, 8], [16, 16, 8, 8]); 16]);
    assert!(empty_page.pending.is_empty());
    assert!(empty_page.deferred_gpu_only_releases.is_empty());

    for count in [0, 1, 8, 9, 256, 320] {
        let mut placements: Vec<([u32; 4], [u32; 4])> = (0..count as u32)
            .map(|i| ([i * 16, (i % 7) * 32, 16, 24], [(count as u32 - i) * 8, i * 4, 16, 24]))
            .collect();
        if count >= 4 {
            let dup = placements[1].0;
            placements.push((dup, [7777, 6666, 16, 24]));
        }

        let mut page = ImagePage::new(1024, 1024, false);
        let mut ref_pending = Vec::new();
        let mut ref_deferred = Vec::new();
        for i in 0..(count as u32 + 4) {
            let slot = [i * 16, (i % 7) * 32, 16, 24];
            let (rx, ry) = if i % 6 == 0 {
                (slot[0].saturating_sub(2), slot[1].saturating_sub(3))
            } else {
                (slot[0] + 3, slot[1] + 5)
            };
            page.pending.push(patch_write([rx, ry, 4, 6], slot, Vec::new()));
            ref_pending.push([rx, ry, 4, 6, slot[0], slot[1], slot[2], slot[3]]);
            let uploaded = i % 2 == 0;
            page.deferred_gpu_only_releases.push(deferred_release(slot, uploaded));
            ref_deferred.push((slot, uploaded));
        }

        page.remap_pending(&placements);

        for (actual, orig) in page.pending.iter().zip(ref_pending) {
            let [mut px, mut py, pw, ph, mut sx, mut sy, sw, sh] = orig;
            if let Some(&([ox, oy, _, _], [nx, ny, _, _])) =
                placements.iter().find(|&&([ox, oy, ow, oh], _)| {
                    sx == ox && sy == oy && sw == ow && sh == oh
                })
            {
                px = px.saturating_sub(ox).saturating_add(nx);
                py = py.saturating_sub(oy).saturating_add(ny);
                sx = nx;
                sy = ny;
            }
            assert_eq!(
                [actual.x, actual.y, actual.w, actual.h, actual.slot_x, actual.slot_y, actual.slot_w, actual.slot_h],
                [px, py, pw, ph, sx, sy, sw, sh],
                "pending mismatch at count {count}",
            );
        }

        for (actual, (mut rect, uploaded)) in
            page.deferred_gpu_only_releases.iter().zip(ref_deferred)
        {
            if let Some(&(_, [nx, ny, _, _])) = placements.iter().find(|&&([ox, oy, ow, oh], _)| {
                rect[0] == ox && rect[1] == oy && rect[2] == ow && rect[3] == oh
            }) {
                rect[0] = nx;
                rect[1] = ny;
            }
            assert_eq!([actual.x, actual.y, actual.w, actual.h], rect, "deferred mismatch at count {count}");
            assert_eq!(actual.uploaded, uploaded);
        }
    }
}

#[test]
fn atlas_full_drain_and_readback_above_index_threshold() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);

    let old_px = make_pixels(8, 8, [10, 20, 30, 255]);
    let patch_only_px = make_pixels(8, 8, [40, 50, 60, 255]);
    let old_placed = atlas.place(&old_px, [8.0, 8.0]).expect("place old");
    let patch_only_placed = atlas.place(&patch_only_px, [8.0, 8.0]).expect("place patch-only");
    assert_eq!(old_placed.page, 0);
    assert_eq!(patch_only_placed.page, 0);
    atlas.drain_page_uploads(0, false, |_, _, _, _, _| {});

    let orphan_patch_rect = [patch_only_placed.rect[0], patch_only_placed.rect[1], 2, 2];
    atlas.pages[0].pending.push(patch_write(
        orphan_patch_rect,
        patch_only_placed.rect,
        [200, 10, 10, 255].repeat(4),
    ));

    let mut new_pixels = Vec::new();
    let mut new_rects = Vec::new();
    for i in 0..12_u8 {
        let px = make_pixels(8, 8, [100 + i, 50, 200 - i, 255]);
        let placed = atlas.place(&px, [8.0, 8.0]).expect("place new");
        assert_eq!(placed.page, 0);
        assert_eq!([placed.rect[2], placed.rect[3]], [8, 8]);
        new_rects.push(placed.rect);
        new_pixels.push(px);
    }

    let kept_patch_rect = [new_rects[0][0] + 1, new_rects[0][1] + 1, 2, 2];
    atlas.pages[0].pending.push(patch_write(
        kept_patch_rect,
        new_rects[0],
        [1, 2, 3, 255].repeat(4),
    ));
    assert!(atlas.pages[0].pending.len() > INDEX_THRESHOLD);

    let rgba = atlas.read_page_rgba(0);
    let page_w = atlas.pages[0].width as usize;
    let pixel_at = |x: u32, y: u32| -> [u8; 4] {
        let off = (y as usize * page_w + x as usize) * 4;
        [rgba[off], rgba[off + 1], rgba[off + 2], rgba[off + 3]]
    };
    assert_eq!(pixel_at(old_placed.rect[0], old_placed.rect[1]), [10, 20, 30, 255]);
    assert_eq!(
        pixel_at(patch_only_placed.rect[0], patch_only_placed.rect[1]),
        [40, 50, 60, 255],
        "patch without a pending full write must be skipped during readback",
    );
    assert_eq!(pixel_at(new_rects[0][0], new_rects[0][1]), [100, 50, 200, 255]);
    assert_eq!(pixel_at(kept_patch_rect[0], kept_patch_rect[1]), [1, 2, 3, 255]);
    assert_eq!(pixel_at(new_rects[11][0], new_rects[11][1]), [111, 50, 189, 255]);

    let mut uploads = Vec::new();
    atlas.drain_page_uploads(0, true, |x, y, w, h, _| uploads.push([x, y, w, h]));
    let count_of = |rect: [u32; 4]| uploads.iter().filter(|&&r| r == rect).count();
    assert_eq!(count_of(old_placed.rect), 1);
    assert_eq!(count_of(patch_only_placed.rect), 1);
    for &rect in &new_rects {
        assert_eq!(count_of(rect), 1, "pending full slot {rect:?} must not upload twice");
    }
    assert_eq!(count_of(kept_patch_rect), 1);
    assert_eq!(count_of(orphan_patch_rect), 0);
    assert_eq!(uploads.len(), 15);

    drop((old_px, patch_only_px, new_pixels));
}
