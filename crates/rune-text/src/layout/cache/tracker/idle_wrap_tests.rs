//! Idle-rest reclamation tests for `FixedWrapCache` across cached unpinned and mounted
//! (`strong_count > 1`) `ParagraphLayout` entries.

#![forbid(unsafe_code)]

use std::rc::Rc;

use rune_core::tok::TextStyle;

use crate::layout::cache::CACHES_GAUGE;
use crate::{Alignment, Flow, ParagraphLayout, TextDir, TextFlow, TextInput, TextLayout, TextSystem};

const INTER: &[u8] = include_bytes!("../../../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn editor_input(content: &str, style: TextStyle) -> TextInput<'_> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, &[], style)
    }
}

fn unwrap_pl(layout: TextLayout) -> Rc<ParagraphLayout> {
    match layout {
        TextLayout::Paragraphs(pl) => pl,
        _ => panic!("expected ParagraphLayout"),
    }
}

fn sample_doc(rows: usize) -> String {
    let mut doc = String::new();
    for i in 0..rows {
        if i > 0 {
            doc.push('\n');
        }
        doc.push_str(&format!(
            "row {i:03} AV To amber lantern orchard quiet harbor copper meadow signal drift"
        ));
    }
    doc
}

fn snapshot_spans(pl: &ParagraphLayout) -> Vec<(usize, usize, u32, u32, u32)> {
    pl.resolved_paragraphs()
        .map(|p| (p.start_byte(), p.end_byte(), p.lines, p.y.to_bits(), p.height.to_bits()))
        .collect()
}

#[test]
fn trim_idle_clear_releases_entries_capacity_and_cache_lease() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    for rows in [300usize, 700usize] {
        let doc = sample_doc(rows);
        let spec = editor_input(&doc, style);
        let mut ts = local_text_system();
        let pl = unwrap_pl(ts.layout_text(&spec, true, 1.0, Some(220.0), Alignment::Start, None));
        let [box_bytes, heap_before, gauge_before, cap_before, len_before] =
            pl.wrap_cache_metrics().expect("populated wrap_cache");
        assert!(box_bytes > 0);
        assert!(heap_before > box_bytes, "rows={rows}: expected non-empty wrap_cache");
        assert_eq!(gauge_before, heap_before);
        assert!(cap_before > 0);
        assert!(len_before > 0);

        let g_before = CACHES_GAUGE.get();
        assert!(pl.trim_idle_wrap_cache_unchecked(true), "rows={rows}: clear trim must reclaim");
        let [box_after, heap_after, gauge_after, cap_after, len_after] =
            pl.wrap_cache_metrics().expect("empty live wrap_cache Rc");
        assert_eq!(box_after, box_bytes);
        assert_eq!(heap_after, box_bytes);
        assert_eq!(gauge_after, box_bytes);
        assert_eq!(cap_after, 0);
        assert_eq!(len_after, 0);
        assert!(pl.wrap_cache_is_empty());
        if std::env::var_os("NEXTEST_RUN_ID").is_some() && procwatch::gauges_enabled() {
            assert_eq!(
                g_before - CACHES_GAUGE.get(),
                (heap_before - box_bytes) as i64,
                "rows={rows}: CACHES_GAUGE must drop by reclaimed payload bytes",
            );
        }
        assert!(
            !pl.trim_idle_wrap_cache_unchecked(true),
            "rows={rows}: repeat clear trim must be a no-op",
        );

        drop(pl);
        ts.last_paragraphs = None;
        let g_header = CACHES_GAUGE.get();
        ts.paragraphs.trim_idle_wrap_caches();
        assert_eq!(ts.paragraphs.wrap_cache_heap_bytes(), 0);
        if std::env::var_os("NEXTEST_RUN_ID").is_some() && procwatch::gauges_enabled() {
            assert_eq!(
                g_header - CACHES_GAUGE.get(),
                box_bytes as i64,
                "rows={rows}: dropping empty wrap_cache Rc must zero its remaining lease",
            );
        }
    }
}

#[test]
fn idle_rest_held_only_clears_mounted_wrap_cache_and_rebreaks_identically() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let doc = sample_doc(300);
    let spec = editor_input(&doc, style);
    let mut ts = local_text_system();
    let pl = unwrap_pl(ts.layout_text(&spec, true, 1.0, Some(220.0), Alignment::Start, None));
    ts.end_commit();

    let pl_ptr = Rc::as_ptr(&pl);
    let paras_ptr = Rc::as_ptr(&pl.paragraphs);
    let id_before = pl.id();
    let stamp_before = pl.unredacted_geometry_stamp().expect("unredacted");
    let height_before = TextFlow::Paragraphs(&pl).height().to_bits();
    let width_before = TextFlow::Paragraphs(&pl).width().to_bits();
    let visual_lines_before = pl.paragraph_line_offset(pl.paragraphs.len());
    let lines_before: Vec<(&str, usize)> = pl
        .resolved_paragraphs()
        .map(|p| (&doc[p.start_byte()..p.end_byte()], Rc::as_ptr(&p.layout).addr()))
        .collect();
    let [box_bytes, heap_before, ..] = pl.wrap_cache_metrics().expect("wrap_cache");
    assert!(heap_before > box_bytes);
    assert_eq!(ts.paragraphs.wrap_cache_heap_bytes(), heap_before);

    let _ = ts.rest_held_only();

    assert_eq!(ts.paragraphs.len(), 1);
    assert_eq!(Rc::strong_count(&pl), 2, "mounted layout must remain externally held + cached");
    assert_eq!(Rc::as_ptr(&pl), pl_ptr, "Rc<ParagraphLayout> pointer must stay stable");
    assert_eq!(Rc::as_ptr(&pl.paragraphs), paras_ptr, "Rc<Vec<Paragraph>> pointer must stay stable");
    assert_eq!(pl.id(), id_before, "ParagraphLayout::id must stay stable");
    assert_eq!(pl.unredacted_geometry_stamp(), Some(stamp_before));
    assert_eq!(TextFlow::Paragraphs(&pl).height().to_bits(), height_before);
    assert_eq!(TextFlow::Paragraphs(&pl).width().to_bits(), width_before);
    assert_eq!(pl.paragraph_line_offset(pl.paragraphs.len()), visual_lines_before);
    let lines_after: Vec<(&str, usize)> = pl
        .resolved_paragraphs()
        .map(|p| (&doc[p.start_byte()..p.end_byte()], Rc::as_ptr(&p.layout).addr()))
        .collect();
    assert_eq!(lines_after, lines_before);
    assert!(pl.has_wrap_cache() && pl.wrap_cache_is_empty());
    let [_, heap_after, gauge_after, cap_after, len_after] =
        pl.wrap_cache_metrics().expect("empty live Rc");
    assert_eq!((heap_after, gauge_after, cap_after, len_after), (box_bytes, box_bytes, 0, 0));
    assert_eq!(ts.paragraphs.wrap_cache_heap_bytes(), box_bytes);

    let hit = unwrap_pl(ts.layout_text(&spec, true, 1.0, Some(220.0), Alignment::Start, None));
    assert!(Rc::ptr_eq(&hit, &pl), "same-width lookup after rest_held_only must reuse exact Rc");
    drop(hit);

    let _ = ts.rest_held_only();
    assert_eq!(ts.paragraphs.wrap_cache_heap_bytes(), box_bytes);

    let prev_tl = TextLayout::Paragraphs(Rc::clone(&pl));
    let widened = unwrap_pl(ts.layout_text(&spec, true, 1.0, Some(340.0), Alignment::Start, Some(&prev_tl)));
    let mut cold_ts = local_text_system();
    let cold = unwrap_pl(cold_ts.layout_text(&spec, true, 1.0, Some(340.0), Alignment::Start, None));
    assert_eq!(
        TextFlow::Paragraphs(&widened).height().to_bits(),
        TextFlow::Paragraphs(&cold).height().to_bits(),
    );
    assert_eq!(
        TextFlow::Paragraphs(&widened).width().to_bits(),
        TextFlow::Paragraphs(&cold).width().to_bits(),
    );
    assert_eq!(
        widened.paragraph_line_offset(widened.paragraphs.len()),
        cold.paragraph_line_offset(cold.paragraphs.len()),
    );
    assert_eq!(snapshot_spans(&widened), snapshot_spans(&cold));
    let [_, w_heap, w_gauge, _, w_len] = widened.wrap_cache_metrics().expect("repopulated wrap_cache");
    assert!(w_heap > box_bytes && w_len > 0 && w_gauge == w_heap);
    assert!(pl.wrap_cache_is_empty());
    assert_eq!(ts.paragraphs.wrap_cache_heap_bytes(), box_bytes + w_heap);
}

#[test]
fn idle_rest_drops_unpinned_wrap_cache_header_and_is_idempotent() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let doc = sample_doc(300);
    let spec = editor_input(&doc, style);

    let mut ts = local_text_system();
    let pl = unwrap_pl(ts.layout_text(&spec, true, 1.0, Some(220.0), Alignment::Start, None));
    let pl_ptr = Rc::as_ptr(&pl);
    let id_before = pl.id();
    let stamp_before = pl.unredacted_geometry_stamp().expect("unredacted");
    assert!(ts.paragraphs.wrap_cache_heap_bytes() > 0);
    drop(pl);
    ts.end_commit();

    let _ = ts.rest();
    assert_eq!(ts.paragraphs.len(), 1);
    assert_eq!(ts.paragraphs.wrap_cache_heap_bytes(), 0);
    let _ = ts.rest();
    assert_eq!(ts.paragraphs.len(), 1);
    assert_eq!(ts.paragraphs.wrap_cache_heap_bytes(), 0);

    let hit = unwrap_pl(ts.layout_text(&spec, true, 1.0, Some(220.0), Alignment::Start, None));
    assert_eq!(Rc::as_ptr(&hit), pl_ptr);
    assert_eq!(hit.id(), id_before);
    assert_eq!(hit.unredacted_geometry_stamp(), Some(stamp_before));
    assert!(!hit.has_wrap_cache(), "unpinned IdleRest must drop empty wrap_cache Rc to None");
    assert!(hit.wrap_cache_metrics().is_none());
    drop(hit);

    let mut ts_held = local_text_system();
    let held = unwrap_pl(ts_held.layout_text(&spec, true, 1.0, Some(220.0), Alignment::Start, None));
    let [box_bytes, heap_before, ..] = held.wrap_cache_metrics().expect("wrap_cache");
    assert!(heap_before > box_bytes);
    ts_held.end_commit();
    let _ = ts_held.rest();
    assert!(held.has_wrap_cache() && held.wrap_cache_is_empty());
    assert_eq!(ts_held.paragraphs.wrap_cache_heap_bytes(), box_bytes);
    let _ = ts_held.rest();
    assert_eq!(ts_held.paragraphs.wrap_cache_heap_bytes(), box_bytes);
}
