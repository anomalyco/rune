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
        if !busy && !rt.core().text_fill_due() && !rt.core().text.has_retired_paragraphs() {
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
    let (mut rt, mut mgr) = make_focused();
    let w = weak_of(&rt);
    let _ = mgr.close_all();
    drop(rt);
    assert!(w.upgrade().is_none(), "close_all must drop lazy layout");
}