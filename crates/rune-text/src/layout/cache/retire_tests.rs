//! Unit tests for bounded, time-sliced retirement of evicted and superseded large
//! [`ParagraphLayout`]s, exact `LAYOUTS_GAUGE` conservation, backpressure, `Duration::ZERO`
//! forward progress + large `Vec<Paragraph>` `munmap` splitting, and `RebreakSource`/`splice` hooks.

use std::rc::Rc;
use std::time::Duration;

use super::super::pool::{RECYCLE_POOL_MAX_BYTES, RECYCLE_POOL_MAX_SLOTS};
use super::super::{Entry, LAYOUTS_GAUGE, LayoutTracker};
use super::{
    RETIRE_CLOCK_STRIDE, RETIRE_DEFER_UNMAP_CAP, RETIRE_HARD_CAP_RECORDS, RETIRE_MAX_BATCHES,
    RETIRE_SYNC_SHAPED_CAP,
};
use crate::{
    Alignment, Flow, Paragraph, ParagraphLayout, TextDir, TextInput, TextLayout, TextStyle,
    TextSystem,
};

fn build_mixed_doc(unique: usize, repeated: usize, blanks: usize) -> String {
    let mut lines = Vec::with_capacity(unique + repeated + blanks);
    for i in 0..unique {
        lines.push(format!("unique paragraph {i:04} with steady ascii payload"));
    }
    for i in 0..repeated {
        let slot = i % 3;
        lines.push(format!("repeated fill reuse slot {slot} body line"));
    }
    for _ in 0..blanks {
        lines.push(String::new());
    }
    lines.join("\n")
}

fn editor_spec(content: &str, style: TextStyle) -> TextInput<'_> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, &[], style)
    }
}

fn layout_settled_doc(
    ts: &mut TextSystem,
    content: &str,
    style: TextStyle,
    max_width: Option<f32>,
) -> Rc<ParagraphLayout> {
    let spec = editor_spec(content, style);
    let TextLayout::Paragraphs(mut pl) =
        ts.layout_text(&spec, true, 1.0, max_width, Alignment::Start, None)
    else {
        panic!("expected ParagraphLayout");
    };
    if pl.waiting() {
        let _ = ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    }
    assert!(!pl.waiting(), "document must be fully settled");
    pl
}

fn shape_of(pl: &Rc<ParagraphLayout>) -> u64 {
    TextLayout::Paragraphs(Rc::clone(pl))
        .content_key()
        .expect("ParagraphLayout content key")
}

fn total_tracked_bytes(ts: &TextSystem) -> usize {
    ts.paragraphs
        .tracked_active_bytes()
        .saturating_add(ts.paragraphs.detached_gauge_bytes())
        .saturating_add(ts.layouts.recycled_gauge_bytes())
        .saturating_add(ts.layouts.retired_gauge_bytes())
}

#[test]
fn deterministic_stepping_conserves_gauge_across_unique_fill_reuse_and_shared_blanks() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0).mono();
    let doc = build_mixed_doc(900, 240, 100);
    let pl = layout_settled_doc(&mut ts, &doc, style, Some(420.0));
    let shape = shape_of(&pl);
    assert_eq!(pl.paragraphs.len(), 1_240);
    assert!(pl.shaped_record_hint() > RETIRE_SYNC_SHAPED_CAP);
    drop(pl);

    ts.end_commit();
    let tracked_before = total_tracked_bytes(&ts);
    assert!(tracked_before > 0);

    // Supersede the settled layout so `end_commit` evicts it into `ParagraphRetireQueue`.
    ts.supersede(shape);
    ts.end_commit();

    assert_eq!(ts.paragraphs.len(), 0);
    assert!(
        ts.has_retired_paragraphs(),
        "large unpinned evicted ParagraphLayout must defer drop into ParagraphRetireQueue"
    );
    assert!(ts.retired_paragraph_records() > 0);
    assert!(
        ts.layouts.recycled_count() > 0 && ts.layouts.recycled_count() <= RECYCLE_POOL_MAX_SLOTS,
        "enqueue must warm BrokenParagraphPool within slot cap (got {})",
        ts.layouts.recycled_count()
    );
    assert!(
        ts.layouts.recycled_gauge_bytes() <= RECYCLE_POOL_MAX_BYTES,
        "warmed pool must stay within byte cap"
    );
    assert_eq!(
        ts.paragraphs.detached_count(),
        0,
        "shared blanks and FillReuseSlot repeats must not falsely detach"
    );

    let mut prev_total = total_tracked_bytes(&ts);
    assert!(
        prev_total <= tracked_before,
        "zero double-counting on enqueue: {prev_total} > {tracked_before}"
    );
    if procwatch::gauges_enabled() {
        assert!(LAYOUTS_GAUGE.get() >= prev_total as i64);
    }

    // Deterministically drain 300 shaped records per step; total gauge must monotonically drop.
    let mut steps = 0usize;
    let mut prev_records = ts.retired_paragraph_records();
    while ts.layouts.step_retired_paragraphs_max_shaped(300, Duration::MAX) {
        steps += 1;
        let cur_records = ts.retired_paragraph_records();
        assert!(
            cur_records < prev_records,
            "step {steps} must strictly reduce queued records ({cur_records} vs {prev_records})"
        );
        let cur_total = total_tracked_bytes(&ts);
        assert!(
            cur_total <= prev_total,
            "step {steps} must never double-count ({cur_total} > {prev_total})"
        );
        prev_records = cur_records;
        prev_total = cur_total;
        assert!(steps < 32, "must drain deterministically in bounded steps");
    }
    assert!(steps >= 2, "must take multiple 300-record slices (got {steps})");
    assert!(!ts.has_retired_paragraphs());
    assert_eq!(ts.retired_paragraph_records(), 0);
    assert_eq!(ts.layouts.retired_gauge_bytes(), 0);
    assert_eq!(ts.paragraphs.tracked_active_bytes(), 0);
    assert_eq!(ts.paragraphs.detached_count(), 0);
    assert_eq!(ts.paragraphs.detached_gauge_bytes(), 0);

    // Clearing the recycle pool via `rest()` brings every tracked gauge bucket to exact 0.
    ts.rest();
    assert_eq!(total_tracked_bytes(&ts), 0);
}

#[test]
fn rest_and_drop_flush_retired_queue_to_exact_zero_gauge() {
    let style = TextStyle::new(13.0, 400.0).mono();
    let doc = build_mixed_doc(650, 0, 100);

    // 1. `rest()` flushes queued retired batches to exact 0 B.
    let mut ts = TextSystem::default();
    let pl = layout_settled_doc(&mut ts, &doc, style, Some(400.0));
    let shape = shape_of(&pl);
    drop(pl);
    ts.end_commit();
    ts.supersede(shape);
    ts.end_commit();
    assert!(ts.has_retired_paragraphs());
    ts.rest();
    assert!(!ts.has_retired_paragraphs());
    assert_eq!(ts.retired_paragraph_records(), 0);
    assert_eq!(total_tracked_bytes(&ts), 0);

    // 2. Dropping `TextSystem` with an active retired batch flushes tracker active bytes to 0.
    let mut ts_drop = TextSystem::default();
    let tracker = ts_drop.layouts.tracker.clone();
    let pl2 = layout_settled_doc(&mut ts_drop, &doc, style, Some(400.0));
    let shape2 = shape_of(&pl2);
    drop(pl2);
    ts_drop.end_commit();
    ts_drop.supersede(shape2);
    ts_drop.end_commit();
    assert!(ts_drop.has_retired_paragraphs());
    assert!(ts_drop.layouts.retired_gauge_bytes() > 0 || !procwatch::gauges_enabled());
    drop(ts_drop);
    assert_eq!(tracker.with_or_default(LayoutTracker::active_gauge_bytes), 0);
    assert_eq!(tracker.with_or_default(LayoutTracker::detached_gauge_bytes), 0);
}

#[test]
fn detached_standalone_and_tracked_whole_retire_proportionally_without_aba() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0).mono();
    let doc = build_mixed_doc(700, 0, 50);

    // 1. Standalone detached `retire_text_layout`: evict while externally pinned -> detached,
    //    then pass last `Rc` to `retire_text_layout`.
    let held = layout_settled_doc(&mut ts, &doc, style, Some(400.0));
    let shape = shape_of(&held);
    ts.end_commit();
    ts.supersede(shape);
    ts.end_commit();
    assert_eq!(ts.paragraphs.len(), 0);
    let detached_before = ts.paragraphs.detached_gauge_bytes();
    assert!(detached_before > 0 || !procwatch::gauges_enabled());

    ts.retire_text_layout(TextLayout::Paragraphs(held));
    assert_eq!(
        ts.paragraphs.detached_count(),
        0,
        "vec_addr must leave LayoutTracker.detached BEFORE Rc::try_unwrap (zero ABA)"
    );
    assert!(ts.has_retired_paragraphs());
    let after_retire = ts.layouts.retired_gauge_bytes() + ts.layouts.recycled_gauge_bytes();
    assert!(
        after_retire <= detached_before,
        "standalone retirement must not double-count ({after_retire} > {detached_before})"
    );
    while ts.layouts.step_retired_paragraphs_max_shaped(300, Duration::MAX) {}
    assert!(!ts.has_retired_paragraphs());
    assert_eq!(ts.layouts.retired_gauge_bytes(), 0);
    assert_eq!(ts.paragraphs.detached_gauge_bytes(), 0);

    // 2. `TRACKED_WHOLE_BIT` cache entry evicts via `WholeLease` with proportional lease decay.
    let mut ts2 = TextSystem::default();
    let pl = layout_settled_doc(&mut ts2, &doc, style, Some(400.0));
    let shape2 = shape_of(&pl);
    ts2.end_commit();
    ts2.paragraphs.clear();
    let g = ts2.generation;
    ts2.paragraphs
        .insert(0xBEEF, Entry::new(pl, g, 12_000, shape2).with_tracked_whole());
    let whole_before = ts2.paragraphs.tracked_active_bytes();
    assert!(whole_before > 0 || !procwatch::gauges_enabled());
    ts2.paragraphs.retain_evicting(&mut ts2.layouts, false, |_, _| false);
    assert_eq!(ts2.paragraphs.tracked_active_bytes(), 0);
    assert!(ts2.has_retired_paragraphs());
    let mut prev_lease = ts2.layouts.retired_gauge_bytes();
    assert_eq!(prev_lease, whole_before);
    while ts2.layouts.step_retired_paragraphs_max_shaped(250, Duration::MAX) {
        let cur = ts2.layouts.retired_gauge_bytes();
        assert!(cur <= prev_lease);
        prev_lease = cur;
    }
    assert_eq!(ts2.layouts.retired_gauge_bytes(), 0);
}

#[test]
fn duration_zero_makes_forward_progress_and_defers_large_vec_unmap_to_next_slice() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0).mono();
    let pl = layout_settled_doc(&mut ts, "alpha\nbeta", style, Some(300.0));
    let sample_p = pl.paragraphs[0].clone();
    drop(pl);
    ts.rest();

    let mut big_vec: Vec<Paragraph> = Vec::with_capacity(RETIRE_DEFER_UNMAP_CAP);
    big_vec.push(sample_p.clone());
    big_vec.push(sample_p);
    let expected_cap = big_vec.capacity();
    assert!(expected_cap >= RETIRE_DEFER_UNMAP_CAP);

    ts.layouts.enqueue_retired_vec(big_vec, false);
    assert_eq!(ts.retired_paragraph_records(), 2);

    // Slice 1 (`Duration::ZERO`): must pop >= 1 shaped record (forward progress).
    assert!(ts.layouts.step_retired_paragraphs_max_shaped(usize::MAX, Duration::ZERO));
    assert_eq!(ts.retired_paragraph_records(), 1);

    // Slice 2 (`Duration::ZERO`): pops final record, sees cap >= 16_384 & elapsed >= budget / 2,
    // and defers the empty Vec<Paragraph> munmap to Slice 3 while keeping vec_bytes leased.
    assert!(ts.layouts.step_retired_paragraphs_max_shaped(usize::MAX, Duration::ZERO));
    assert_eq!(ts.retired_paragraph_records(), 0);
    assert_eq!(ts.layouts.retired_front_len_and_cap(), Some((0, expected_cap)));
    if procwatch::gauges_enabled() {
        assert!(ts.layouts.retired_gauge_bytes() > 0);
    }

    // Slice 3 (`Duration::ZERO`): frees the deferred empty Vec<Paragraph> and clears the queue.
    assert!(!ts.layouts.step_retired_paragraphs_max_shaped(usize::MAX, Duration::ZERO));
    assert!(!ts.has_retired_paragraphs());
    assert_eq!(ts.layouts.retired_gauge_bytes(), 0);
}

#[test]
fn backpressure_enforces_max_batches_and_hard_record_cap() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0).mono();
    let pl = layout_settled_doc(&mut ts, "seed line a\nseed line b", style, Some(300.0));
    let sample_p = pl.paragraphs[0].clone();
    assert!(sample_p.is_shaped());
    drop(pl);
    ts.rest();

    // 1. Exceeding `RETIRE_MAX_BATCHES` drains oldest batches synchronously.
    for _ in 0..(RETIRE_MAX_BATCHES + 2) {
        ts.layouts.enqueue_retired_vec(vec![sample_p.clone(); 320], false);
    }
    assert_eq!(ts.layouts.retired_batch_count(), RETIRE_MAX_BATCHES);
    assert_eq!(ts.retired_paragraph_records(), RETIRE_MAX_BATCHES * 320);
    ts.flush_retired_paragraphs();
    assert_eq!(ts.layouts.retired_gauge_bytes(), 0);

    // 2. Exceeding `RETIRE_HARD_CAP_RECORDS` drains excess records from the oldest batch.
    let half_plus = RETIRE_HARD_CAP_RECORDS / 2 + 1_024;
    ts.layouts.enqueue_retired_vec(vec![sample_p.clone(); half_plus], false);
    ts.layouts.enqueue_retired_vec(vec![sample_p; half_plus], false);
    assert!(
        ts.retired_paragraph_records() <= RETIRE_HARD_CAP_RECORDS,
        "queued records {} exceeded hard cap {}",
        ts.retired_paragraph_records(),
        RETIRE_HARD_CAP_RECORDS
    );
    ts.flush_retired_paragraphs();
    assert!(!ts.has_retired_paragraphs());
    assert_eq!(ts.layouts.retired_gauge_bytes(), 0);
}

#[test]
fn rebreak_source_and_large_splice_retire_and_end_commit_fallback_respects_stepped_guard() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0).mono();
    let lines: Vec<String> = (0..720)
        .map(|i| format!("unique paragraph {i:04} with steady ascii payload"))
        .collect();
    let doc = lines.join("\n");

    // 1. `RebreakSource::Owned` alignment rebreak in the same commit transfers the old 720-record
    //    vec into the retirement queue.
    let pl = layout_settled_doc(&mut ts, &doc, style, Some(320.0));
    let spec = editor_spec(&doc, style);
    let TextLayout::Paragraphs(rebroken) = ts.layout_text_owned(
        &spec,
        true,
        1.0,
        Some(320.0),
        Alignment::Center,
        Some(TextLayout::Paragraphs(pl)),
    ) else {
        panic!("expected ParagraphLayout");
    };
    assert!(
        ts.has_retired_paragraphs(),
        "RebreakSource::Owned finish must defer >256-record old_vec"
    );
    ts.flush_retired_paragraphs();
    assert!(!ts.has_retired_paragraphs());

    // 2. Giant in-place splice deleting 700 middle shaped paragraphs retires superseded rows
    //    incrementally instead of dropping them synchronously.
    let mut spliced_lines = Vec::with_capacity(20);
    spliced_lines.extend_from_slice(&lines[..10]);
    spliced_lines.extend_from_slice(&lines[710..]);
    let short_doc = spliced_lines.join("\n");
    let short_spec = editor_spec(&short_doc, style);
    let _after_splice = ts.layout_text_owned(
        &short_spec,
        true,
        1.0,
        Some(320.0),
        Alignment::Center,
        Some(TextLayout::Paragraphs(rebroken)),
    );
    assert!(
        ts.has_retired_paragraphs(),
        "large splice deleting >256 shaped paragraphs must defer superseded drops"
    );
    // Catch 2: splice retirement must charge surviving shaped BrokenParagraph payload bytes
    // (strictly greater than bare Vec<Paragraph> capacity) with zero undercount until drained.
    if procwatch::gauges_enabled() {
        let (_, cap) = ts.layouts.retired_front_len_and_cap().expect("retired splice batch");
        let bare_vec_bytes = cap.saturating_mul(std::mem::size_of::<Paragraph>());
        assert!(
            ts.layouts.retired_gauge_bytes() > bare_vec_bytes,
            "splice retired batch must account shaped payload bytes ({} > bare vec {})",
            ts.layouts.retired_gauge_bytes(),
            bare_vec_bytes
        );
    }

    // 3. Stepping once marks `stepped_in_frame`, so the next `end_commit` skips fallback draining,
    //    while a following standalone `end_commit` runs a bounded fallback slice.
    let _ = ts.layouts.step_retired_paragraphs_max_shaped(1, Duration::ZERO);
    let before_guarded_commit = ts.retired_paragraph_records();
    assert!(before_guarded_commit > 0);
    ts.end_commit();
    assert_eq!(
        ts.retired_paragraph_records(),
        before_guarded_commit,
        "end_commit must skip fallback drain when step_retired_paragraphs already ran in frame"
    );
    ts.end_commit();
    assert!(
        ts.retired_paragraph_records() < before_guarded_commit,
        "standalone end_commit fallback must make forward progress"
    );
    ts.flush_retired_paragraphs();
    assert_eq!(ts.retired_paragraph_records(), 0);
    assert_eq!(ts.layouts.retired_gauge_bytes(), 0);
}

#[test]
fn unshaped_sentinel_batch_is_bounded_by_clock_stride_under_duration_zero() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0).mono();
    // Construct a lazy (unsettled) document so interior records are unshaped (`!is_shaped()`).
    let doc = build_mixed_doc(64, 0, 0);
    let spec = editor_spec(&doc, style);
    let TextLayout::Paragraphs(pl) =
        ts.layout_text(&spec, true, 1.0, Some(600.0), Alignment::Start, None)
    else {
        panic!("expected ParagraphLayout");
    };
    let unshaped = pl
        .paragraphs
        .iter()
        .find(|p| !p.is_shaped())
        .expect("lazy doc must contain an unshaped waiting record")
        .clone();
    drop(pl);
    ts.rest();

    let count = RETIRE_CLOCK_STRIDE * 8;
    ts.layouts.enqueue_retired_vec(vec![unshaped; count], false);
    assert_eq!(ts.retired_paragraph_records(), count);

    // Under `Duration::ZERO`, unshaped pops must stop at `RETIRE_CLOCK_STRIDE` (16), never
    // draining the whole sentinel batch synchronously.
    assert!(ts.layouts.step_retired_paragraphs_max_shaped(usize::MAX, Duration::ZERO));
    assert_eq!(
        ts.retired_paragraph_records(),
        count - RETIRE_CLOCK_STRIDE,
        "unshaped sentinel batch must stop after RETIRE_CLOCK_STRIDE pops under Duration::ZERO"
    );
    let mut slices = 1usize;
    loop {
        slices += 1;
        if !ts.layouts.step_retired_paragraphs_max_shaped(usize::MAX, Duration::ZERO) {
            break;
        }
        assert!(slices <= 16);
    }
    assert_eq!(slices, 8, "128 unshaped records at stride 16 must take 8 Duration::ZERO slices");
    assert!(!ts.has_retired_paragraphs());
}

#[test]
fn outer_runtime_frame_guard_suppresses_end_commit_fallback_and_double_stepping() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0).mono();
    let doc = build_mixed_doc(720, 0, 0);
    let pl = layout_settled_doc(&mut ts, &doc, style, Some(400.0));
    let shape = shape_of(&pl);
    drop(pl);
    ts.end_commit();
    ts.supersede(shape);
    ts.end_commit();
    assert!(ts.has_retired_paragraphs());

    // Inside an outer `Runtime::frame`, `end_commit()` never burns a fallback slice and a second
    // `step_retired_paragraphs()` call in the same frame is a no-op.
    ts.begin_runtime_frame();
    let before = ts.retired_paragraph_records();
    ts.end_commit();
    assert_eq!(
        ts.retired_paragraph_records(),
        before,
        "end_commit inside outer runtime frame must not drain fallback slice"
    );
    assert!(ts.step_retired_paragraphs(Duration::ZERO));
    let after_first = ts.retired_paragraph_records();
    assert!(after_first < before, "first step in outer frame must make forward progress");
    assert!(ts.step_retired_paragraphs(Duration::MAX));
    assert_eq!(
        ts.retired_paragraph_records(),
        after_first,
        "second step_retired_paragraphs in same outer frame must not double-drain"
    );
    ts.end_runtime_frame();

    // After leaving the outer frame, stepping resumes normally and drains cleanly.
    ts.begin_runtime_frame();
    let _ = ts.step_retired_paragraphs(Duration::ZERO);
    assert!(ts.retired_paragraph_records() < after_first);
    ts.end_runtime_frame();
    ts.flush_retired_paragraphs();
    assert_eq!(ts.layouts.retired_gauge_bytes(), 0);
}