use super::*;
use crate::{LiveText, TextStyle};

#[test]
fn relayout_after_text_epoch_change_reshapes_cjk_text_and_bumps_paint_epoch() {
    struct State {
        live_authored: LiveText,
        live_latched: LiveText,
        live_wrapped: LiveText,
        live_trunc: LiveText,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        ran();
        col()
            .w_full()
            .h_full()
            .child(text("\u{6F22}").key("live_authored").live_text(&s.live_authored))
            .child(text("000.00").key("live_latched").live_text(&s.live_latched))
            .child(text("\u{6F22} \u{6F22}\u{5B57}").key("live_wrapped").w(120.0).wrap().live_text(&s.live_wrapped))
            .child(text("\u{6F22}\u{6F22}\u{5B57}\u{5B57}\u{6F22}\u{5B57}").key("live_trunc").w(36.0).truncate().live_text(&s.live_trunc))
            .child(text("\u{6F22}").key("static_cjk"))
            .child(text("\u{6F22}\n\u{5B57}").key("para_cjk").w(120.0).wrap().selectable(true))
    }

    let state = State {
        live_authored: LiveText::new("\u{6F22}"),
        live_latched: LiveText::new("\u{6F22}"),
        live_wrapped: LiveText::new("\u{6F22} \u{6F22}\u{5B57}"),
        live_trunc: LiveText::new("\u{6F22}\u{6F22}\u{5B57}\u{5B57}\u{6F22}\u{5B57}"),
    };
    let mut rt = Runtime::new(state, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let keys = ["live_authored", "live_latched", "live_wrapped", "live_trunc", "static_cjk", "para_cjk"];
    let epoch0 = rt.text.text_epoch();
    // Keep the old TextLayout Rcs alive across relayout so the allocator cannot reuse a freed
    // RcBox address for a newly shaped layout (macOS malloc LIFO ABA).
    let before: Vec<(crate::text::TextLayout, u32)> = keys
        .iter()
        .map(|k| {
            let n = node(&rt, k);
            let layout = n.text_layout().expect("laid out").clone();
            assert_eq!(n.text_epoch(), epoch0, "{k} must record initial text_epoch");
            (layout, n.epoch)
        })
        .collect();

    // Switch font families directly on this runtime's TextSystem (calls drop_shaped(), incrementing
    // text_epoch) and trigger the same relayout flags `follow_font_families()` sets.
    let (orig_sans, orig_mono) = {
        let (s, m) = rt.text.families();
        (s.to_owned(), m.to_owned())
    };
    let next_sans = if orig_sans == "monospace" { "sans-serif" } else { "monospace" };
    assert!(rt.core_mut().text.set_families(next_sans, &orig_mono));
    let epoch1 = rt.text.text_epoch();
    assert_ne!(epoch1, epoch0, "set_families must advance text_epoch via drop_shaped");
    rt.core_mut().commit.layout.mark_all_dirty();
    rt.core_mut().commit.relayout = true;

    let relayouts0 = rt.stats.relayouts;
    assert_eq!(views(|| { rt.frame(1.0 / 60.0); }), 0, "font-change relayout must take CommitKind::Relayout");
    assert_eq!(rt.stats.relayouts, relayouts0 + 1);

    let after: Vec<(usize, u32)> = keys
        .iter()
        .zip(&before)
        .map(|(k, (old_layout, old_epoch))| {
            let n = node(&rt, k);
            let addr = n.text_layout().expect("re-laid out").address();
            assert_eq!(n.text_epoch(), epoch1, "{k} must record new text_epoch after relayout");
            assert_ne!(addr, old_layout.address(), "{k} must re-shape instead of reusing stale layout");
            assert_ne!(n.epoch, *old_epoch, "{k} must bump PaintKeep epoch so stale quads cannot copy");
            (addr, n.epoch)
        })
        .collect();
    drop(before);

    // A subsequent resize with the same text_epoch still keeps valid LiveText layouts and epochs.
    assert_eq!(resize(&mut rt, 380.0, 1.0), 0);
    for (idx, k) in ["live_authored", "live_latched"].iter().enumerate() {
        let n = node(&rt, k);
        assert_eq!(n.text_epoch(), epoch1);
        assert_eq!(n.text_layout().unwrap().address(), after[idx].0, "{k} keeps layout when text_epoch is unchanged");
        assert_eq!(n.epoch, after[idx].1, "{k} keeps PaintKeep epoch when text_epoch is unchanged");
    }

    // Restore thread-local measure families.
    let _ = rt.core_mut().text.set_families(&orig_sans, &orig_mono);
}

#[test]
fn relayout_after_text_epoch_change_invalidates_tabular_and_placeholder_size() {
    struct State {
        val: LiveText,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        ran();
        let style = TextStyle::new(12.0, 400.0).features("'tnum' 1");
        col().w_full().h_full().child(
            text("000.00 bar")
                .key("cell")
                .font(style)
                .live_text(&s.val),
        )
    }

    let val = LiveText::new("100.00 bar");
    let handle = val.clone();
    let mut rt = Runtime::new(State { val }, view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    handle.set("200.00 bar");
    rt.frame(1.0 / 60.0);
    handle.set("300.00 bar");
    rt.frame(1.0 / 60.0);

    let epoch0 = rt.text.text_epoch();
    let cell0 = node(&rt, "cell");
    let layout0 = cell0.text_layout().expect("laid out").clone();
    let paint_epoch0 = cell0.epoch;
    assert_eq!(cell0.text_epoch(), epoch0);
    let ph_epoch0 = cell0
        .cold
        .get()
        .and_then(|c| c.live_placeholder.as_deref())
        .and_then(|p| p.single_line_size)
        .map(|(_, ep, _, _)| ep);
    assert_eq!(ph_epoch0, Some(epoch0), "placeholder single_line_size must record shaping epoch");

    let (orig_sans, orig_mono) = {
        let (s, m) = rt.text.families();
        (s.to_owned(), m.to_owned())
    };
    let next_sans = if orig_sans == "monospace" { "sans-serif" } else { "monospace" };
    assert!(rt.core_mut().text.set_families(next_sans, &orig_mono));
    let epoch1 = rt.text.text_epoch();
    assert_ne!(epoch1, epoch0);
    rt.core_mut().commit.layout.mark_all_dirty();
    rt.core_mut().commit.relayout = true;

    let relayouts0 = rt.stats.relayouts;
    assert_eq!(views(|| { rt.frame(1.0 / 60.0); }), 0);
    assert_eq!(rt.stats.relayouts, relayouts0 + 1);

    let cell1 = node(&rt, "cell");
    assert_eq!(cell1.text_epoch(), epoch1);
    assert_ne!(cell1.text_layout().unwrap().address(), layout0.address(), "latched tabular LiveText must re-shape");
    assert_ne!(cell1.epoch, paint_epoch0, "latched tabular LiveText must bump PaintKeep epoch");
    assert!(
        cell1.cold.get().is_none_or(|c| c.tabular_layout.is_none()),
        "stale tabular_layout from old font epoch must be cleared on relayout",
    );

    let _ = rt.core_mut().text.set_families(&orig_sans, &orig_mono);
}

#[test]
fn relayout_marks_stale_text_epoch_leaves_dirty_after_language_drop_shaped() {
    struct State {
        live: LiveText,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        ran();
        col()
            .w_full()
            .h_full()
            .child(text("\u{6F22}").key("live_han").live_text(&s.live))
            .child(text("\u{6F22}").key("static_han"))
    }

    let mut rt = Runtime::new(State { live: LiveText::new("\u{6F22}") }, view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let epoch0 = rt.text.text_epoch();
    let live0 = (node(&rt, "live_han").text_layout().unwrap().clone(), node(&rt, "live_han").epoch);
    let stat0 = (node(&rt, "static_han").text_layout().unwrap().clone(), node(&rt, "static_han").epoch);

    // Trigger drop_shaped() via per-instance set_language without touching mark_all_dirty().
    let ja = crate::text::Language::parse("ja").ok();
    assert!(rt.core_mut().text.set_language(ja));
    let epoch1 = rt.text.text_epoch();
    assert_ne!(epoch1, epoch0);
    rt.core_mut().commit.relayout = true;

    let relayouts0 = rt.stats.relayouts;
    assert_eq!(views(|| { rt.frame(1.0 / 60.0); }), 0);
    assert_eq!(rt.stats.relayouts, relayouts0 + 1);

    let epoch_after = rt.text.text_epoch();
    assert!(epoch_after >= epoch1);
    let live1 = node(&rt, "live_han");
    let stat1 = node(&rt, "static_han");
    assert_eq!(live1.text_epoch(), epoch_after);
    assert_ne!(live1.text_layout().unwrap().address(), live0.0.address());
    assert_ne!(live1.epoch, live0.1);
    assert_eq!(stat1.text_epoch(), epoch_after);
    assert_ne!(stat1.text_layout().unwrap().address(), stat0.0.address());
    assert_ne!(stat1.epoch, stat0.1);
}

fn node_notdef_count<S: 'static>(rt: &Runtime<S>, key: &str) -> (usize, usize) {
    let n = node(rt, key);
    let crate::text::TextLayout::Single(layout) = n.text_layout().expect("single text layout") else {
        panic!("expected single text layout for {key}");
    };
    let mut total = 0usize;
    let mut notdef = 0usize;
    for line in layout.lines() {
        for item in line.items() {
            if let crate::text::PositionedItem::GlyphRun(gr) = item {
                for g in gr.glyphs() {
                    total += 1;
                    if g.id == 0 {
                        notdef += 1;
                    }
                }
            }
        }
    }
    (total, notdef)
}

#[test]
fn runtime_automatically_relayouts_when_text_epoch_advances_without_explicit_relayout() {
    struct State {
        live: LiveText,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        ran();
        col()
            .w_full()
            .h_full()
            .child(text("\u{6F22}").key("live_han").live_text(&s.live))
            .child(text("\u{6F22}").key("static_han"))
    }

    let mut rt = Runtime::new(State { live: LiveText::new("\u{6F22}") }, view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let epoch0 = rt.text.text_epoch();
    let live0 = (node(&rt, "live_han").text_layout().unwrap().clone(), node(&rt, "live_han").epoch);
    let stat0 = (node(&rt, "static_han").text_layout().unwrap().clone(), node(&rt, "static_han").epoch);

    // Advance text_epoch directly without setting commit.relayout or mark_all_dirty().
    let ja = crate::text::Language::parse("ja").ok();
    assert!(rt.core_mut().text.set_language(ja));
    let epoch1 = rt.text.text_epoch();
    assert_ne!(epoch1, epoch0);

    let relayouts0 = rt.stats.relayouts;
    assert_eq!(views(|| { rt.frame(1.0 / 60.0); }), 0, "text_epoch change must commit via Relayout");
    assert_eq!(rt.stats.relayouts, relayouts0 + 1);

    let epoch_after = rt.text.text_epoch();
    assert!(epoch_after >= epoch1);
    let live1 = node(&rt, "live_han");
    let stat1 = node(&rt, "static_han");
    assert_eq!(live1.text_epoch(), epoch_after);
    assert_ne!(live1.text_layout().unwrap().address(), live0.0.address());
    assert_ne!(live1.epoch, live0.1);
    assert_eq!(stat1.text_epoch(), epoch_after);
    assert_ne!(stat1.text_layout().unwrap().address(), stat0.0.address());
    assert_ne!(stat1.epoch, stat0.1);
}

#[test]
fn sync_cjk_fallback_on_later_widget_invalidates_earlier_memoized_notdef_sidebar() {
    struct State {
        show_card: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        ran();
        let sidebar = memo("sidebar", 0u8, || {
            col().w(180.0).child(text("字体修复issue").key("sidebar_title"))
        });
        let mut root = col().w_full().h_full().child(sidebar);
        if s.show_card {
            root = root.child(text("中文测试").key("quota_card"));
        }
        root
    }

    let mut rt = Runtime::new(State { show_card: false }, view, (320.0, 200.0), Env::new(true, 1.0));
    // Frame 0: async fallbacks enabled without draining -> sidebar shapes CJK as `.notdef`.
    rt.core_mut().text.set_async_fallback_waker(Some(std::sync::Arc::new(|| {})));
    rt.frame(0.0);

    let (early_total, early_notdef) = node_notdef_count(&rt, "sidebar_title");
    if early_notdef == 0 {
        return;
    }
    assert_eq!((early_total, early_notdef), (9, 4));
    let epoch0 = rt.text.text_epoch();
    let sidebar_paint0 = node(&rt, "sidebar_title").epoch;

    // Frame 1: disable async waker so the newly mounted later widget takes the synchronous CJK
    // registration path while the earlier sidebar stays memo-reused.
    rt.core_mut().text.set_async_fallback_waker(None);
    rt.state.show_card = true;
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    let (_, card_notdef) = node_notdef_count(&rt, "quota_card");
    if card_notdef > 0 {
        return;
    }
    assert!(rt.text.text_epoch() > epoch0, "sync CJK fallback must advance text_epoch");

    // Earlier sidebar title must re-shape with zero `.notdef` and bump its PaintKeep epoch.
    if rt.core().stale() {
        rt.frame(1.0 / 60.0);
    }
    let (after_total, after_notdef) = node_notdef_count(&rt, "sidebar_title");
    assert_eq!((after_total, after_notdef), (9, 0), "earlier memoized sidebar title must clear .notdef");
    assert_eq!(node(&rt, "sidebar_title").text_epoch(), rt.text.text_epoch());
    assert_ne!(node(&rt, "sidebar_title").epoch, sidebar_paint0, "sidebar PaintKeep epoch must bump");
}

#[test]
fn sync_cjk_fallback_during_live_text_latch_schedules_relayout_for_earlier_nodes() {
    struct State {
        live: LiveText,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        ran();
        col()
            .w_full()
            .h_full()
            .child(text("字体修复issue").key("sidebar_title"))
            .child(text("ASCII").key("live_card").live_text(&s.live))
    }

    let live = LiveText::new("ASCII");
    let handle = live.clone();
    let mut rt = Runtime::new(State { live }, view, (320.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().text.set_async_fallback_waker(Some(std::sync::Arc::new(|| {})));
    rt.frame(0.0);

    let (early_total, early_notdef) = node_notdef_count(&rt, "sidebar_title");
    if early_notdef == 0 {
        return;
    }
    assert_eq!((early_total, early_notdef), (9, 4));
    let epoch0 = rt.text.text_epoch();
    let sidebar_paint0 = node(&rt, "sidebar_title").epoch;

    // Frame 1: no view commit — only LiveText updates with CJK and registers CJK synchronously.
    rt.core_mut().text.set_async_fallback_waker(None);
    handle.set("中文测试");
    assert_eq!(views(|| { rt.frame(1.0 / 60.0); }), 0);

    let (_, live_notdef) = node_notdef_count(&rt, "live_card");
    if live_notdef > 0 {
        return;
    }
    assert!(rt.text.text_epoch() > epoch0, "LiveText sync CJK fallback must advance text_epoch");
    assert!(rt.core().stale(), "runtime must schedule relayout after mid-frame text_epoch change");
    assert!(!rt.core().rests(), "runtime must not rest while earlier text nodes are from an older epoch");

    // Frame 2: automatic Relayout re-shapes the earlier sidebar title and settles cleanly.
    let relayouts0 = rt.stats.relayouts;
    assert_eq!(views(|| { rt.frame(1.0 / 60.0); }), 0);
    assert_eq!(rt.stats.relayouts, relayouts0 + 1);
    let (after_total, after_notdef) = node_notdef_count(&rt, "sidebar_title");
    assert_eq!((after_total, after_notdef), (9, 0));
    assert_eq!(node(&rt, "sidebar_title").text_epoch(), rt.text.text_epoch());
    assert_ne!(node(&rt, "sidebar_title").epoch, sidebar_paint0);
    assert!(rt.core().rests());
}

#[test]
fn follow_font_families_requests_redraw_once_per_uncommitted_text_epoch() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().child(text("hello").key("label"))
    }

    let mut rt = Runtime::new((), view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core_mut().follow_font_families());

    let epoch0 = rt.text.text_epoch();
    let ja = crate::text::Language::parse("ja").ok();
    assert!(rt.core_mut().text.set_language(ja));
    let epoch1 = rt.text.text_epoch();
    assert_ne!(epoch1, epoch0);

    // Covered/hidden turns poll follow_font_families without committing: only the first asks for a
    // redraw, while relayout stays armed for when the window becomes visible again.
    assert!(rt.core_mut().follow_font_families());
    assert!(rt.core().commit.relayout);
    assert!(!rt.core_mut().follow_font_families());
    assert!(!rt.core_mut().follow_font_families());
    assert!(rt.core().commit.relayout);
    assert!(rt.core().text_epoch_behind());

    // A newer epoch while still uncommitted requests one more redraw, then settles again.
    assert!(rt.core_mut().text.set_language(None));
    let epoch2 = rt.text.text_epoch();
    assert_ne!(epoch2, epoch1);
    assert!(rt.core_mut().follow_font_families());
    assert!(!rt.core_mut().follow_font_families());
    assert!(rt.core().commit.relayout);

    // Once uncovered, the next frame relayouts to the latest epoch and clears the lag.
    let relayouts0 = rt.stats.relayouts;
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.relayouts, relayouts0 + 1);
    assert!(!rt.core().text_epoch_behind());
    assert_eq!(node(&rt, "label").text_epoch(), rt.text.text_epoch());
    assert!(!rt.core_mut().follow_font_families());
}