use crate::{TextStyle, TextSystem};

#[test]
fn rest_evicts_previous_commit_layouts_while_active_keeps_two_commit_grace() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Commit 0: shape 500 distinct paragraphs (large document).
    for i in 0..500 {
        let s = format!("Paragraph {i}: verifying active two-commit grace and rest-time eviction.");
        let _ = text.layout_rich(&s, &[], style, 1.0, Some(600.0));
    }
    text.end_commit();
    assert_eq!(text.cached_layout_count(), 500);

    // Commit 1: replace with one small label (start page).
    let _ = text.layout_rich("Open a Markdown file", &[], style, 1.0, Some(600.0));
    text.end_commit();

    // While active (no rest), the two-commit grace keeps the previous view's 500 layouts warm.
    assert_eq!(text.cached_layout_count(), 501, "two-commit grace stays active before rest");

    // Once the window rests, layouts unused by the last commit are evicted and tables shrink.
    text.rest();
    assert_eq!(text.cached_layout_count(), 1, "rest keeps only the last commit's layout");
    assert!(text.layouts.capacity() <= 128, "layouts bucket table shrank: {}", text.layouts.capacity());

    // Calling rest again is a no-op and keeps the current screen's layout warm.
    let cap_after_first = text.layouts.capacity();
    text.rest();
    assert_eq!(text.cached_layout_count(), 1);
    assert_eq!(text.layouts.capacity(), cap_after_first);
}

#[test]
fn ascii_line_cache_stays_bounded_and_trims_at_rest() {
    let mut text = TextSystem::default();

    // Small active style counts stay warm across rest.
    for i in 0..10 {
        let _ = text.ascii_line(TextStyle::new(12.0 + i as f32 * 0.25, 400.0), 1.0, false);
    }
    assert_eq!(text.ascii.len(), 10);
    text.rest();
    assert_eq!(text.ascii.len(), 10, "small ascii cache stays warm across rest");

    // Sweeping past 512 distinct styles caps the table instead of growing without bound.
    for i in 0..520 {
        let _ = text.ascii_line(TextStyle::new(10.0 + i as f32 * 0.125, 400.0), 1.0, i % 2 == 0);
        assert!(text.ascii.len() <= 512, "ascii cache exceeded cap: {}", text.ascii.len());
    }

    // Grow above 64 entries, then verify rest clears and shrinks the bucket table.
    for i in 0..100 {
        let _ = text.ascii_line(TextStyle::new(20.0 + i as f32 * 0.125, 500.0), 1.0, false);
    }
    assert!(text.ascii.len() > 64);
    text.rest();
    assert_eq!(text.ascii.len(), 0, "rest clears oversized ascii cache");
    assert!(text.ascii.capacity() <= 64, "ascii bucket table shrank: {}", text.ascii.capacity());
}

#[test]
fn primary_traks_and_axes_stay_bounded_and_trim_at_rest() {
    use rune_core::tok::Family;

    let mut text = TextSystem::default();

    // Small weight counts stay warm across rest.
    for i in 0..12 {
        let w = 300.0 + i as f32 * 25.0;
        let _ = text.primary_trak(Family::Sans, w, false);
        let _ = text.primary_axes(Family::Sans, w, false);
    }
    assert_eq!(text.primary_traks.len(), 12);
    assert_eq!(text.primary_axes.len(), 12);
    text.rest();
    assert_eq!(text.primary_traks.len(), 12);
    assert_eq!(text.primary_axes.len(), 12);

    // Animated weight sweeps stay bounded at 256 entries.
    for i in 0..300 {
        let w = 300.0 + i as f32 * 1.1;
        let _ = text.primary_trak(Family::Sans, w, false);
        let _ = text.primary_axes(Family::Sans, w, false);
        assert!(text.primary_traks.len() <= 256);
        assert!(text.primary_axes.len() <= 256);
    }

    // Grow above 64 entries, then verify rest clears and shrinks both maps.
    for i in 0..100 {
        let w = 100.0 + i as f32 * 2.5;
        let _ = text.primary_trak(Family::Sans, w, true);
        let _ = text.primary_axes(Family::Sans, w, true);
    }
    assert!(text.primary_traks.len() > 64);
    assert!(text.primary_axes.len() > 64);
    text.rest();
    assert_eq!(text.primary_traks.len(), 0);
    assert_eq!(text.primary_axes.len(), 0);
    assert!(text.primary_traks.capacity() <= 64, "primary_traks shrank: {}", text.primary_traks.capacity());
    assert!(text.primary_axes.capacity() <= 64, "primary_axes shrank: {}", text.primary_axes.capacity());
}

#[test]
fn stale_cache_retains_over_three_mib_across_commits_and_trims_on_rest() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0);
    let pad = "a".repeat(440);
    // 200 entries * (451 * 64 + 2048) = 6,182,400 B (~5.9 MiB): exceeds the former 3 MiB cap
    // while fitting comfortably inside the 16 MiB STALE_BYTES budget.
    let entries: Vec<String> = (0..200).map(|i| format!("entry {i:04} {pad}")).collect();
    for s in &entries {
        text.layout_rich(s, &[], style, 1.0, None);
    }
    let cost_before: usize = text.layouts.values().map(|e| e.cost as usize).sum();
    assert!(cost_before > (3 << 20), "test corpus should exceed 3 MiB: {cost_before}");
    assert!(cost_before < super::STALE_BYTES, "test corpus should fit inside STALE_BYTES: {cost_before}");
    text.end_commit();

    // Advance past the two-commit grace window while another tab is active.
    for _ in 0..5 {
        text.layout_rich("active tab header", &[], style, 1.0, None);
        text.end_commit();
    }
    assert_eq!(text.cached_layout_count(), 201, "all 200 inactive-tab layouts stay cached past 2 commits");

    // Switching back to the inactive tab must hit every layout without reshaping.
    let shaped_before = text.shaped;
    for s in &entries {
        text.layout_rich(s, &[], style, 1.0, None);
    }
    assert_eq!(text.shaped, shaped_before, "warm tab switch reshaped zero entries");
    text.end_commit();

    // Another commit with a single label followed by rest drops every stale layout cleanly.
    text.layout_rich("idle label", &[], style, 1.0, None);
    text.end_commit();
    text.rest();
    assert_eq!(text.cached_layout_count(), 1, "rest trims stale entries back to last commit");
}
