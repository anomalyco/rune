use super::*;
use crate::atlas::fill::Fill;

fn reserve(atlas: &mut Atlas, id: u32, side: u32) -> AtlasGlyph {
    let key = GlyphKey::new(1, 0, id, 16f32.to_bits(), 0, 0, 0, 0, 0, 0, false);
    let fill = Fill {
        record: id,
        hint: 0,
        scale: 1.0,
        radius: 0.0,
        pen: [0.0; 2],
        coverage: 0,
    };
    atlas.reserve(key, side, side, 0, 0, fill).unwrap()
}

#[test]
fn repeated_masks_do_not_keep_an_overflow_page_alive() {
    let mut atlas = Atlas::new();
    let small = reserve(&mut atlas, 1, 24);
    for id in 2..=4 {
        reserve(&mut atlas, id, 1500);
    }
    atlas.begin_frame(0);
    assert_eq!(atlas.page_count(), 3);
    for _ in 0..4600 {
        atlas.touch_mask(small);
    }
    assert_eq!(atlas.shelf(0).live_texels, small.texels());
    assert!(atlas.shelf(0).used == Use::ThisFrame);
    atlas.begin_frame(0);
    assert_eq!(atlas.page_count(), MAX_STEADY_PAGES);
}

#[test]
fn equal_size_slots_count_separately_and_only_live_evictions_reduce_area() {
    let mut atlas = Atlas::new();
    let a = atlas.put(16, 16, &[1; 256], 0, 0).unwrap();
    let b = reserve(&mut atlas, 2, 16);
    atlas.touch_mask(a);
    atlas.touch_mask(b);
    assert_eq!(atlas.shelf(0).live_texels, 512);

    atlas.take_fills();
    *atlas.map.values_mut().next().unwrap() = Residency::GpuMask(b);
    atlas.begin_frame(0);
    assert_eq!(atlas.shelf(0).live_texels, 0);
    atlas.touch_mask(a);
    atlas.rows_uploaded(0, (0, 32));
    assert_eq!(atlas.shelf(0).live_texels, 256);
    let c = reserve(&mut atlas, 3, 16);
    atlas.take_fills();
    *atlas.map.values_mut().next().unwrap() = Residency::GpuMask(c);
    assert_eq!(atlas.shelf(0).live_texels, 512);
    atlas.rows_uploaded(0, (0, 32));
    assert_eq!(atlas.shelf(0).live_texels, 256);

    atlas.evict_page(0);
    reserve(&mut atlas, 3, 16);
    assert_eq!(atlas.shelf(0).live_texels, 256);
}

#[test]
fn dense_quad_replay_keeps_three_pages_without_counting_duplicates_past_capacity() {
    let mut ts = TextSystem::default();
    let side = 1500;
    for id in 1..=3 {
        reserve(&mut ts.atlas, id, side);
    }
    let resets = ts.atlas.resets();
    for _ in 0..6 {
        ts.begin_frame();
        assert_eq!(ts.atlas.page_count(), 3);
        assert_eq!(ts.atlas.resets(), resets);
        for page in 0..3 {
            // Cached text, grids and retained paint replay page totals without slot IDs.
            ts.touch_quad(page, side * side);
            ts.touch_quad(page, side * side);
            assert_eq!(ts.atlas.shelf(usize::from(page)).live_texels, side * side);
        }
    }
    ts.begin_frame();
    ts.begin_frame();
    assert_eq!(ts.atlas.page_count(), MAX_STEADY_PAGES);
}

#[test]
fn replayed_instances_on_a_sparse_page_cannot_inflate_its_budget() {
    let mut atlas = Atlas::new();
    let glyph = reserve(&mut atlas, 1, 24);
    atlas.begin_frame(0);
    atlas.touch(0, u32::MAX);
    atlas.touch(0, glyph.texels());
    atlas.touch_mask(glyph);
    assert_eq!(atlas.shelf(0).live_texels, glyph.texels());
}

#[test]
fn only_idle_unpinned_secondary_pages_are_evictable() {
    let mut atlas = Atlas::new();
    for id in 1..=3 {
        reserve(&mut atlas, id, 1500);
    }
    assert!(!atlas.gpu_page_evictable(2)); // active overflow
    atlas.begin_frame(0);
    assert!(!atlas.gpu_page_evictable(1)); // last frame
    atlas.touch(0, 1500 * 1500);
    atlas.begin_frame(0);
    assert!(atlas.gpu_page_evictable(1));
    assert!(atlas.gpu_page_evictable(2));
    atlas.touch(2, 1500 * 1500);
    assert!(!atlas.gpu_page_evictable(2));
    atlas.begin_frame_with_pins(1 << 2, false);
    assert!(!atlas.gpu_page_evictable(2));
    atlas.begin_frame_with_pins(1 << 2, false);
    assert!(!atlas.gpu_page_evictable(2)); // pinned without a draw
    assert!(!atlas.gpu_page_evictable(0));
    atlas.begin_frame(0);
    assert_eq!(atlas.page_count(), MAX_STEADY_PAGES);
    assert!(atlas.gpu_page_evictable(2)); // stale GPU page
}

#[test]
fn direct_and_cached_layouts_share_slot_accounting() {
    let mut ts = TextSystem::default();
    let l = ts.layout_rich("AAAA", &[], TextStyle::new(20.0, 400.0), 1.0, None);
    let mut out = Vec::new();
    ts.begin_frame();
    ts.glyphs_for_layout(&l, 1.0, [0.0; 2], false, &mut out);
    assert!(!out.is_empty());
    let area = ts.atlas.shelf(0).live_texels;
    assert!(area > 0);
    for _ in 0..2 {
        ts.glyphs_in_lines_cached(&l, 0..l.len(), [0.0; 2], 1.0, false, &mut out);
        assert_eq!(ts.atlas.shelf(0).live_texels, area);
        ts.begin_frame();
    }
}
