//! Unit tests for unified pointer-keyed `LAYOUTS_GAUGE` tracking across caches, amortized
//! detached-`Rc` pruning, and O(lines + runs) structural `parley::Layout<Ink>` byte estimation.

use std::rc::Rc;

use parley::Alignment;

use super::super::{CachedElision, LAYOUTS_GAUGE};
use super::layout_heap_bytes;
use crate::{Span, TextInput, TextLayout, TextStyle, TextSystem, shape_key};

#[test]
fn evicted_pinned_layout_keeps_layouts_gauge_live_until_caller_drops_rc() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Commit 0: shape a layout and keep a caller-held `Rc<Layout<Ink>>` (`strong_count == 2`).
    let sample = "Pinned layout held across supersede eviction ".repeat(12);
    let shape = shape_key(&sample, &[], style, 1.0, false, &[]);
    let held = text.layout_rich(&sample, &[], style, 1.0, Some(360.0));
    let key = *text.layouts.keys().next().expect("layout cached");
    let cost = text.layouts.get(&key).expect("entry present").cost as usize;
    assert_eq!(cost, layout_heap_bytes(&held));
    assert!(cost > 0);
    assert_eq!(text.layouts.tracked_active_bytes(), cost);
    text.end_commit();

    // Commit 1: supersede `shape` while `held` is still mounted externally.
    // `retain_evicting` removes the cache entry, does NOT recycle it into `LayoutPool`
    // (`strong_count > 1`), and transfers its cost once into `detached`.
    text.supersede(shape);
    text.end_commit();

    assert!(
        !text.layouts.contains_key(&key),
        "superseded layout evicted from active cache map",
    );
    assert_eq!(
        text.layouts.recycled_count(),
        0,
        "externally pinned Rc must not enter LayoutPool",
    );
    assert_eq!(text.layouts.tracked_active_bytes(), 0);
    assert_eq!(text.layouts.detached_count(), 1);
    assert_eq!(text.layouts.detached_bytes(), cost);
    assert_eq!(text.layouts.detached_gauge_bytes(), cost);
    if procwatch::gauges_enabled() {
        assert!(
            LAYOUTS_GAUGE.get() >= cost as i64,
            "LAYOUTS_GAUGE must keep counting evicted-but-pinned Rc<Layout<Ink>>",
        );
    }

    // A second layout cleared via `Cache::clear()` while pinned also transfers cleanly.
    let sample2 = "Second pinned layout cleared during font invalidation ".repeat(8);
    let held2 = text.layout_rich(&sample2, &[], style, 1.0, Some(360.0));
    let cost2 = layout_heap_bytes(&held2);
    text.layouts.clear();
    assert_eq!(text.layouts.detached_count(), 2);
    assert_eq!(text.layouts.detached_gauge_bytes(), cost + cost2);

    // Dropping the first `Rc` releases only its detached bytes on the next commit boundary.
    drop(held);
    text.end_commit();
    assert_eq!(text.layouts.detached_count(), 1);
    assert_eq!(text.layouts.detached_gauge_bytes(), cost2);

    // Dropping the final `Rc` drops detached accounting cleanly back to 0 B.
    drop(held2);
    text.end_commit();
    assert_eq!(text.layouts.detached_count(), 0);
    assert_eq!(text.layouts.detached_bytes(), 0);
    assert_eq!(text.layouts.detached_gauge_bytes(), 0);
}

#[test]
fn shared_layout_across_layouts_and_elisions_charges_once_and_detaches_once() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    let sample = "Shared elided label cached in both layouts and elisions";
    let shape = shape_key(sample, &[], style, 1.0, false, &[]);
    let held = text.layout_rich(sample, &[], style, 1.0, Some(400.0));
    let cost = layout_heap_bytes(&held);
    assert_eq!(text.layouts.tracked_active_bytes(), cost);
    assert_eq!(text.layouts.detached_gauge_bytes(), 0);

    // Cache the exact same `Rc<Layout<Ink>>` in `elisions` (as normal elision fitting does):
    // unified pointer tracking increments active_refs from 1 -> 2 with 0 B extra gauge charge.
    text.insert_elision(
        0xCAFE,
        shape,
        sample.len(),
        CachedElision {
            layout: Rc::clone(&held),
            head: 12,
            tail: 0,
        },
    );
    assert_eq!(
        text.layouts.tracked_active_bytes(),
        cost,
        "sharing the same Rc<Layout<Ink>> in layouts + elisions must add 0 B extra",
    );
    assert_eq!(text.layouts.detached_count(), 0);
    text.end_commit();

    // Evict from `layouts` only while `elisions` still caches it and `held` is held externally:
    // active_refs drops 2 -> 1, so it stays active once and NEVER detaches.
    text.layouts.clear();
    assert_eq!(text.layouts.len(), 0);
    assert_eq!(text.elisions.len(), 1);
    assert_eq!(text.layouts.tracked_active_bytes(), cost);
    assert_eq!(text.layouts.detached_count(), 0);
    assert_eq!(text.layouts.detached_gauge_bytes(), 0);

    // Evict from `elisions` while `held` is STILL held externally:
    // active_refs drops 1 -> 0 and transfers ONCE into detached.
    text.elisions.clear();
    assert_eq!(text.elisions.len(), 0);
    assert_eq!(text.layouts.tracked_active_bytes(), 0);
    assert_eq!(text.layouts.detached_count(), 1);
    assert_eq!(text.layouts.detached_gauge_bytes(), cost);
    if procwatch::gauges_enabled() {
        assert!(LAYOUTS_GAUGE.get() >= cost as i64);
    }

    // Dropping external `held` and ending commit prunes detached cleanly back to 0 B.
    drop(held);
    text.end_commit();
    assert_eq!(text.layouts.tracked_active_bytes(), 0);
    assert_eq!(text.layouts.detached_count(), 0);
    assert_eq!(text.layouts.detached_gauge_bytes(), 0);
}

#[test]
fn detached_pool_amortized_pruning_bounds_layout_live_churn_without_commits() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // 100 distinct `layout_live()` cache misses with zero `end_commit()` / `rest()` calls:
    // amortized pruning triggers at 64 entries and drops dead `Weak`s immediately.
    for i in 0..100u32 {
        let live = text.layout_live(&format!("timer tick {i:04}"), style, 1.0);
        assert_eq!(live.len(), 1);
        drop(live);
    }
    assert!(
        text.layouts.detached_count() < 64,
        "amortized pruning must keep dead layout_live() entries bounded below 64 (got {})",
        text.layouts.detached_count(),
    );

    text.end_commit();
    assert_eq!(text.layouts.detached_count(), 0);
    assert_eq!(text.layouts.detached_gauge_bytes(), 0);
}

#[test]
fn evicted_pinned_paragraph_layout_and_shared_lines_account_once_until_dropped() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0);
    let doc: String = (0..12)
        .map(|i| format!("paragraph line {i:02} held by mounted node"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut spec = TextInput::plain(&doc, &[], style);
    spec.by_paragraph = true;
    spec.by_line = true;

    let tl = text.layout_text(&spec, false, 1.0, Some(480.0), Alignment::Start, None);
    let para_shape = tl.content_key().expect("paragraph shape key");
    let TextLayout::Paragraphs(held_para) = tl else {
        panic!("expected ParagraphLayout");
    };
    let active_before = text.paragraphs.tracked_active_bytes();
    assert!(active_before > 0);
    text.end_commit();

    // Edit 1 line so revision 2 shares 11 unchanged inner `Rc<Layout<Ink>>` lines with revision 1:
    // shared lines must NOT be double-counted in `tracked_active_bytes`.
    let doc2 = doc.replacen("line 00", "line XX", 1);
    let mut spec2 = TextInput::plain(&doc2, &[], style);
    spec2.by_paragraph = true;
    spec2.by_line = true;
    let tl2 = text.layout_text(
        &spec2,
        false,
        1.0,
        Some(480.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(Rc::clone(&held_para))),
    );
    let TextLayout::Paragraphs(para2) = tl2 else {
        panic!("expected second ParagraphLayout");
    };
    assert!(
        Rc::ptr_eq(&held_para.paragraphs[1].layout, &para2.paragraphs[1].layout),
        "unchanged line 1 must share exact Rc<Layout<Ink>> across revisions",
    );
    let active_both = text.paragraphs.tracked_active_bytes();
    assert!(
        active_both < active_before * 3 / 2,
        "sharing 11 of 12 inner paragraph lines must not double-count ({active_both} vs 1x={active_before})",
    );

    // Supersede revision 1 while `held_para` is still mounted externally:
    // ONLY revision 1's container + its 1 unshared edited line detach; the 11 shared lines stay
    // active in revision 2 with ZERO double-counting.
    text.supersede(para_shape);
    text.end_commit();
    assert_eq!(text.paragraphs.len(), 1);
    assert_eq!(
        text.paragraphs.detached_count(),
        2,
        "only revision 1 container + its 1 unshared line should detach",
    );
    let detached_rev1 = text.paragraphs.detached_gauge_bytes();
    assert!(detached_rev1 > 0);
    if procwatch::gauges_enabled() {
        assert!(
            LAYOUTS_GAUGE.get() >= (text.paragraphs.tracked_active_bytes() + detached_rev1) as i64,
        );
    }

    // Drop revision 1 external handle and revision 2, then supersede revision 2 -> back to 0 B.
    let shape2 = TextLayout::Paragraphs(Rc::clone(&para2))
        .content_key()
        .expect("rev2 shape");
    drop(held_para);
    drop(para2);
    text.end_commit();
    assert_eq!(text.paragraphs.detached_count(), 0);
    assert_eq!(text.paragraphs.detached_gauge_bytes(), 0);

    text.supersede(shape2);
    text.end_commit();
    assert_eq!(text.paragraphs.len(), 0);
    assert_eq!(text.paragraphs.tracked_active_bytes(), 0);
    assert_eq!(text.paragraphs.detached_count(), 0);
}

#[test]
fn layout_heap_bytes_reflects_multi_span_runs_styles_and_wrapped_lines() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Build a 300-byte line and compare plain vs 50 alternating layout-affecting spans
    // (identical byte length, dramatically more Parley `Style`, `ShapedRun`, and `LineItemData`).
    let content = "word ".repeat(60);
    assert_eq!(content.len(), 300);

    let mut spans = Vec::new();
    for i in 0..50usize {
        let start = i * 6;
        let end = start + 5;
        let span = match i % 4 {
            0 => Span::new(start, end).bold(),
            1 => Span::new(start, end).italic(),
            2 => Span::new(start, end).mono(),
            _ => Span::new(start, end).size(16.0),
        };
        spans.push(span);
    }

    let plain = text.layout_rich(&content, &[], style, 1.0, None);
    let plain_cost = layout_heap_bytes(&plain);
    assert_eq!(
        text.layouts.total_bytes() as usize,
        plain_cost,
        "cache entry cost must match structural layout_heap_bytes for plain text",
    );

    let styled = text.layout_rich(&content, &spans, style, 1.0, None);
    let styled_cost = layout_heap_bytes(&styled);
    assert_eq!(styled.text_len(), plain.text_len());
    assert!(
        styled.styles().len() > plain.styles().len(),
        "multi-span layout must carry additional Parley styles",
    );
    assert!(
        styled_cost > plain_cost + 4096,
        "multi-span layout_heap_bytes ({styled_cost}) must exceed identical-length plain text ({plain_cost}) by > 4 KiB",
    );

    // Narrow wrapping adds real `LineData` and `LineItemData` backing vectors vs single-line.
    let wrapped = text.layout_rich(&content, &[], style, 1.0, Some(80.0));
    let wrapped_cost = layout_heap_bytes(&wrapped);
    assert!(wrapped.len() > 8, "narrow constraint must wrap into many lines");
    assert!(
        wrapped_cost > plain_cost,
        "wrapped multi-line layout ({wrapped_cost}) must cost more than unwrapped single-line ({plain_cost})",
    );

    // Verify `Rc::clone` keeps cache accounting exact without double-counting.
    let expected_sum: u64 = text.layouts.values().map(|e| e.cost as u64).sum();
    assert_eq!(text.layouts.total_bytes(), expected_sum);
    let styled_clone = Rc::clone(&styled);
    assert!(Rc::ptr_eq(&styled_clone, &styled));
    assert_eq!(text.layouts.total_bytes(), expected_sum);
    drop(styled_clone);
}