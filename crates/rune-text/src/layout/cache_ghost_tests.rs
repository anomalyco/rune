//! Unit tests for the `rune-text` layout cache recently-evicted `shape_key` ghost ring and
//! desktop `STALE_BYTES` / `IdleRest` / `ColdTrim` budgets.

use std::rc::Rc;

use super::super::{Cache, Entry, ShapeIndex};
use super::{SHAPE_GHOST_CAP, STALE_BYTES, ShapeGhostRing, evict_shared_slru};
use crate::{Ink, Layout, ParagraphLayout, TextStyle, TextSystem};

#[test]
fn shape_ghost_ring_is_bounded_and_releases_gauge_on_drop() {
    let mut ring = ShapeGhostRing::default();
    // Shape key 0 (unkeyed runs) is ignored.
    ring.push(0);
    assert_eq!(ring.len(), 0);
    assert!(!ring.contains(0));

    // Fill past SHAPE_GHOST_CAP (4,096): oldest entries overwrite in FIFO ring order with zero growth.
    for k in 1..=(SHAPE_GHOST_CAP as u64 + 128) {
        ring.push(k);
    }
    assert_eq!(ring.len(), SHAPE_GHOST_CAP);
    assert!(!ring.contains(1), "oldest ghost key must be evicted past 4,096 cap");
    assert!(!ring.contains(128));
    assert!(ring.contains(129), "newest 4,096 ghost keys stay tracked");
    assert!(ring.contains(SHAPE_GHOST_CAP as u64 + 128));
    assert!(ring.gauge_bytes() > 0);
}

#[test]
fn ghost_ring_promotes_reshaped_keys_after_probationary_eviction_and_clears_on_rest_and_cold_trim() {
    let mut layouts: Cache<Rc<Layout<Ink>>> = Cache::default();
    let mut paragraphs: Cache<Rc<ParagraphLayout>> = Cache::default();
    let mut shapes = ShapeIndex::default();
    let mut layout_ids = crate::layout::id::LayoutIds::default();

    // Budget holds ~8 entries of 100 bytes text (5,280 B each -> 80% prot ~= 6, 20% prob ~= 2).
    let unit = Entry::new(Rc::new(Layout::<Ink>::default()), 0, 100, 1).cost as usize;
    // Seed 6 promoted warm entries (keys 1..=6, shapes 101..=106) occupying the ~80% protected cap.
    for k in 1..=6u64 {
        let mut e = Entry::new(Rc::new(Layout::default()), 0, 100, 100 + k);
        e.touch(1);
        layouts.insert(k, e);
        shapes.insert(100 + k, k);
    }
    // Insert 5 probationary cyclic-tab entries (keys 10..=14, shapes 210..=214) across commits 2..=6.
    // Probationary only has ~2 slots, so oldest probationary keys (10, 11, 12) evict into ghost ring.
    for i in 0..5u64 {
        let k = 10 + i;
        let shape = 200 + k;
        layouts.insert(k, Entry::new(Rc::new(Layout::default()), 2 + i as u32, 100, shape));
        shapes.insert(shape, k);
    }
    let budget = 8 * unit + layouts.map_bytes() + paragraphs.map_bytes();
    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, &mut layout_ids, 8, budget, None, true);

    assert!(!layouts.contains_key(&10), "oldest probationary key evicted under 20% probationary cap");
    assert!(layouts.ghost_len() >= 3, "evicted probationary shape keys recorded in ghost ring");
    assert!(layouts.ghost_gauge_bytes() > 0);

    // Re-shaping evicted key 10 (shape 210) inserts directly with PROMOTED_BIT = 1.
    layouts.insert(10, Entry::new(Rc::new(Layout::default()), 8, 100, 210));
    let promoted = layouts.get(&10).expect("re-shaped entry inserted");
    assert!(
        promoted.is_promoted(),
        "re-shaped layout whose shape_key was recently evicted must promote directly (PROMOTED_BIT = 1)",
    );

    // A brand-new unseen shape key still enters probationary (PROMOTED_BIT = 0).
    layouts.insert(99, Entry::new(Rc::new(Layout::default()), 8, 100, 999));
    assert!(!layouts.get(&99).unwrap().is_promoted());

    // ColdTrim (`recycle = false`) clears the ghost ring immediately.
    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, &mut layout_ids, 9, budget, None, false);
    assert_eq!(layouts.ghost_len(), 0, "ColdTrim (recycle=false) must clear ghost ring");
    assert_eq!(layouts.ghost_gauge_bytes(), 0);
}

#[test]
fn text_system_rest_and_cold_trim_clear_ghost_ring_and_preserve_target_budgets() {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert_eq!((STALE_BYTES, super::COLD_TRIM_STALE_BYTES), (16 << 20, 512 << 10));
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert_eq!(STALE_BYTES, 384 << 10);

    let mut text = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0);
    let pad = "a".repeat(440);
    let unit = Entry::new(Rc::new(Layout::<Ink>::default()), 0, 460, 1).cost as usize;
    let overflow_count = (STALE_BYTES / unit + 32) as u64;

    // Shape one real text layout in commit 0, then overflow STALE_BYTES in commit 1 and advance
    // one more commit so the overflow batch enters stale SLRU and evicts the older `victim` into
    // `text.layouts.ghost`.
    let victim = format!("victim-tab-line {pad}");
    let _ = text.layout_rich(&victim, &[], style, 1.0, Some(640.0));
    text.end_commit();
    let victim_key = *text.layouts.keys().next().expect("victim cached");

    let g = text.generation;
    for i in 0..overflow_count {
        text.layouts.insert(
            0x10_0000 + i,
            Entry::new(Rc::new(Layout::default()), g, 460, 0x20_0000 + i),
        );
    }
    text.end_commit();
    text.end_commit();
    assert!(!text.layouts.contains_key(&victim_key), "victim evicted past STALE_BYTES");
    assert!(text.layouts.ghost_len() > 0, "SLRU eviction populates TextSystem layout ghost ring");

    // Re-shaping `victim` via real `TextSystem::layout_rich` hits the ghost ring and sets PROMOTED_BIT = 1.
    let _ = text.layout_rich(&victim, &[], style, 1.0, Some(640.0));
    assert!(
        text.layouts.get(&victim_key).expect("victim re-cached").is_promoted(),
        "re-shaping recently evicted layout via TextSystem::layout_rich must set PROMOTED_BIT = 1",
    );

    // IdleRest (`TextSystem::rest`) clears both stale layouts and the ghost ring cleanly.
    text.end_commit();
    text.end_commit();
    text.rest();
    assert_eq!(text.layouts.len(), 0, "IdleRest evicts all stale layouts to 0");
    assert_eq!(text.layouts.ghost_len(), 0, "IdleRest clears ghost ring to 0");
    assert_eq!(text.layouts.ghost_gauge_bytes(), 0);

    // ColdTrim (`TextSystem::trim_after_view_close`) also clears the ghost ring and enforces 512 KiB floor.
    let g2 = text.generation;
    for i in 0..overflow_count {
        text.layouts.insert(
            0x30_0000 + i,
            Entry::new(Rc::new(Layout::default()), g2, 460, 0x40_0000 + i),
        );
    }
    text.end_commit();
    text.end_commit();
    assert!(text.layouts.ghost_len() > 0);
    text.trim_after_view_close();
    assert_eq!(text.layouts.ghost_len(), 0, "ColdTrim clears ghost ring to 0");
    assert_eq!(text.layouts.ghost_gauge_bytes(), 0);
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert!(
        text.layouts.heap_bytes() <= super::COLD_TRIM_STALE_BYTES,
        "ColdTrim enforces 512 KiB floor (got {})",
        text.layouts.heap_bytes(),
    );
}
