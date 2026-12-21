use std::collections::HashSet;
use std::rc::Rc;

use crate::{Alignment, BrokenParagraph, TextStyle, TextSystem};

const MULTI_WIDTH_PARA: &str = "These words wrap across several lines at every width from narrow to wide, exercising multi-width flex and grid layout passes cleanly.";

#[test]
fn spare_width_ring_reuses_32_distinct_widths_in_place_across_commits() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Commit 0: populate 32 distinct wrapping widths of the same shape_key (centered alignment
    // bypasses break-width interval coalescing so all 32 ring slots stay distinct).
    let mut ptrs0: HashSet<*const BrokenParagraph> = HashSet::with_capacity(32);
    for i in 0..32usize {
        let w = 100.0 + (i as f32) * 3.0;
        let l = text.layout_aligned(MULTI_WIDTH_PARA, &[], style, 1.0, Some(w), Alignment::Center);
        assert!(l.len() > 1, "width {w} must wrap onto multiple lines");
        ptrs0.insert(Rc::as_ptr(&l));
    }
    assert_eq!(ptrs0.len(), 32);
    assert_eq!(text.shaped, 1);
    assert_eq!(text.cached_layout_count(), 32);
    text.end_commit();

    // Subsequent commits with 32 fresh widths must reuse every single Rc in place (0 clones, 0 shapes).
    for commit in 1..=3usize {
        let mut ptrs: HashSet<*const BrokenParagraph> = HashSet::with_capacity(32);
        for i in 0..32usize {
            let w = 100.5 + (commit as f32) * 0.25 + (i as f32) * 3.0;
            let l = text.layout_aligned(MULTI_WIDTH_PARA, &[], style, 1.0, Some(w), Alignment::Center);
            assert!(l.len() > 1, "commit {commit} width {w} must wrap");
            let ptr = Rc::as_ptr(&l);
            assert!(
                ptrs0.contains(&ptr),
                "commit {commit} width {i} ({w}) cloned instead of reusing a prior-commit Rc in place"
            );
            ptrs.insert(ptr);
        }
        assert_eq!(ptrs, ptrs0, "commit {commit} must reuse all 32 buffers with zero duplicates");
        assert_eq!(text.shaped, 1, "commit {commit} must not re-shape");
        assert_eq!(
            text.cached_layout_count(),
            32,
            "commit {commit} must keep cache size at 32"
        );
        assert_eq!(
            text.layouts.gauge_bytes(),
            text.layouts.total_bytes() as usize + text.layouts.map_bytes(),
            "commit {commit} LAYOUTS_GAUGE must stay exact"
        );
        text.end_commit();
    }
}

#[test]
fn spare_width_ring_never_steals_pinned_entries_and_reuses_remaining_unpinned() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Commit 0: create 32 distinct widths (centered to bypass interval coalescing), pinning 4.
    let mut pinned: Vec<(Rc<BrokenParagraph>, Option<crate::LayoutId>, usize)> = Vec::new();
    let mut pinned_ptrs: HashSet<*const BrokenParagraph> = HashSet::new();
    let mut unpinned_ptrs: HashSet<*const BrokenParagraph> = HashSet::new();
    for i in 0..32usize {
        let w = 100.0 + (i as f32) * 3.0;
        let l = text.layout_aligned(MULTI_WIDTH_PARA, &[], style, 1.0, Some(w), Alignment::Center);
        assert!(l.len() > 1);
        if matches!(i, 0 | 5 | 15 | 31) {
            pinned_ptrs.insert(Rc::as_ptr(&l));
            let id = text.layout_id(&l);
            let lines = l.len();
            pinned.push((l, id, lines));
        } else {
            unpinned_ptrs.insert(Rc::as_ptr(&l));
        }
    }
    assert_eq!(pinned.len(), 4);
    assert_eq!(unpinned_ptrs.len(), 28);
    text.end_commit();

    // Commit 1: 32 new widths must never steal any pinned entry and must reuse all 28 unpinned entries.
    let mut reused = 0usize;
    for i in 0..32usize {
        let w = 101.0 + (i as f32) * 3.0;
        let l = text.layout_aligned(MULTI_WIDTH_PARA, &[], style, 1.0, Some(w), Alignment::Center);
        let ptr = Rc::as_ptr(&l);
        assert!(!pinned_ptrs.contains(&ptr), "pinned layout must never be stolen");
        if unpinned_ptrs.remove(&ptr) {
            reused += 1;
        }
    }
    assert_eq!(reused, 28, "all 28 unpinned prior-commit widths must be reused in place");
    assert!(unpinned_ptrs.is_empty());
    assert_eq!(text.shaped, 1);
    assert_eq!(text.cached_layout_count(), 36);

    for (rc, orig_id, orig_lines) in &pinned {
        assert_eq!(text.layout_id(rc), *orig_id, "pinned LayoutId must stay intact");
        assert_eq!(rc.len(), *orig_lines, "pinned line count must stay intact");
    }
}

#[test]
fn spare_width_ring_deduplicates_keys_and_drops_hints_on_rest() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Duplicate remember_width calls must not consume extra ways in the 32-way set.
    let shape = 0x1234_5678_9abc_def0u64;
    for i in 1..=32u64 {
        text.layouts.remember_width(shape, i);
    }
    for _ in 0..64 {
        text.layouts.remember_width(shape, 1);
    }
    assert!(text.layouts.has_hints());

    // Verify all 32 distinct keys remain present in the set after duplicate inserts.
    let hints = text.layouts.hints.as_ref().expect("hints allocated");
    let set = (shape as usize) & (super::ALTERNATE_SETS - 1);
    let base = set * super::ALTERNATE_WAYS;
    let ways = &hints.alternate[base..base + super::ALTERNATE_WAYS];
    for i in 1..=32u64 {
        assert!(
            ways.contains(&(shape, i)),
            "duplicate remember_width must not evict distinct key {i}"
        );
    }

    // Idle rest clears LayoutHints cleanly.
    let _ = text.layout_rich(MULTI_WIDTH_PARA, &[], style, 1.0, Some(180.0));
    text.end_commit();
    text.rest();
    assert!(!text.layouts.has_hints(), "rest() must drop LayoutHints");
}
