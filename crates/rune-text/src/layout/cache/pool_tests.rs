//! Unit tests for unified pointer-keyed `LAYOUTS_GAUGE` tracking across caches, amortized
//! detached-`Rc` pruning, and O(lines + runs) structural `crate::BrokenParagraph` byte estimation.

use std::rc::Rc;

use crate::Alignment;

use super::super::{CachedElision, LAYOUTS_GAUGE};
use super::layout_heap_bytes;
use crate::{Span, TextInput, TextLayout, TextStyle, TextSystem, shape_key};

#[test]
fn evicted_pinned_layout_keeps_layouts_gauge_live_until_caller_drops_rc() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Commit 0: shape a layout and keep a caller-held `Rc<BrokenParagraph>` (`strong_count == 2`).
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
            "LAYOUTS_GAUGE must keep counting evicted-but-pinned Rc<BrokenParagraph>",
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

    // Cache the exact same `Rc<BrokenParagraph>` in `elisions` (as normal elision fitting does):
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
        "sharing the same Rc<BrokenParagraph> in layouts + elisions must add 0 B extra",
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

    // Edit 1 line so revision 2 shares 11 unchanged inner `Rc<BrokenParagraph>` lines with revision 1:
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
        "unchanged line 1 must share exact Rc<BrokenParagraph> across revisions",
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
        styled.shaped.span_metrics.len() > plain.shaped.span_metrics.len(),
        "multi-span layout must carry additional styled span metrics",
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

#[test]
fn shared_blank_paragraphs_charge_layouts_gauge_once_and_leave_zero_detached_on_evict() {
    let style = TextStyle::new(14.0, 400.0);
    let doc_one = "heading\n\n";
    let doc_many = format!("heading\n{}", "\n".repeat(100));

    let mut text_one = TextSystem::default();
    let mut spec_one = TextInput::plain(doc_one, &[], style);
    spec_one.by_paragraph = true;
    spec_one.by_line = true;
    let TextLayout::Paragraphs(pl_one) =
        text_one.layout_text(&spec_one, false, 1.0, Some(400.0), Alignment::Start, None)
    else {
        panic!("expected ParagraphLayout");
    };
    let active_one = text_one.paragraphs.tracked_active_bytes();
    let slru_one = text_one.paragraphs.total_bytes();
    let cap_one = pl_one.paragraphs.capacity();
    drop(pl_one);

    let mut text = TextSystem::default();
    let mut spec_many = TextInput::plain(&doc_many, &[], style);
    spec_many.by_paragraph = true;
    spec_many.by_line = true;
    let tl1 = text.layout_text(&spec_many, false, 1.0, Some(400.0), Alignment::Start, None);
    let shape = tl1.content_key().expect("paragraph shape key");
    let TextLayout::Paragraphs(pl1) = tl1 else {
        panic!("expected ParagraphLayout");
    };
    assert_eq!(pl1.paragraphs.len(), 102);
    let blank_rc = Rc::clone(&pl1.paragraphs[1].layout);
    for p in pl1.resolved_paragraphs().skip(1) {
        assert_eq!(p.start, p.end);
        assert!(Rc::ptr_eq(&blank_rc, &p.layout), "all blank separators must share one Rc");
    }
    let one_layouts = active_one.saturating_sub(cap_one * std::mem::size_of::<crate::Paragraph>());
    let many_layouts = text
        .paragraphs
        .tracked_active_bytes()
        .saturating_sub(pl1.paragraphs.capacity() * std::mem::size_of::<crate::Paragraph>());
    assert_eq!(
        many_layouts,
        one_layouts,
        "101 shared blank paragraphs must charge their shared BrokenParagraph only once",
    );
    assert!(
        text.paragraphs.total_bytes() < slru_one + 32 * 1024,
        "ParagraphLayout::cache_cost must charge shared blank base cost once (got {} vs 1-blank {})",
        text.paragraphs.total_bytes(),
        slru_one,
    );

    // Cache a second entry with the same `shape` (different `text_indent`) sharing the blank Rc,
    // drop external handles + `last_paragraphs`, and supersede both entries in one eviction pass.
    let mut spec_indented = spec_many;
    spec_indented.text_indent = 12.0;
    let TextLayout::Paragraphs(pl2) = text.layout_text(
        &spec_indented,
        false,
        1.0,
        Some(400.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(Rc::clone(&pl1))),
    ) else {
        panic!("expected second ParagraphLayout");
    };
    assert!(Rc::ptr_eq(&blank_rc, &pl2.paragraphs[1].layout));
    assert_eq!(text.paragraphs.len(), 2);
    drop(blank_rc);
    drop(pl1);
    drop(pl2);
    text.end_commit();

    text.supersede(shape);
    text.end_commit();
    assert_eq!(text.paragraphs.len(), 0);
    assert_eq!(text.paragraphs.tracked_active_bytes(), 0);
    assert_eq!(text.paragraphs.detached_count(), 0);
    assert_eq!(text.paragraphs.detached_bytes(), 0);
    assert_eq!(text.paragraphs.detached_gauge_bytes(), 0);
}

#[test]
fn recycled_rc_address_reuse_resets_inline_masks_with_zero_aba_hits() {
    let mut ts = TextSystem::default();
    ts.set_glyph_inks(crate::Color::WHITE, &[]);
    let style = TextStyle::new(14.0, 400.0);
    let all = f32::NEG_INFINITY..f32::INFINITY;

    let quad_sig = |quads: &[crate::GlyphQuad]| -> Vec<(u32, u32, u32, u32, u32, u32)> {
        quads
            .iter()
            .map(|q| (
                q.rect[0].to_bits(),
                q.rect[1].to_bits(),
                q.rect[2].to_bits(),
                q.rect[3].to_bits(),
                q.uv[0].to_bits(),
                q.uv[1].to_bits(),
            ))
            .collect()
    };

    ts.begin_frame();
    let text_a = "Row alpha 0001 - virtual list item";
    let shape_a = shape_key(text_a, &[], style, 1.0, false, &[]);
    let layout_a = ts.layout_rich(text_a, &[], style, 1.0, None);
    let ptr_a = Rc::as_ptr(&layout_a).addr();
    let mut quads_a = Vec::new();
    ts.glyphs_in_band_cached(&layout_a, [0.0, 0.0], 1.0, false, all.clone(), &mut quads_a);
    let sig_a = quad_sig(&quads_a);
    assert!(!sig_a.is_empty());
    assert!(layout_a.has_inline_mask_stamp());
    drop(layout_a);
    ts.end_commit();

    ts.supersede(shape_a);
    ts.end_commit();
    assert_eq!(ts.layouts.recycled_count(), 1, "evicted Rc<BrokenParagraph> must enter LayoutPool");

    ts.begin_frame();
    let text_b = "Row omega 9999 - replacement text!";
    let layout_b = ts.layout_rich(text_b, &[], style, 1.0, None);
    assert_eq!(Rc::as_ptr(&layout_b).addr(), ptr_a, "pooled Rc<BrokenParagraph> must reuse exact RcBox allocation");
    assert_eq!(ts.layouts.recycled_count(), 0, "pooled Rc<BrokenParagraph> must be consumed");
    assert!(!layout_b.has_inline_mask_stamp(), "recycled layout must start with fresh MaskEpochStamp");

    let mut cached_b = Vec::new();
    ts.glyphs_in_band_cached(&layout_b, [0.0, 0.0], 1.0, false, all.clone(), &mut cached_b);
    let mut direct_b = Vec::new();
    ts.glyphs_in_band(&layout_b, [0.0, 0.0], 1.0, false, all, &mut direct_b);
    let sig_cached_b = quad_sig(&cached_b);
    let sig_direct_b = quad_sig(&direct_b);
    assert_eq!(sig_cached_b, sig_direct_b, "reused Rc address must emit bit-identical B glyphs");
    assert_ne!(sig_cached_b, sig_a, "reused Rc address must never hit stale A glyphs (ABA)");
    drop(layout_b);
}

#[test]
fn recycle_pool_slot_cap_retains_above_64_small_layouts_within_byte_ceiling() {
    use super::{RECYCLE_POOL_MAX_BYTES, RECYCLE_POOL_MAX_SLOTS};

    assert_eq!(RECYCLE_POOL_MAX_SLOTS, 256);
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    let mut shapes = Vec::with_capacity(96);
    for i in 0..96u32 {
        let s = format!("Row {i:03}");
        shapes.push(shape_key(&s, &[], style, 1.0, false, &[]));
        drop(ts.layout_rich(&s, &[], style, 1.0, None));
    }
    ts.end_commit();
    for &sk in &shapes {
        ts.supersede(sk);
    }
    ts.end_commit();

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert!(
        ts.layouts.recycled_count() > 64,
        "desktop LayoutPool must retain > 64 small Rc<BrokenParagraph> slots (got {})",
        ts.layouts.recycled_count(),
    );
    assert!(ts.layouts.recycled_total_slots() <= RECYCLE_POOL_MAX_SLOTS);
    assert!(ts.layouts.recycled_gauge_bytes() <= RECYCLE_POOL_MAX_BYTES);
}

#[test]
fn evicting_stage1_owner_transfers_bytes_to_surviving_sibling_width() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let sample = "Stage one ownership transfer across widths ".repeat(12);

    // Commit 0: width A owns Stage-1 bytes; pin width B (`strong_count > 1`) sharing Stage-1.
    let w_a = text.layout_rich(&sample, &[], style, 1.0, Some(320.0));
    let w_b = text.layout_rich(&sample, &[], style, 1.0, Some(200.0));
    assert!(std::sync::Arc::ptr_eq(&w_a.shaped, &w_b.shaped));
    drop(w_a);
    text.end_commit();

    // Idle rest evicts unpinned width A (commit 0 is age 1 after another commit) while pinned width B survives.
    let _ = text.layout_rich("other commit label", &[], style, 1.0, None);
    text.end_commit();
    text.rest();

    assert_eq!(
        text.layouts.total_bytes() as usize,
        text.layouts.tracked_active_bytes(),
        "surviving sibling width must inherit Stage-1 bytes so Cache::bytes matches LAYOUTS_GAUGE",
    );
    drop(w_b);
}

#[test]
fn moving_stage1_owner_while_sibling_pinned_preserves_exact_cost_on_stage2_growth() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let sample = "Stage one ownership transfer across widths ".repeat(40);

    // Commit 0: width A owns Stage-1; pin width B sharing Stage-1; release width A so it can move.
    let w_a = text.layout_rich(&sample, &[], style, 1.0, Some(600.0));
    let w_b = text.layout_rich(&sample, &[], style, 1.0, Some(400.0));
    assert!(std::sync::Arc::ptr_eq(&w_a.shaped, &w_b.shaped));
    drop(w_a);
    text.end_commit();

    // Commit 1: narrow width C moves width A in place while width B stays pinned, growing Stage-2.
    let w_c = text.layout_rich(&sample, &[], style, 1.0, Some(80.0));
    assert!(std::sync::Arc::ptr_eq(&w_b.shaped, &w_c.shaped));
    assert_eq!(text.layouts.len(), 2);
    let expected: u64 = text.layouts.values().map(|e| u64::from(e.cost)).sum();
    assert_eq!(text.layouts.total_bytes(), expected);
    assert_eq!(
        text.layouts.total_bytes() as usize,
        text.layouts.tracked_active_bytes(),
        "moving Stage-1 owner with Stage-2 growth must keep Cache::bytes equal to tracked_active_bytes",
    );
    drop((w_b, w_c));
}

#[test]
fn evicting_stage1_owner_in_slru_updates_prob_bytes_after_transfer() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let sample = "Stage one ownership transfer across widths ".repeat(12);

    // Commit 0: both widths are probationary; width A owns Stage-1 and width B stays pinned.
    let w_a = text.layout_rich(&sample, &[], style, 1.0, Some(320.0));
    let w_b = text.layout_rich(&sample, &[], style, 1.0, Some(200.0));
    assert!(std::sync::Arc::ptr_eq(&w_a.shaped, &w_b.shaped));
    drop(w_a);

    // Advance past `PROB_MAX_AGE_COMMITS` so `evict_shared_slru` evicts width A and credits width B.
    for _ in 0..3 {
        text.end_commit();
    }
    assert_eq!(text.layouts.len(), 1);
    let expected_prob: u64 = text
        .layouts
        .values()
        .filter(|e| !e.is_promoted())
        .map(|e| u64::from(e.cost))
        .sum();
    assert!(expected_prob > 0);
    assert_eq!(
        text.layouts.prob_bytes(),
        expected_prob,
        "prob_bytes must include Stage-1 bytes transferred to a surviving probationary sibling",
    );
    assert_eq!(
        text.layouts.total_bytes() as usize,
        text.layouts.tracked_active_bytes(),
    );
    drop(w_b);
}

#[test]
fn retain_broken_transfers_stage1_across_shape_index_hit_miss_and_empty() {
    use std::sync::Arc;

    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // ShapeIndex hit: points directly at surviving sibling width B.
    let sample = "Stage one retain_broken via shape_index ".repeat(12);
    let sk = shape_key(&sample, &[], style, 1.0, false, &[]);
    let w_a = text.layout_rich(&sample, &[], style, 1.0, Some(320.0));
    let w_b = text.layout_rich(&sample, &[], style, 1.0, Some(200.0));
    assert!(Arc::ptr_eq(&w_a.shaped, &w_b.shaped));
    let key_a = text.layouts.iter().find(|(_, e)| Rc::ptr_eq(&e.value, &w_a)).map(|(&k, _)| k).expect("w_a cached");
    let key_b = text.layouts.iter().find(|(_, e)| Rc::ptr_eq(&e.value, &w_b)).map(|(&k, _)| k).expect("w_b cached");
    assert_ne!(key_a, key_b);
    assert!((text.layouts.get(&key_b).expect("w_b entry").cost as usize) < layout_heap_bytes(&w_b));
    text.shape_index.insert(sk, key_b);
    drop(w_a);
    text.layouts.retain_broken(&text.shape_index, |&k, _| k != key_a);
    assert_eq!(text.layouts.len(), 1);
    assert_eq!(text.layouts.get(&key_b).expect("w_b entry").cost as usize, layout_heap_bytes(&w_b));
    assert_eq!(text.layouts.total_bytes() as usize, text.layouts.tracked_active_bytes());

    // Multiple ShapeIndex misses: index points at each evicted owner, exercising single-scan and fallback map.
    let mut evict = Vec::new();
    let mut keep = Vec::new();
    for i in 0..3u32 {
        let s = format!("Fallback miss entry {i} repeated content ").repeat(10);
        let s_sk = shape_key(&s, &[], style, 1.0, false, &[]);
        let a = text.layout_rich(&s, &[], style, 1.0, Some(320.0));
        let b = text.layout_rich(&s, &[], style, 1.0, Some(180.0));
        assert!(Arc::ptr_eq(&a.shaped, &b.shaped));
        let ka = text.layouts.iter().find(|(_, e)| Rc::ptr_eq(&e.value, &a)).map(|(&k, _)| k).expect("a cached");
        let kb = text.layouts.iter().find(|(_, e)| Rc::ptr_eq(&e.value, &b)).map(|(&k, _)| k).expect("b cached");
        assert_ne!(ka, kb);
        text.shape_index.insert(s_sk, ka);
        evict.push(ka);
        keep.push((kb, b));
        drop(a);
    }
    text.layouts.retain_broken(&text.shape_index, |k, _| !evict.contains(k));
    assert_eq!(text.layouts.len(), 1 + keep.len());
    for (kb, b) in &keep {
        assert_eq!(text.layouts.get(kb).expect("b entry").cost as usize, layout_heap_bytes(b));
    }
    let settled = text.layouts.total_bytes();
    assert_eq!(settled, text.layouts.values().map(|e| u64::from(e.cost)).sum::<u64>());
    assert_eq!(settled as usize, text.layouts.tracked_active_bytes());

    // Zero surviving siblings with external Arc clones keeping strong_count > 1.
    let mut arcs = Vec::new();
    let mut drop_keys = Vec::new();
    for i in 0..2u32 {
        let s = format!("No sibling entry {i} repeated content ").repeat(10);
        let l = text.layout_rich(&s, &[], style, 1.0, Some(260.0));
        let kl = text.layouts.iter().find(|(_, e)| Rc::ptr_eq(&e.value, &l)).map(|(&k, _)| k).expect("l cached");
        arcs.push(Arc::clone(&l.shaped));
        drop_keys.push(kl);
        drop(l);
    }
    text.layouts.retain_broken(&text.shape_index, |k, _| !drop_keys.contains(k));
    assert_eq!(text.layouts.len(), 1 + keep.len());
    assert_eq!(text.layouts.total_bytes(), settled);
    assert_eq!(text.layouts.total_bytes() as usize, text.layouts.tracked_active_bytes());
    drop((w_b, keep, arcs));
}
