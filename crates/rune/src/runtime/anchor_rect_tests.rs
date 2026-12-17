//! Explicit-rect anchored overlays (`El::anchored_rect`, `El::anchored_rect_fit`,
//! `El::anchored_scope`): placement across all 4 sides x 3 aligns, flip/fit/margin/round,
//! forward-referenced & scrolled boundaries, dynamic `Cx::caret`, `Cx::anchor_placement`, RTL
//! mirroring, adversarial non-finite/negative/overflow rects, text selection visibility, and
//! modal focus/layer scoping.
use std::cell::Cell;

use super::*;
use crate::el::{Align, Direction, ScrollSpec, Side};
use crate::{Cx, El, Env, Key, KeyEvent, Mods, TextEdit, TextStyle, col, el, text, text_input};

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> crate::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

#[test]
fn anchored_rect_all_sides_and_aligns() {
    #[derive(Clone, Copy)]
    struct S {
        side: Side,
        align: Align,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(400.0, 300.0).child(
            col()
                .key("pop")
                .size(80.0, 40.0)
                .anchored_rect([160.0, 120.0, 40.0, 20.0], s.side, s.align, 6.0),
        )
    }

    let cases = [
        (Side::Bottom, Align::Start, [160.0, 146.0, 80.0, 40.0]),
        (Side::Bottom, Align::Center, [140.0, 146.0, 80.0, 40.0]),
        (Side::Bottom, Align::End, [120.0, 146.0, 80.0, 40.0]),
        (Side::Top, Align::Start, [160.0, 74.0, 80.0, 40.0]),
        (Side::Top, Align::Center, [140.0, 74.0, 80.0, 40.0]),
        (Side::Top, Align::End, [120.0, 74.0, 80.0, 40.0]),
        (Side::Right, Align::Start, [206.0, 120.0, 80.0, 40.0]),
        (Side::Right, Align::Center, [206.0, 110.0, 80.0, 40.0]),
        (Side::Right, Align::End, [206.0, 100.0, 80.0, 40.0]),
        (Side::Left, Align::Start, [74.0, 120.0, 80.0, 40.0]),
        (Side::Left, Align::Center, [74.0, 110.0, 80.0, 40.0]),
        (Side::Left, Align::End, [74.0, 100.0, 80.0, 40.0]),
    ];

    for (side, align, expected) in cases {
        let mut rt = Runtime::new(S { side, align }, view, (400.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let r = rt.presented("pop").unwrap().0;
        assert_eq!(r, expected, "side={side:?} align={align:?}");
    }
}

#[test]
fn anchored_rect_flip_fit_margin_and_round() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(300.0, 200.0)
            // Bottom overflows -> flips Top; Start overflows right -> flips End; margin 10.
            .child(
                col()
                    .key("flipped")
                    .size(100.0, 60.0)
                    .anchored_rect([240.0, 160.0, 20.0, 20.0], Side::Bottom, Align::Start, 4.0)
                    .anchored_margin(10.0),
            )
            // Fits on neither side -> shrinks height and width inside margins.
            .child(
                col()
                    .key("fitted")
                    .size(400.0, 300.0)
                    .anchored_rect_fit([100.0, 90.0, 20.0, 20.0], Side::Bottom, Align::Start, 4.0)
                    .anchored_margin(12.0),
            )
            // Fractional anchor rounded to whole points.
            .child(
                col()
                    .key("rounded")
                    .size(40.0, 20.0)
                    .anchored_rect([50.5, 40.5, 10.0, 10.0], Side::Bottom, Align::Start, 4.0)
                    .anchored_round(),
            )
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let flipped = rt.presented("flipped").unwrap().0;
    assert_eq!(flipped, [160.0, 96.0, 100.0, 60.0]);

    let fitted = rt.presented("fitted").unwrap().0;
    assert!(fitted[0] >= 12.0 && fitted[0] + fitted[2] <= 288.0 + 0.5, "cross fit: {fitted:?}");
    assert!(fitted[1] >= 12.0 && fitted[1] + fitted[3] <= 188.0 + 0.5, "main fit: {fitted:?}");
    assert!(fitted[2] <= 276.0 + 0.5 && fitted[3] <= 74.0 + 0.5, "clamped dims: {fitted:?}");

    let rounded = rt.presented("rounded").unwrap().0;
    assert_eq!((rounded[0], rounded[1]), (51.0, 55.0));
}

#[test]
fn anchored_rect_forward_and_scrolled_boundary() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // Mounted BEFORE its boundary so layout must defer and layer_order lifts it.
        let forward_pop = col()
            .key("fwd")
            .size(160.0, 50.0)
            .anchored_rect([260.0, 80.0, 10.0, 20.0], Side::Right, Align::Start, 4.0)
            .anchored_in("pane");
        let pane = col().key("pane").absolute(40.0, 20.0).size(260.0, 200.0);

        let scroll_pop = col()
            .key("scroll-pop")
            .size(80.0, 50.0)
            .anchored_rect([360.0, 140.0, 10.0, 16.0], Side::Bottom, Align::Start, 4.0)
            .anchored_in("scrolled-box");
        let scroller = col()
            .key("scroller")
            .absolute(320.0, 20.0)
            .size(160.0, 220.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().size(160.0, 80.0))
            .child(el().key("scrolled-box").size(160.0, 140.0))
            .child(el().size(160.0, 300.0));

        col().size(520.0, 300.0).child(forward_pop).child(pane).child(scroller).child(scroll_pop)
    }

    let mut rt = Runtime::new((), view, (520.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Pane is x=40..300; Right would land at 274..434 -> flips Left to 260 - 160 - 4 = 96.
    let fwd = rt.presented("fwd").unwrap().0;
    assert_eq!(fwd, [96.0, 80.0, 160.0, 50.0]);

    // Initially scrolled-box is y=100..240; rect at y=140..156 fits Bottom at y=160..210.
    let before = rt.presented("scroll-pop").unwrap().0;
    assert_eq!(before[1], 160.0);

    // Scroll down 60pt -> scrolled-box moves up to y=40..180; Bottom (160..210) overflows 172 -> flips Top (86..136).
    rt.wheel(380.0, 100.0, -60.0);
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    let after = rt.presented("scroll-pop").unwrap().0;
    assert_eq!(after[1], 86.0, "scrolled boundary should flip rect overlay above: {after:?}");
}

#[test]
fn anchored_rect_tracks_dynamic_caret_updates() {
    struct S {
        edit: TextEdit,
        seen_caret: Cell<Option<[f32; 4]>>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        let caret = cx.caret("field");
        s.seen_caret.set(caret);
        let mut root = col().size(400.0, 200.0).padding(16.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("field")
                .size(260.0, 32.0)
                .on_edit(|s: &mut S| &mut s.edit),
        );
        if let Some(r) = caret {
            root = root.child(
                col()
                    .key("completion")
                    .size(120.0, 40.0)
                    .anchored_rect(r, Side::Bottom, Align::Start, 4.0),
            );
        }
        root
    }

    let mut edit = TextEdit::new("a");
    edit.focused = true;
    let mut rt = Runtime::new(S { edit, seen_caret: Cell::new(None) }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let c0 = rt.state.seen_caret.get().expect("caret reported");
    let p0 = rt.presented("completion").expect("completion mounted").0;
    assert!((p0[0] - c0[0]).abs() <= 1.0 && (p0[1] - (c0[1] + c0[3] + 4.0)).abs() <= 1.0, "p0={p0:?} c0={c0:?}");

    for _ in 0..4 {
        rt.key(KeyEvent { key: Key::Text("W".into()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
    }
    let c1 = rt.state.seen_caret.get().expect("updated caret");
    let p1 = rt.presented("completion").expect("updated completion").0;
    assert!(c1[0] > c0[0] + 10.0, "caret advanced: c0={c0:?} c1={c1:?}");
    assert!(p1[0] > p0[0] + 10.0, "popup moved with caret: p0={p0:?} p1={p1:?}");
}

#[test]
fn anchored_rect_anchor_placement_survives_unrelated_scroll_and_mirrors_rtl() {
    struct S {
        rtl: bool,
        rect: [f32; 4],
        seen: Cell<Option<(Side, Align)>>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.seen.set(cx.anchor_placement("pop"));
        let mut root = col().size(400.0, 300.0);
        if s.rtl {
            root = root.dir(Direction::Rtl);
        }
        root.child(
            col()
                .key("unrelated-scroll")
                .size(100.0, 100.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(el().size(100.0, 400.0)),
        )
        .child(
            col()
                .key("pop")
                .size(100.0, 60.0)
                .anchored_rect(s.rect, Side::Right, Align::Start, 4.0),
        )
    }

    // LTR: Right overflows at x=330 -> flips to Left; stays valid after unrelated viewport scrolls.
    let mut rt = Runtime::new(
        S { rtl: false, rect: [330.0, 80.0, 20.0, 20.0], seen: Cell::new(None) },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.seen.get(), Some((Side::Left, Align::Start)));
    rt.wheel(50.0, 50.0, -40.0);
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    rt.invalidate();
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.seen.get(), Some((Side::Left, Align::Start)));

    // RTL: authored Side::Right mirrors to physical Side::Left (fits at x=200 -> x=96).
    let mut rt_rtl = Runtime::new(
        S { rtl: true, rect: [200.0, 80.0, 20.0, 20.0], seen: Cell::new(None) },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt_rtl.frame(0.0);
    assert_eq!(rt_rtl.state.seen.get(), Some((Side::Left, Align::Start)));
    assert_eq!(rt_rtl.presented("pop").unwrap().0[0], 96.0);
}

#[test]
fn anchored_rect_adversarial_inputs_suppress_and_preserve_selection_visibility() {
    struct S {
        rect: [f32; 4],
        seen: Cell<Option<(Side, Align)>>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.seen.set(cx.anchor_placement("pop"));
        col().size(400.0, 300.0).child(
            col()
                .key("pop")
                .size(80.0, 30.0)
                .anchored_rect_fit(s.rect, Side::Bottom, Align::Start, 4.0)
                .child(text("copy me").key("pop-text").selectable(true)),
        )
    }

    // Valid rect: mounted, placed, and selectable text is NOT hidden.
    let mut rt = Runtime::new(
        S { rect: [100.0, 60.0, 20.0, 16.0], seen: Cell::new(None) },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.presented("pop").unwrap().0, [100.0, 80.0, 80.0, 30.0]);
    let txt_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("pop-text")).unwrap();
    assert!(!rt.core().is_text_hidden(txt_idx), "text inside valid rect overlay must stay selectable");

    // Negative width/height clamps to 0x0 at [x, y] instead of suppressing.
    let mut rt_neg = Runtime::new(
        S { rect: [100.0, 60.0, -25.0, -10.0], seen: Cell::new(None) },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt_neg.frame(0.0);
    assert_eq!(rt_neg.presented("pop").unwrap().0, [100.0, 64.0, 80.0, 30.0]);

    // Non-finite and overflow rects suppress cleanly with zero panic, resolved_anchor = None, and hidden text.
    for bad in [
        [f32::NAN, 10.0, 10.0, 10.0],
        [10.0, f32::INFINITY, 10.0, 10.0],
        [10.0, 10.0, f32::NEG_INFINITY, 10.0],
        [10.0, 10.0, 10.0, f32::NAN],
        [f32::MAX, 10.0, f32::MAX, 10.0],
        [10.0, f32::MAX, 10.0, f32::MAX],
    ] {
        let mut rt_bad = Runtime::new(
            S { rect: bad, seen: Cell::new(None) },
            view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt_bad.frame(0.0);
        assert_eq!(rt_bad.presented("pop").unwrap(), ([0.0; 4], 0.0), "invalid rect {bad:?} must suppress overlay");
        assert_eq!(rt_bad.state.seen.get(), None, "invalid rect {bad:?} must clear resolved_anchor");
        let idx = rt_bad.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("pop-text")).unwrap();
        assert!(rt_bad.core().is_text_hidden(idx), "text inside invalid rect {bad:?} must be hidden");
    }
}

#[test]
fn anchored_scope_joins_modal_surface_and_builder_guards() {
    // Unanchored El: anchored_scope is a no-op and does not allocate ElCold.
    let plain = el().anchored_scope("field");
    assert!(plain.cold.get().is_none(), "anchored_scope on unanchored El must not allocate ElCold");

    // Keyed anchor: anchored_scope must NOT overwrite its target key.
    let keyed = el().anchored("target", Side::Bottom, Align::Start, 4.0).anchored_scope("other");
    assert_eq!(keyed.cold.get().unwrap().above.as_ref().unwrap().key, "target");

    struct S {
        clicks: usize,
        open: bool,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        // Mount scoped rect overlay BEFORE the modal to prove layer_order lifts it above modal too.
        let scoped = col()
            .key("caret-pop")
            .size(100.0, 40.0)
            .anchored_rect([120.0, 80.0, 2.0, 16.0], Side::Bottom, Align::Start, 4.0)
            .anchored_scope("dlg-field")
            .child(
                el().key("pop-btn")
                    .size(100.0, 40.0)
                    .on_press(|s: &mut S| s.clicks += 1),
            );
        let unscoped = col()
            .key("unscoped-pop")
            .size(60.0, 30.0)
            .anchored_rect([10.0, 10.0, 2.0, 16.0], Side::Bottom, Align::Start, 4.0)
            .child(el().key("unscoped-btn").size(60.0, 30.0).on_press(|_: &mut S| {}));
        let modal = col()
            .key("dlg")
            .absolute(80.0, 40.0)
            .size(240.0, 180.0)
            .role("dialog")
            .label("Modal")
            .modal(true, |s: &mut S| s.open = false)
            .child(el().key("dlg-field").size(160.0, 30.0));
        col().size(400.0, 300.0).child(scoped).child(unscoped).child(modal)
    }

    let mut rt = Runtime::new(S { clicks: 0, open: true }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!find_el(&rt, "pop-btn").inert, "scoped rect overlay must stay live inside modal");
    assert!(find_el(&rt, "unscoped-btn").inert, "unscoped rect overlay must stay inert outside modal");

    let r = find_el(&rt, "pop-btn").target;
    rt.pointer_down(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1, "clicking scoped rect overlay inside modal must fire press");
    assert!(rt.state.open, "clicking scoped rect overlay must not dismiss enclosing modal");
}