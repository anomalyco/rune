//! Regression tests for lazy on-demand line geometry in iOS text sessions (`anomalyco/rune#9949`).

#![forbid(unsafe_code)]

use std::rc::Rc;

use crate::edit::TextEdit;
use crate::text::TextLayout;
use crate::{Cx, El, Env, Ime, Runtime, ScrollSpec, TextStyle, col, text_input};

use super::geometry::{
    caret_rect_for_position, character_range_at_point, closest_position_to_point,
    first_rect_for_range, selection_rects_for_range,
};
use super::session::{SessionManager, sample_runtime_for};

const INTER: &[u8] = include_bytes!("../../../../assets/Inter-Regular.ttf");

struct App {
    doc: TextEdit,
    other: TextEdit,
    width: f32,
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    col()
        .size(1100.0, 470.0)
        .child(
            col()
                .key("scroller")
                .size(1100.0, 300.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    text_input(&s.doc, TextStyle::new(14.0, 400.0))
                        .key("input")
                        .label("Input")
                        .w(s.width)
                        .wrap_anywhere()
                        .caret_blink(false)
                        .on_edit(|st: &mut App| &mut st.doc),
                ),
        )
        .child(
            text_input(&s.other, TextStyle::new(14.0, 400.0))
                .key("other")
                .label("Other")
                .w(200.0)
                .h(40.0)
                .caret_blink(false)
                .on_edit(|st: &mut App| &mut st.other),
        )
}

fn settle(rt: &mut Runtime<App>) {
    for _ in 0..256 {
        let busy = rt.frame(1.0 / 60.0);
        if !busy {
            return;
        }
    }
}

fn make_doc(rows: usize, body: &str, crlf: bool) -> String {
    let mut out = String::with_capacity(rows * 65);
    for i in 0..rows {
        let row = format!("{i:06} {body} {i:06} ");
        out.push_str(&row);
        if row.len() < 63 {
            out.push_str(&" ".repeat(63 - row.len()));
        }
        if crlf && i % 3 == 0 {
            out.push_str("\r\n");
        } else {
            out.push('\n');
        }
    }
    out
}

fn sync(rt: &mut Runtime<App>, mgr: &mut SessionManager) -> (bool, bool, usize) {
    let snap = sample_runtime_for(rt.core_mut(), mgr.active());
    let (reused, lazy) = (snap.reused_lines(), snap.is_lazy_lines());
    let out = mgr.sync(snap);
    (reused, lazy, out.effects.len())
}

#[test]
fn large_edit_and_undo_stay_lazy_and_match_eager_queries_including_offscreen_and_arrows() {
    let _fonts = crate::text::with_fonts(&[INTER], ("Inter", "Inter"));
    for (label, body, crlf) in [
        ("plain", "code and text", false),
        ("arrow", "x=>x and x->x", false),
        ("mixed_crlf", "x=>x draft", true),
    ] {
        let text = make_doc(2_048, body, crlf);
        assert!(text.len() > 64 * 1024);
        let mut rt = Runtime::with_text(
            App { doc: TextEdit::new(&text), other: TextEdit::new("other"), width: 1080.0 },
            view,
            (1100.0, 470.0),
            Env::new(true, 1.333),
            crate::text::TextSystem::new(&[INTER], ("Inter", "Inter")),
        );
        rt.set_system_caret_blink(None);
        rt.frame(0.0);
        rt.update(|s, tx| {
            s.doc.set_caret(0);
            tx.focus("input", false);
        });
        settle(&mut rt);

        let mut mgr = SessionManager::default();
        let (reused0, lazy0, eff0) = sync(&mut rt, &mut mgr);
        assert!(!reused0 && lazy0 && eff0 == 1, "{label}: initial sync must be lazy");
        let active0 = mgr.active().expect("active");
        assert!(active0.is_lazy_lines() && active0.lines.is_empty());
        assert_eq!(active0.materialized_line_count(), 0, "{label}: 0 lines built before queries");

        // Unchanged resample reuses with 0 effects; selection-only reuses with 1 effect.
        assert_eq!(sync(&mut rt, &mut mgr), (true, false, 0), "{label}: unchanged reuse");
        rt.update(|s, _| s.doc.set_selection(7, 11));
        settle(&mut rt);
        assert_eq!(sync(&mut rt, &mut mgr), (true, false, 1), "{label}: selection reuse");

        // One-row edit invalidates reuse but builds 0 lines during sample + sync.
        rt.ime(Ime::Commit("Q".into()));
        settle(&mut rt);
        let (reused_e, lazy_e, eff_e) = sync(&mut rt, &mut mgr);
        assert!(!reused_e && lazy_e && eff_e == 1, "{label}: edit must produce lazy snapshot");
        assert_eq!(
            mgr.active().expect("active").materialized_line_count(),
            0,
            "{label}: edit must not materialize lines during sync",
        );

        // Compare on-demand queries against full eager `focused_field_lines()` (caret, first_rect,
        // selection_rects, closest_position_to_point, character_range_at_point) across visible,
        // distant offscreen, above-top, below-bottom, and trailing blank line.
        let eager = rt.core().focused_field_lines().expect("eager lines");
        let active = mgr.active().expect("active");
        let doc = &active.doc;
        let fb = active.caret_rect;
        let u16_len = doc.utf16_len();
        for pos in [0, 1, 7, 8, 9, 10, 12, u16_len / 2, u16_len.saturating_sub(1), u16_len] {
            let got = active.caret_rect_for_position(pos);
            let want = caret_rect_for_position(doc, &eager, fb, pos);
            assert_eq!(got.map(f32::to_bits), want.map(f32::to_bits), "{label}: caret({pos})");
        }
        for (a, b) in [(0, 4), (7, 11), (10, 140), (u16_len.saturating_sub(20), u16_len)] {
            assert_eq!(
                active.first_rect_for_range(a, b).map(f32::to_bits),
                first_rect_for_range(doc, &eager, fb, a, b).map(f32::to_bits),
                "{label}: first_rect({a}..{b})",
            );
            assert_eq!(
                active.selection_rects_for_range(a, b),
                selection_rects_for_range(doc, &eager, a, b),
                "{label}: sel({a}..{b})",
            );
        }
        let first_y = eager.first().expect("first").rect[1];
        let mid_line = &eager[eager.len() / 2];
        let last_line = eager.last().expect("last");
        for pt in [
            (10.0_f32, first_y - 500.0),
            (48.0, mid_line.rect[1] + mid_line.rect[3] * 0.5),
            (48.0, mid_line.rect[1] - 0.1),
            (48.0, last_line.rect[1] + last_line.rect[3] * 0.5),
            (200.0, last_line.rect[1] + 5000.0),
        ] {
            assert_eq!(
                active.closest_position_to_point(pt, None),
                closest_position_to_point(doc, &eager, pt, None),
                "{label}: closest({pt:?})",
            );
            assert_eq!(
                active.character_range_at_point(pt),
                character_range_at_point(doc, &eager, pt),
                "{label}: char_range({pt:?})",
            );
        }
        assert!(
            active.materialized_line_count() < 128,
            "{label}: expected bounded materialized lines, got {}",
            active.materialized_line_count(),
        );

        // Undo also stays lazy with 0 lines built during sample + sync.
        rt.update(|s, _| { let _ = s.doc.undo(); });
        settle(&mut rt);
        let (reused_u, lazy_u, _) = sync(&mut rt, &mut mgr);
        assert!(!reused_u && lazy_u, "{label}: undo must stay lazy");
        assert_eq!(mgr.active().expect("active").materialized_line_count(), 0, "{label}: undo 0 built");
    }
}

#[test]
fn lazy_session_drops_retained_layout_on_blur_focus_switch_security_and_close_all() {
    let _fonts = crate::text::with_fonts(&[INTER], ("Inter", "Inter"));
    let text = make_doc(1_200, "code and text", false);
    let weak_of = |rt: &Runtime<App>| {
        let idx = rt.core().tree.nodes.iter().position(|n| n.named("input")).expect("input");
        match rt.core().tree.nodes[idx].text_layout() {
            Some(TextLayout::Paragraphs(pl)) => Rc::downgrade(pl),
            _ => panic!("expected ParagraphLayout"),
        }
    };
    let make_focused = || {
        let mut rt = Runtime::with_text(
            App { doc: TextEdit::new(&text), other: TextEdit::new("o"), width: 1080.0 },
            view,
            (1100.0, 470.0),
            Env::new(true, 1.333),
            crate::text::TextSystem::new(&[INTER], ("Inter", "Inter")),
        );
        rt.set_system_caret_blink(None);
        rt.frame(0.0);
        rt.update(|s, tx| { s.doc.set_caret(0); tx.focus("input", false); });
        settle(&mut rt);
        let mut mgr = SessionManager::default();
        assert!(sync(&mut rt, &mut mgr).1);
        (rt, mgr)
    };
    let drop_rt_caches = |rt: &mut Runtime<App>| {
        rt.core_mut().text.end_commit();
        let _ = rt.core_mut().text.rest();
        rt.core_mut().text.flush_retired_paragraphs();
    };

    // 1. Focus switch.
    let (mut rt, mut mgr) = make_focused();
    let w = weak_of(&rt);
    rt.update(|s, tx| { s.doc = TextEdit::new("small"); tx.focus("other", false); });
    settle(&mut rt);
    let _ = sync(&mut rt, &mut mgr);
    drop_rt_caches(&mut rt);
    assert!(w.upgrade().is_none(), "focus switch must drop lazy layout");

    // 2. Blur.
    let (mut rt, mut mgr) = make_focused();
    let w = weak_of(&rt);
    rt.update(|s, tx| { s.doc = TextEdit::new("small"); tx.blur(); });
    settle(&mut rt);
    let _ = sync(&mut rt, &mut mgr);
    drop_rt_caches(&mut rt);
    assert!(w.upgrade().is_none(), "blur must drop lazy layout");

    // 3. Security transition.
    let (mut rt, mut mgr) = make_focused();
    let w = weak_of(&rt);
    rt.update(|s, _| s.doc.set_secure(true));
    settle(&mut rt);
    let _ = sync(&mut rt, &mut mgr);
    assert!(mgr.active().expect("secure").has_no_lines());
    drop_rt_caches(&mut rt);
    assert!(w.upgrade().is_none(), "security transition must drop lazy layout");

    // 4. close_all.
    let (rt, mut mgr) = make_focused();
    let w = weak_of(&rt);
    let _ = mgr.close_all();
    drop(rt);
    assert!(w.upgrade().is_none(), "close_all must drop lazy layout");
}

#[test]
fn weak_ref_preserves_strong_count_and_supports_detach_rebind_and_stale_fallback() {
    let _fonts = crate::text::with_fonts(&[INTER], ("Inter", "Inter"));
    let text = make_doc(1_200, "code and text", false);
    let mut rt = Runtime::with_text(
        App { doc: TextEdit::new(&text), other: TextEdit::new("o"), width: 1080.0 },
        view,
        (1100.0, 470.0),
        Env::new(true, 1.333),
        crate::text::TextSystem::new(&[INTER], ("Inter", "Inter")),
    );
    rt.set_system_caret_blink(None);
    rt.frame(0.0);
    rt.update(|s, tx| { s.doc.set_caret(0); tx.focus("input", false); });
    settle(&mut rt);

    let counts = |rt: &Runtime<App>| {
        let idx = rt.core().focused_index().expect("focused");
        match rt.core().tree.nodes[idx].text_layout() {
            Some(TextLayout::Paragraphs(pl)) => (Rc::strong_count(pl), Rc::weak_count(pl)),
            _ => panic!("expected ParagraphLayout"),
        }
    };
    let (sc0, wc0) = counts(&rt);
    let mut mgr = SessionManager::default();
    let (reused, lazy, _) = sync(&mut rt, &mut mgr);
    assert!(!reused && lazy);
    let (sc1, wc1) = counts(&rt);
    assert_eq!(sc1, sc0, "lazy session must not elevate Rc::strong_count");
    assert_eq!(wc1, wc0 + 1, "lazy session holds a single Weak handle");

    // A query upgrades only temporarily and never leaves an extra strong ref behind.
    let active = mgr.active().expect("active");
    let sid = active.id;
    let c7 = active.caret_rect_for_position(7);
    assert_eq!(counts(&rt).0, sc0);

    // Detaching drops weak_count back to 0 (enabling in-place fill and eviction); queries while
    // detached fall back safely without panicking, and rebind restores exact geometry.
    mgr.detach_layout_refs();
    assert_eq!(counts(&rt), (sc0, wc0));
    let detached = mgr.active().expect("active");
    assert!(detached.needs_layout_rebind());
    assert_eq!(detached.selection_rects_for_range(0, 10), Vec::new());
    assert_eq!(detached.character_range_at_point((10.0, 10.0)), None);
    assert!(detached.all_lines().is_empty());
    let _ = detached.caret_rect_for_position(7);
    let _ = detached.closest_position_to_point((10.0, 10.0), None);

    mgr.rebind_active_from(sid, rt.core());
    let rebound = mgr.active().expect("active");
    assert!(!rebound.needs_layout_rebind());
    assert_eq!(rebound.caret_rect_for_position(7).map(f32::to_bits), c7.map(f32::to_bits));

    // Detach followed by an unchanged sync rebinds via Reused without copying.
    let ptr0 = rebound.lines_ptr();
    mgr.detach_layout_refs();
    assert_eq!(sync(&mut rt, &mut mgr), (true, false, 0));
    assert!(!mgr.active().expect("active").needs_layout_rebind());
    assert_eq!(mgr.active().expect("active").lines_ptr(), ptr0);

    // Stale/mutated layout prevents rebind and keeps needs_layout_rebind true.
    mgr.detach_layout_refs();
    rt.ime(Ime::Commit("Z".into()));
    settle(&mut rt);
    mgr.rebind_active_from(sid, rt.core());
    assert!(mgr.active().expect("active").needs_layout_rebind(), "edited layout must not rebind to stale stamp");
}

#[test]
fn lazy_lines_cover_multiline_selection_wrap_blanks_cache_eviction_and_raw_word_starts() {
    let _fonts = crate::text::with_fonts(&[INTER], ("Inter", "Inter"));
    assert!(crate::runtime::semantic::hooks::supports_text_piece_lines());

    // 1. Multi-paragraph selection (>= 5 rows inside IME window) + 33rd-slice cache eviction.
    let text = make_doc(1_200, "alpha beta", false);
    let mut rt = Runtime::with_text(
        App { doc: TextEdit::new(&text), other: TextEdit::new("o"), width: 1080.0 },
        view,
        (1100.0, 470.0),
        Env::new(true, 1.333),
        crate::text::TextSystem::new(&[INTER], ("Inter", "Inter")),
    );
    rt.set_system_caret_blink(None);
    rt.frame(0.0);
    rt.update(|s, tx| { s.doc.set_caret(0); tx.focus("input", false); });
    settle(&mut rt);
    let mut mgr = SessionManager::default();
    assert!(sync(&mut rt, &mut mgr).1);
    let eager = rt.core().focused_field_lines().expect("eager");
    let active = mgr.active().expect("active");
    let doc = &active.doc;
    let sel_got = active.selection_rects_for_range(10, 340);
    let sel_want = selection_rects_for_range(doc, &eager, 10, 340);
    assert!(sel_got.len() >= 5, "expected >= 5 selection rects, got {}", sel_got.len());
    assert_eq!(sel_got, sel_want);

    // Query 40 distinct rows past the 32-slice cache capacity (rows 100..140 in the waiting run).
    let row0_pt = (20.0_f32, eager[100].rect[1] + eager[100].rect[3] * 0.5);
    for r in 100..140usize {
        let pt = (20.0_f32, eager[r].rect[1] + eager[r].rect[3] * 0.5);
        assert_eq!(
            active.closest_position_to_point(pt, None),
            closest_position_to_point(doc, &eager, pt, None),
        );
    }
    assert!(active.cached_slice_count() <= 32, "cache must stay bounded at 32, got {}", active.cached_slice_count());
    let built_before = active.materialized_line_count();
    assert_eq!(
        active.closest_position_to_point(row0_pt, None),
        closest_position_to_point(doc, &eager, row0_pt, None),
    );
    assert!(active.materialized_line_count() > built_before, "evicted slice must rebuild on re-query");

    // Raw a11y plain_piece_lines matches eager runs::lines including word_starts across pieces.
    {
        let idx = rt.core().focused_index().expect("focused");
        let Some(TextLayout::Paragraphs(pl)) = rt.core().tree.nodes[idx].text_layout() else { panic!() };
        let full = crate::a11y::text::runs::lines(crate::text::TextFlow::Paragraphs(pl), &text, &[], 1.333, [0.0, 0.0]);
        let mut cursor = 0usize;
        for (pi, piece) in crate::text::TextFlow::Paragraphs(pl).pieces().enumerate() {
            let (got, ok) = crate::runtime::semantic::hooks::text_piece_lines(pl, piece, &text, 1.333, [0.0, 0.0], None, pi > 0);
            assert!(ok);
            for g in &got {
                assert_eq!(g.range, full[cursor].range);
                assert_eq!(g.word_starts, full[cursor].word_starts, "word_starts mismatch at line {cursor}");
                cursor += 1;
            }
        }
        assert_eq!(cursor, full.len());
    }

    // 2. Wrapped narrow rows + blank rows match eager geometry.
    let mut mixed = String::new();
    for i in 0..600usize {
        if i % 15 == 0 {
            mixed.push_str("\n\n");
        } else {
            mixed.push_str(&format!("{i:04} hello world x=>x arrow x->x wrap test line\n"));
        }
    }
    let mut rt_w = Runtime::with_text(
        App { doc: TextEdit::new(&mixed), other: TextEdit::new("o"), width: 140.0 },
        view,
        (200.0, 300.0),
        Env::new(true, 1.333),
        crate::text::TextSystem::new(&[INTER], ("Inter", "Inter")),
    );
    rt_w.set_system_caret_blink(None);
    rt_w.frame(0.0);
    rt_w.update(|s, tx| { s.doc.set_caret(0); tx.focus("input", false); });
    settle(&mut rt_w);
    let mut mgr_w = SessionManager::default();
    assert!(sync(&mut rt_w, &mut mgr_w).1, "wrapped + blank doc must be lazy");
    let eager_w = rt_w.core().focused_field_lines().expect("eager_w");
    let active_w = mgr_w.active().expect("active_w");
    assert_eq!(active_w.materialized_line_count(), 0);
    let doc_w = &active_w.doc;
    let fb_w = active_w.caret_rect;
    for pos in [0, 1, 2, 10, 45, 90, doc_w.utf16_len().min(300)] {
        assert_eq!(
            active_w.caret_rect_for_position(pos).map(f32::to_bits),
            caret_rect_for_position(doc_w, &eager_w, fb_w, pos).map(f32::to_bits),
            "wrapped caret({pos})",
        );
    }
    for &idx in &[0usize, 1, eager_w.len() / 2, eager_w.len() - 1] {
        let ln = &eager_w[idx];
        let pt = (24.0_f32, ln.rect[1] + ln.rect[3] * 0.5);
        assert_eq!(
            active_w.closest_position_to_point(pt, None),
            closest_position_to_point(doc_w, &eager_w, pt, None),
            "wrapped closest[{idx}]",
        );
    }

    // 3. Single shaped paragraph wrapping to >= 256 visual lines activates lazy mode via visual_lines.
    let single_long = "word ".repeat(6_000);
    let mut rt_s = Runtime::with_text(
        App { doc: TextEdit::new(&single_long), other: TextEdit::new("o"), width: 140.0 },
        view,
        (200.0, 300.0),
        Env::new(true, 1.0),
        crate::text::TextSystem::new(&[INTER], ("Inter", "Inter")),
    );
    rt_s.set_system_caret_blink(None);
    rt_s.frame(0.0);
    rt_s.update(|s, tx| { s.doc.set_caret(0); tx.focus("input", false); });
    settle(&mut rt_s);
    let mut mgr_s = SessionManager::default();
    assert!(sync(&mut rt_s, &mut mgr_s).1, "single long wrapped paragraph (>= 256 visual lines) must be lazy");
    assert_eq!(mgr_s.active().expect("active_s").materialized_line_count(), 0);
}