use std::collections::HashMap;

use super::*;

fn icon(side: u32, tag: usize) -> Pixels {
    let px = Pixels::new();
    px.set(side, side, [tag as u8, (tag >> 8) as u8, 7, 255].repeat((side * side) as usize));
    px
}

fn wide(tag: usize) -> Pixels {
    let px = Pixels::new();
    px.set(1100, 8, [tag as u8, 9, 9, 255].repeat(1100 * 8));
    px
}

/// Every page's `live_slots` matches the table, and no two slots on a page overlap.
fn check(atlas: &ImageAtlas) {
    atlas.slots.check_live_slots(&atlas.pages);
    let mut by_page: HashMap<usize, Vec<[u32; 4]>> = HashMap::new();
    for s in atlas.slots.values() {
        by_page.entry(s.page).or_default().push([s.x, s.y, s.x + s.w, s.y + s.h]);
    }
    for (page, mut rects) in by_page {
        rects.sort_unstable_by_key(|r| (r[1], r[0]));
        for (i, a) in rects.iter().enumerate() {
            for b in rects[i + 1..].iter().take_while(|b| b[1] < a[3]) {
                assert!(a[2] <= b[0] || b[2] <= a[0], "page {page}: {a:?} overlaps {b:?}");
            }
        }
    }
}

fn slot_page(atlas: &ImageAtlas, px: &Pixels) -> usize {
    atlas.slots.get(&(px.id, 0)).expect("slot").page
}

#[test]
fn live_slots_stay_exact_through_every_slot_change() {
    let mut atlas = ImageAtlas::default();
    let (a, b, c) = (icon(32, 1), icon(32, 2), icon(48, 3));
    for px in [&a, &b, &c] {
        atlas.place(px, [48.0; 2]).unwrap();
    }
    check(&atlas);
    assert_eq!(atlas.pages[0].live_slots, 3);

    // Resized after it was drawn this frame: the old rect waits for the frame, the slot moves now.
    a.set(40, 40, [1, 2, 3, 255].repeat(40 * 40));
    atlas.place(&a, [40.0; 2]).unwrap();
    assert_eq!(atlas.deferred_this_frame.len(), 1);
    check(&atlas);
    atlas.end_frame();
    check(&atlas);

    // Resized before it's drawn this frame: freed at once. A dropped image goes at the frame's end.
    b.set(20, 20, [4, 5, 6, 255].repeat(20 * 20));
    atlas.place(&b, [20.0; 2]).unwrap();
    atlas.place(&a, [40.0; 2]).unwrap();
    check(&atlas);
    drop(c);
    atlas.end_frame();
    check(&atlas);
    assert_eq!((atlas.slots.len(), atlas.pages[0].live_slots), (2, 2));

    // Rest forgets what the last frame didn't draw; clear forgets everything.
    atlas.place(&a, [40.0; 2]).unwrap();
    atlas.end_frame();
    atlas.rest();
    check(&atlas);
    assert_eq!((atlas.slots.len(), atlas.pages[0].live_slots), (1, 1));
    assert!(atlas.clear());
    check(&atlas);
    assert!(atlas.pages.is_empty() && atlas.slots.is_empty());

    // Under IMAGE_ATLAS_MAX_PAGES, a full undrawn page stays warm while the next icon grows onto a
    // fresh page; once at IMAGE_ATLAS_MAX_PAGES, an idle shelf page starts over in one go.
    let full: Vec<Pixels> = (0..IMAGE_ATLAS_MAX_SLOTS).map(|i| icon(64, 100 + i)).collect();
    for px in &full[..256] {
        atlas.place(px, [64.0; 2]).unwrap();
    }
    atlas.end_frame();
    atlas.end_frame();
    assert_eq!((atlas.pages.len(), atlas.pages[0].live_slots), (1, 256));
    check(&atlas);
    assert_eq!(atlas.place(&full[256], [64.0; 2]).unwrap().page, 1);
    assert_eq!((atlas.pages.len(), atlas.pages[0].live_slots, atlas.pages[1].live_slots), (2, 256, 1));
    check(&atlas);
    for px in &full[257..] {
        atlas.place(px, [64.0; 2]).unwrap();
    }
    atlas.end_frame();
    atlas.end_frame();
    assert_eq!((atlas.pages.len(), atlas.pages[0].live_slots), (IMAGE_ATLAS_MAX_PAGES, 256));
    check(&atlas);
    assert_eq!(atlas.place(&icon(64, 9999), [64.0; 2]).unwrap().page, 0);
    assert_eq!(
        (atlas.slots.len(), atlas.pages[0].live_slots),
        (IMAGE_ATLAS_MAX_SLOTS - 255, 1),
    );
    check(&atlas);

    // A slot on a page past the bound relocates once an earlier page frees up.
    assert!(atlas.clear());
    let big: Vec<Pixels> = (0..=IMAGE_ATLAS_MAX_PAGES).map(wide).collect();
    for px in &big {
        atlas.place(px, [1100.0, 8.0]).unwrap();
    }
    assert_eq!(atlas.pages.len(), IMAGE_ATLAS_MAX_PAGES + 1);
    atlas.end_frame();
    check(&atlas);
    for px in &big[1..] {
        atlas.place(px, [1100.0, 8.0]).unwrap();
    }
    atlas.end_frame();
    check(&atlas);
    assert!(!atlas.pages[0].is_active());
    let last = &big[IMAGE_ATLAS_MAX_PAGES];
    assert_eq!(atlas.place(last, [1100.0, 8.0]).unwrap().page, 0, "relocated onto the freed page");
    check(&atlas);
    for px in &big[1..IMAGE_ATLAS_MAX_PAGES] {
        atlas.place(px, [1100.0, 8.0]).unwrap();
    }
    atlas.end_frame();
    check(&atlas);
    assert_eq!(atlas.pages.len(), IMAGE_ATLAS_MAX_PAGES);
}

/// A full atlas (`IMAGE_ATLAS_MAX_SLOTS` icons on `IMAGE_ATLAS_MAX_PAGES` pages) evicts, spills,
/// bounds and relocates as before, scanning its slot table a bounded number of times per call.
#[test]
fn full_atlas_evicts_and_bounds_with_linear_slot_scans() {
    let n = IMAGE_ATLAS_MAX_SLOTS;
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let a: Vec<Pixels> = (0..n).map(|i| icon(64, i)).collect();
    for px in &a {
        atlas.place(px, [64.0; 2]).unwrap();
    }
    atlas.end_frame();
    assert_eq!((atlas.slots.len(), atlas.pages.len()), (n, IMAGE_ATLAS_MAX_PAGES));
    check(&atlas);

    // Draw one icon per page: every page stays shown and keeps its other, now unshown, icons.
    let mut seen = [false; IMAGE_ATLAS_MAX_PAGES];
    let pins: Vec<&Pixels> = a.iter().filter(|px| !std::mem::replace(&mut seen[slot_page(&atlas, px)], true)).collect();
    assert_eq!(pins.len(), IMAGE_ATLAS_MAX_PAGES);
    for px in &pins {
        atlas.place(px, [64.0; 2]).unwrap();
    }
    atlas.end_frame();
    assert_eq!(atlas.slots.len(), n);

    // Each new icon evicts one unshown icon in place of a scan of the table per candidate.
    let b: Vec<Pixels> = (0..64).map(|i| icon(64, n + i)).collect();
    for px in &pins {
        atlas.place(px, [64.0; 2]).unwrap();
    }
    for px in &b {
        let before = atlas.slots.visits();
        assert!(atlas.place(px, [64.0; 2]).unwrap().page < IMAGE_ATLAS_MAX_PAGES);
        let visits = atlas.slots.visits() - before;
        assert!(visits <= 3 * n, "placing into a full atlas visited {visits} slots");
    }
    assert_eq!((atlas.slots.len(), atlas.pages.len()), (n, IMAGE_ATLAS_MAX_PAGES));
    assert!(pins.iter().all(|px| atlas.has_slot(px, 0)), "drawn icons are never evicted");
    check(&atlas);
    let before = atlas.slots.visits();
    atlas.end_frame();
    assert!(atlas.slots.visits() - before <= 4 * n);
    check(&atlas);

    // Draw everything, so the next frame's icons can't evict any and spill onto new pages.
    let held: Vec<&Pixels> = a.iter().chain(&b).filter(|px| atlas.has_slot(px, 0)).collect();
    for px in &held {
        atlas.place(px, [64.0; 2]).unwrap();
    }
    atlas.end_frame();
    let c: Vec<Pixels> = (0..512).map(|i| icon(64, 2 * n + i)).collect();
    for px in &c {
        let before = atlas.slots.visits();
        atlas.place(px, [64.0; 2]).unwrap();
        assert!(atlas.slots.visits() - before <= 3 * (n + c.len()));
    }
    assert_eq!((atlas.slots.len(), atlas.pages.len()), (n + c.len(), IMAGE_ATLAS_MAX_PAGES + 2));
    check(&atlas);

    // The frame's end evicts the oldest undrawn icons until every bound holds again.
    let before = atlas.slots.visits();
    atlas.end_frame();
    let visits = atlas.slots.visits() - before;
    assert!(visits <= 4 * (n + c.len()), "end_frame over the bounds visited {visits} slots");
    check(&atlas);
    assert!(atlas.slots.len() <= IMAGE_ATLAS_MAX_SLOTS);
    assert!(atlas.active_pages() <= IMAGE_ATLAS_MAX_PAGES);
    assert!(atlas.total_bytes() <= IMAGE_ATLAS_MAX_BYTES);
    assert!(c.iter().all(|px| atlas.has_slot(px, 0)), "this frame's icons all stay");

    // Drawn again, the spilled icons move back under the page bound.
    for px in &c {
        atlas.place(px, [64.0; 2]).unwrap();
    }
    check(&atlas);
    atlas.end_frame();
    check(&atlas);
    assert!(c.iter().all(|px| slot_page(&atlas, px) < IMAGE_ATLAS_MAX_PAGES));
    assert!(atlas.pages.len() <= IMAGE_ATLAS_MAX_PAGES);
    atlas.rest();
    check(&atlas);
    assert_eq!(atlas.slots.len(), c.len());
}
