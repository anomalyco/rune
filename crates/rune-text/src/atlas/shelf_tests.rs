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
    atlas.touch(0, 4600 * small.texels()); // replay of a page-only cached run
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
fn only_overflow_and_idle_secondary_pages_are_evictable() {
    let mut atlas = Atlas::new();
    for id in 1..=3 {
        reserve(&mut atlas, id, 1500);
    }
    assert!(!Atlas::gpu_page_evictable(None, 1));
    assert!(Atlas::gpu_page_evictable(None, 2));
    assert!(Atlas::gpu_page_evictable(Some(&atlas), 2));
    atlas.begin_frame(0);
    assert!(!Atlas::gpu_page_evictable(Some(&atlas), 1)); // last frame
    atlas.begin_frame(0);
    assert!(!Atlas::gpu_page_evictable(Some(&atlas), 0));
    assert!(Atlas::gpu_page_evictable(Some(&atlas), 1));
    atlas.begin_frame(1 << 1);
    assert!(!Atlas::gpu_page_evictable(Some(&atlas), 1));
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
