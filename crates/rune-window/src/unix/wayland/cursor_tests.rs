//! Compositor-free unit tests for `LruCursorBufferCache` and `CursorBufferCache`.

use std::cell::Cell;
use std::rc::Rc;

use crate::cursor::CursorIcon;
use crate::platform::wayland::WaylandCursorPlan;

use super::{CursorBufferCache, CursorBufferKey, LruCursorBufferCache, MAX_CACHED_CURSOR_BUFFERS};

#[derive(Debug)]
struct Tracked {
    id: u32,
    drops: Rc<Cell<usize>>,
}

impl Drop for Tracked {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

fn tracked(id: u32) -> (Tracked, Rc<Cell<usize>>) {
    let drops = Rc::new(Cell::new(0));
    (Tracked { id, drops: Rc::clone(&drops) }, drops)
}

#[test]
fn lru_hit_miss_and_eight_slot_cap() {
    assert_eq!(MAX_CACHED_CURSOR_BUFFERS, 8);
    let mut cache: LruCursorBufferCache<u32, Tracked> = LruCursorBufferCache::new();
    assert!(cache.icons.is_empty());
    assert_eq!(cache.icons.capacity(), 0);
    assert!(cache.custom.is_none());
    assert_eq!(cache.active_icon, None);
    assert!(cache.activate_icon(0).is_none());

    let mut drops = Vec::new();
    for i in 0..8u32 {
        let (buf, d) = tracked(i);
        cache.insert_icon(i, buf);
        drops.push(d);
    }
    assert_eq!(cache.icons.len(), 8);
    assert_eq!(cache.active_icon, Some(7));
    assert!(cache.activate_icon(99).is_none());

    // Refresh slot 0 so slot 1 becomes the least-recently-used eviction target.
    assert_eq!(cache.activate_icon(0).map(|t| t.id), Some(0));
    assert_eq!(cache.active_icon, Some(0));

    let (buf8, d8) = tracked(8);
    cache.insert_icon(8, buf8);
    assert_eq!(cache.icons.len(), 8);
    assert_eq!(cache.active_icon, Some(8));
    assert_eq!(drops[1].get(), 1);
    assert!(cache.activate_icon(1).is_none());
    for i in [0, 2, 3, 4, 5, 6, 7] {
        assert_eq!(drops[i].get(), 0, "slot {i} should stay cached");
        assert_eq!(cache.activate_icon(i as u32).map(|t| t.id), Some(i as u32));
    }
    assert_eq!(d8.get(), 0);
    assert_eq!(cache.activate_icon(8).map(|t| t.id), Some(8));
}

#[test]
fn insert_icon_never_evicts_active_slot_even_if_oldest() {
    let mut cache: LruCursorBufferCache<u32, Tracked> = LruCursorBufferCache::new();
    let mut drops = Vec::new();
    for i in 0..8u32 {
        let (buf, d) = tracked(i);
        cache.insert_icon(i, buf);
        drops.push(d);
    }

    // Pin slot 0 as active without bumping its `last_used` tick (1 < 2 < ... < 8).
    cache.active_icon = Some(0);
    let (buf8, _d8) = tracked(8);
    cache.insert_icon(8, buf8);

    assert_eq!(cache.icons.len(), 8);
    assert_eq!(drops[0].get(), 0, "active slot must not be evicted");
    assert_eq!(drops[1].get(), 1, "oldest non-active slot should be evicted");
    assert_eq!(cache.active_icon, Some(8));
    assert_eq!(cache.activate_icon(0).map(|t| t.id), Some(0));
}

#[test]
fn reinsert_existing_icon_replaces_buffer_without_growing() {
    let mut cache: LruCursorBufferCache<u32, Tracked> = LruCursorBufferCache::new();
    let mut drops = Vec::new();
    for i in 0..8u32 {
        let (buf, d) = tracked(i);
        cache.insert_icon(i, buf);
        drops.push(d);
    }

    let (replacement, d_new) = tracked(300);
    cache.insert_icon(3, replacement);
    assert_eq!(cache.icons.len(), 8);
    assert_eq!(cache.active_icon, Some(3));
    assert_eq!(drops[3].get(), 1);
    assert_eq!(d_new.get(), 0);
    for (i, d) in drops.iter().enumerate() {
        if i != 3 {
            assert_eq!(d.get(), 0, "peer slot {i} must not be evicted on replace");
        }
    }
    assert_eq!(cache.activate_icon(3).map(|t| t.id), Some(300));
}

#[test]
fn custom_cursor_survives_until_post_commit_clear_and_keeps_icon_pool() {
    let mut cache: LruCursorBufferCache<u32, Tracked> = LruCursorBufferCache::new();
    let (icon0, d_icon0) = tracked(0);
    cache.insert_icon(0, icon0);

    let (custom1, d_custom1) = tracked(100);
    cache.set_custom(custom1);
    assert!(cache.custom.is_some());
    assert_eq!(cache.active_icon, None);
    assert_eq!(d_icon0.get(), 0);

    let (custom2, d_custom2) = tracked(101);
    cache.set_custom(custom2);
    assert_eq!(d_custom1.get(), 1);
    assert_eq!(d_custom2.get(), 0);

    // Activating a pooled icon keeps the previous custom cursor alive until `clear_custom`.
    assert_eq!(cache.activate_icon(0).map(|t| t.id), Some(0));
    assert_eq!(d_custom2.get(), 0);
    cache.clear_custom();
    assert_eq!(d_custom2.get(), 1);
    assert!(cache.custom.is_none());

    // Inserting a newly uploaded icon drops any previous custom cursor immediately.
    let (custom3, d_custom3) = tracked(102);
    cache.set_custom(custom3);
    let (icon1, d_icon1) = tracked(1);
    cache.insert_icon(1, icon1);
    assert_eq!(d_custom3.get(), 1);
    assert_eq!(d_icon0.get(), 0);
    assert_eq!(d_icon1.get(), 0);
    assert_eq!(cache.active_icon, Some(1));
}

#[test]
fn clear_drops_custom_and_pooled_icons_and_releases_capacity() {
    let mut cache: LruCursorBufferCache<u32, Tracked> = LruCursorBufferCache::new();
    let mut drops = Vec::new();
    for i in 0..8u32 {
        let (buf, d) = tracked(i);
        cache.insert_icon(i, buf);
        drops.push(d);
    }
    let (custom, d_custom) = tracked(99);
    cache.set_custom(custom);
    assert!(cache.icons.capacity() >= 8);

    cache.clear();
    assert!(cache.icons.is_empty());
    assert_eq!(cache.icons.capacity(), 0);
    assert!(cache.custom.is_none());
    assert_eq!(cache.active_icon, None);
    assert_eq!(d_custom.get(), 1);
    for (i, d) in drops.iter().enumerate() {
        assert_eq!(d.get(), 1, "slot {i} should be dropped on clear");
    }

    cache.clear();
    assert_eq!(cache.icons.capacity(), 0);
}

#[test]
fn cursor_buffer_key_distinguishes_icon_scale_and_plan() {
    let plan_1x = WaylandCursorPlan {
        buffer_width: 24,
        buffer_height: 24,
        buffer_scale: 1,
        viewport_destination: None,
        hotspot_x: 4,
        hotspot_y: 4,
    };
    let plan_hotspot = WaylandCursorPlan { hotspot_x: 8, ..plan_1x };
    let k_default: CursorBufferKey = (CursorIcon::Default, 1, plan_1x);
    let k_pointer: CursorBufferKey = (CursorIcon::Pointer, 1, plan_1x);
    let k_scale2: CursorBufferKey = (CursorIcon::Default, 2, plan_1x);
    let k_hotspot: CursorBufferKey = (CursorIcon::Default, 1, plan_hotspot);

    let mut cache: LruCursorBufferCache<CursorBufferKey, u32> = LruCursorBufferCache::default();
    cache.insert_icon(k_default, 1);
    cache.insert_icon(k_pointer, 2);
    cache.insert_icon(k_scale2, 3);
    cache.insert_icon(k_hotspot, 4);
    assert_eq!(cache.icons.len(), 4);
    assert_eq!(cache.activate_icon(k_default), Some(&1));
    assert_eq!(cache.activate_icon(k_pointer), Some(&2));
    assert_eq!(cache.activate_icon(k_scale2), Some(&3));
    assert_eq!(cache.activate_icon(k_hotspot), Some(&4));

    // Confirm `CursorBufferCache` defaults without `ShmBuffer: Default`.
    let mut shm_cache = CursorBufferCache::default();
    assert!(shm_cache.activate_icon(k_default).is_none());
    shm_cache.clear();
}
