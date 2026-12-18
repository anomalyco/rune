#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::{Cell, RefCell};

use super::selection_rects::{
    take_field_selection_bounds_queries, take_field_selection_range_queries,
};
use super::{field_selection_bounds_of, field_selection_of, seen_field_selection_bounds};
use crate::text::TextSystem;
use crate::{
    App, AppSpec, Cx, Direction, El, Env, FieldMenuRequest, Ime, Key, KeyEvent, Runtime,
    ScrollSpec, TextEdit, TextStyle, Tx, col, el, memo, text, text_input,
};

const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");

fn embedded_text() -> TextSystem {
    TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn fold_rect_boxes(boxes: &[[f32; 4]]) -> Option<[f32; 4]> {
    let &[fx, fy, fw, fh] = boxes.first()?;
    let (mut x0, mut y0, mut x1, mut y1) = (fx, fy, fx + fw, fy + fh);
    for &[rx, ry, rw, rh] in &boxes[1..] {
        x0 = x0.min(rx);
        y0 = y0.min(ry);
        x1 = x1.max(rx + rw);
        y1 = y1.max(ry + rh);
    }
    Some([x0, y0, x1 - x0, y1 - y0])
}

fn has_bounds_cache<S: 'static>(rt: &Runtime<S>) -> bool {
    rt.core()
        .commit
        .layout_seen
        .field_selection_bounds_cache
        .borrow()
        .is_some()
}

fn assert_bounds_parity<S: 'static>(
    rt: &Runtime<S>,
    seen: Option<[f32; 4]>,
    key: &str,
    check_seen: bool,
    label: &str,
) {
    let core = rt.core();
    let expected_uncached = core.field_selection_bounds_uncached(&core.tree.nodes);
    let actual_cached = core.field_selection_bounds_in(&core.tree.nodes);
    assert_eq!(
        actual_cached
            .as_ref()
            .map(|(p, b)| (&**p, b.map(f32::to_bits))),
        expected_uncached
            .as_ref()
            .map(|(p, b)| (&**p, b.map(f32::to_bits))),
        "{label}: cached bounds differ from uncached bounds (0-ULP)",
    );
    let expected_from_boxes = core.field_selection_bounds_from_boxes(&core.tree.nodes);
    let actual_for_key = field_selection_bounds_of(&actual_cached, key);
    let expected_for_key = field_selection_bounds_of(&expected_from_boxes, key);
    assert_eq!(
        actual_for_key.map(|b| b.map(f32::to_bits)),
        expected_for_key.map(|b| b.map(f32::to_bits)),
        "{label}: window-space bounds differ from range_boxes union (0-ULP: {actual_for_key:?} vs {expected_for_key:?})",
    );
    let boxes = core.field_selection_boxes_uncached(&core.tree.nodes);
    let expected_union = fold_rect_boxes(field_selection_of(&boxes, key));
    assert_eq!(
        actual_for_key.map(|b| b.map(f32::to_bits)),
        expected_union.map(|b| b.map(f32::to_bits)),
        "{label}: window-space bounds differ from field_selection_boxes_uncached union (0-ULP: {actual_for_key:?} vs {expected_union:?})",
    );
    if check_seen {
        assert_eq!(
            seen.map(|b| b.map(f32::to_bits)),
            actual_for_key.map(|b| b.map(f32::to_bits)),
            "{label}: seen bounds mismatch",
        );
    }
}

fn settle_frames<S: 'static>(rt: &mut Runtime<S>, max_frames: usize, label: &str) {
    for _ in 0..max_frames {
        if !rt.frame(1.0 / 60.0) {
            return;
        }
    }
    panic!("{label}: failed to settle within {max_frames} frames");
}

#[test]
fn bounds_read_skips_box_list_stays_o1_on_scroll_and_suppresses_unchanged_edge_reruns() {
    struct State {
        edit: TextEdit,
        views: Cell<usize>,
        memo_builds: Cell<usize>,
        seen: Cell<Option<[f32; 4]>>,
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let bar = memo("sel-bounds-bar", 0u32, || {
            s.memo_builds.set(s.memo_builds.get() + 1);
            s.seen.set(cx.field_selection_bounds("editor"));
            el().size(1.0, 1.0)
        });
        let style = TextStyle::new(15.0, 400.0).lh(22.0);
        col().size(400.0, 160.0).child(bar).child(
            col()
                .key("scroller")
                .size(380.0, 120.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    text_input(&s.edit, style)
                        .key("editor")
                        .w(360.0)
                        .on_edit(|s: &mut State| &mut s.edit),
                ),
        )
    }

    let mut lines = vec!["a very wide first selected line that sets the right edge".to_owned()];
    for i in 1..40 {
        lines.push(format!("row {i:02} ok"));
    }
    let doc = lines.join("\n");
    let end_base = doc.len() - 3;
    let mut edit = TextEdit::new(doc);
    edit.focused = true;
    edit.set_selection(0, end_base);

    let mut rt = Runtime::with_text(
        State {
            edit,
            views: Cell::new(0),
            memo_builds: Cell::new(0),
            seen: Cell::new(None),
        },
        view,
        (400.0, 160.0),
        Env::new(true, 1.25),
        embedded_text(),
    );
    rt.frame(0.0);
    settle_frames(&mut rt, 60, "initial settle");
    assert!(has_bounds_cache(&rt));
    assert!(
        rt.core()
            .commit
            .layout_seen
            .field_selection_cache
            .borrow()
            .is_none()
    );
    assert!(rt.core().commit.layout_seen.rects.field_selection.is_none());
    assert_bounds_parity(&rt, rt.state.seen.get(), "editor", true, "initial 1.25x");

    // Idle frames perform 0 bounds queries and 0 range-box queries.
    let (views0, memo0) = (rt.state.views.get(), rt.state.memo_builds.get());
    let _ = take_field_selection_bounds_queries();
    let _ = take_field_selection_range_queries();
    for _ in 0..5 {
        assert!(!rt.frame(1.0 / 60.0));
    }
    assert_eq!(take_field_selection_bounds_queries(), 0);
    assert_eq!(take_field_selection_range_queries(), 0);
    assert_eq!(
        (rt.state.views.get(), rt.state.memo_builds.get()),
        (views0, memo0)
    );

    // Moving the trailing endpoint by 1 byte inside the narrower last line keeps all 4 edges
    // unchanged, so the commit settles in one view pass and the bounds memo stays cached.
    rt.update(|s, tx| {
        tx.instant();
        s.edit.set_selection(0, end_base + 1);
    });
    let _ = take_field_selection_bounds_queries();
    let _ = take_field_selection_range_queries();
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.edit.focus, end_base + 1);
    assert_eq!(take_field_selection_range_queries(), 0);
    assert_eq!(take_field_selection_bounds_queries(), 1);
    assert_eq!(
        rt.state.views.get(),
        views0 + 1,
        "no extra settle pass when outer edges stay put"
    );
    assert_eq!(
        rt.state.memo_builds.get(),
        memo0,
        "bounds memo must stay cached"
    );
    assert_bounds_parity(
        &rt,
        rt.state.seen.get(),
        "editor",
        true,
        "1-byte interior move",
    );

    // Reset scroller to 0.0 before measuring exact sub-threshold scroll drift.
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("scroller", 0.0, 0.0);
        false
    });
    settle_frames(&mut rt, 10, "reset scroll to 0");
    assert_bounds_parity(&rt, rt.state.seen.get(), "editor", true, "scroll reset");

    // Sub-threshold 0.3 pt scroll drift stays cached with 0 bounds queries and does not wake.
    let views_before_scroll = rt.state.views.get();
    let _ = take_field_selection_bounds_queries();
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("scroller", 0.0, 0.3);
        false
    });
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(
        take_field_selection_bounds_queries(),
        0,
        "scroll must reuse device-pixel bounds"
    );
    assert_eq!(rt.state.views.get(), views_before_scroll);
    assert_bounds_parity(&rt, rt.state.seen.get(), "editor", false, "0.3 pt drift");

    // flush_cold drops bounds cache while keeping the baseline in rects.field_selection_bounds.
    let bytes_before = rt.core().commit.layout_seen.estimated_bytes();
    rt.core_mut().commit.layout_seen.flush_cold();
    assert!(!has_bounds_cache(&rt));
    assert!(seen_field_selection_bounds(&rt.core().commit.layout_seen.rects).is_some());
    assert!(rt.core().commit.layout_seen.estimated_bytes() <= bytes_before);

    // Cumulative 0.6 pt scroll drift wakes the view against the retained baseline.
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("scroller", 0.0, 0.6);
        false
    });
    let _ = rt.frame(1.0 / 60.0);
    assert!(
        rt.state.views.get() > views_before_scroll,
        "0.6 pt drift must wake view"
    );
    assert_bounds_parity(&rt, rt.state.seen.get(), "editor", true, "0.6 pt drift");

    // Large vertical scroll re-projects device-pixel bounds with 0 bounds queries.
    let _ = take_field_selection_bounds_queries();
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("scroller", 0.0, 80.0);
        false
    });
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(take_field_selection_bounds_queries(), 0);
    assert_bounds_parity(
        &rt,
        rt.state.seen.get(),
        "editor",
        true,
        "large vertical scroll",
    );
}

#[test]
fn mixed_readers_memos_visibility_bidi_multicaret_and_reflow_stay_exact() {
    struct State {
        edit: TextEdit,
        other: TextEdit,
        watch_rects: bool,
        watch_bounds: bool,
        rtl: bool,
        bounds_memo_builds: Cell<usize>,
        rects_memo_builds: Cell<usize>,
        seen_bounds: Cell<Option<[f32; 4]>>,
        seen_rects: RefCell<Vec<[f32; 4]>>,
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let b_node = if s.watch_bounds {
            memo("bounds-memo", 0u32, || {
                s.bounds_memo_builds.set(s.bounds_memo_builds.get() + 1);
                s.seen_bounds.set(cx.field_selection_bounds("field"));
                el().size(1.0, 1.0)
            })
        } else {
            el().size(1.0, 1.0)
        };
        let r_node = if s.watch_rects {
            memo("rects-memo", 0u32, || {
                s.rects_memo_builds.set(s.rects_memo_builds.get() + 1);
                *s.seen_rects.borrow_mut() = cx.field_selection_rects("field");
                el().size(1.0, 1.0)
            })
        } else {
            el().size(1.0, 1.0)
        };
        let mut root = col().w_full().h_full();
        if s.rtl {
            root = root.dir(Direction::Rtl);
        }
        root.child(b_node)
            .child(r_node)
            .child(
                text_input(&s.edit, style)
                    .key("field")
                    .w_full()
                    .on_edit(|s: &mut State| &mut s.edit),
            )
            .child(
                text_input(&s.other, style)
                    .key("other")
                    .w_full()
                    .on_edit(|s: &mut State| &mut s.other),
            )
    }

    let doc = "a very wide first line controlling the outer right edge\nabcdef";
    let mut edit = TextEdit::new(doc);
    edit.focused = true;
    edit.set_selection(0, doc.len() - 4);
    let mut rt = Runtime::with_text(
        State {
            edit,
            other: TextEdit::new("unrelated"),
            watch_rects: true,
            watch_bounds: true,
            rtl: false,
            bounds_memo_builds: Cell::new(0),
            rects_memo_builds: Cell::new(0),
            seen_bounds: Cell::new(None),
            seen_rects: RefCell::new(Vec::new()),
        },
        view,
        (360.0, 240.0),
        Env::new(true, 1.0),
        embedded_text(),
    );
    rt.frame(0.0);
    settle_frames(&mut rt, 60, "mixed initial");
    assert_bounds_parity(
        &rt,
        rt.state.seen_bounds.get(),
        "field",
        true,
        "mixed initial",
    );

    // Growing the shorter second line changes field_selection_rects without moving the union,
    // so rects-memo rebuilds while bounds-memo stays cached.
    let (bm0, rm0) = (
        rt.state.bounds_memo_builds.get(),
        rt.state.rects_memo_builds.get(),
    );
    rt.update(|s, tx| {
        tx.instant();
        s.edit.set_selection(0, doc.len() - 1);
    });
    settle_frames(&mut rt, 30, "mixed inner grow");
    assert!(
        rt.state.rects_memo_builds.get() > rm0,
        "rects-memo must rebuild"
    );
    assert_eq!(
        rt.state.bounds_memo_builds.get(),
        bm0,
        "bounds-memo must stay cached"
    );
    assert_bounds_parity(
        &rt,
        rt.state.seen_bounds.get(),
        "field",
        true,
        "mixed inner grow",
    );

    // Reversed selection covering the same bytes matches the forward union identically.
    let forward_bounds = rt.state.seen_bounds.get();
    rt.update(|s, tx| {
        tx.instant();
        s.edit.set_selection(doc.len() - 1, 0);
    });
    settle_frames(&mut rt, 30, "reversed");
    assert_eq!(
        rt.state.seen_bounds.get().map(|b| b.map(f32::to_bits)),
        forward_bounds.map(|b| b.map(f32::to_bits)),
    );
    assert_bounds_parity(&rt, rt.state.seen_bounds.get(), "field", true, "reversed");

    // Multi-caret, RTL/BiDi, collapsed, IME preedit, secure, and unrelated focus isolation.
    rt.update(|s, _| {
        s.watch_rects = false;
        s.edit = TextEdit::new("alpha\nbeta\ngamma");
        s.edit.focused = true;
        s.edit.set_selection(12, 15);
        assert!(s.edit.add_selection(1, 3));
    });
    settle_frames(&mut rt, 60, "multi-caret");
    assert_bounds_parity(
        &rt,
        rt.state.seen_bounds.get(),
        "field",
        true,
        "multi-caret",
    );

    rt.update(|s, _| {
        s.rtl = true;
        s.edit = TextEdit::new("مرحبا hello بالعالم");
        s.edit.focused = true;
        s.edit.set_selection(0, "مرحبا hello".len());
    });
    settle_frames(&mut rt, 60, "rtl");
    assert_bounds_parity(&rt, rt.state.seen_bounds.get(), "field", true, "rtl");

    rt.ime(Ime::Preedit("a".into(), Some((0, 1)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.seen_bounds.get().is_none() && !has_bounds_cache(&rt));
    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.update(|s, _| {
        s.rtl = false;
        s.edit = TextEdit::new("secret").secure();
        s.edit.focused = true;
        s.edit.set_selection(0, 4);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.seen_bounds.get().is_none() && !has_bounds_cache(&rt));
    rt.update(|s, _| s.edit.set_revealed(true));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.seen_bounds.get().is_none() && !has_bounds_cache(&rt));

    rt.update(|s, _| {
        s.edit = TextEdit::new("hello world");
        s.edit.focused = false;
        s.other.focused = true;
        s.other.set_selection(0, 4);
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.seen_bounds.get().is_none(),
        "unrelated field must yield None"
    );

    rt.update(|s, _| {
        s.other.focused = false;
        s.edit.focused = true;
        s.edit.set_selection(2, 2);
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.seen_bounds.get().is_none() && !has_bounds_cache(&rt),
        "collapsed"
    );

    // Reflow on viewport narrowing and unwatch cleanup.
    rt.update(|s, _| {
        s.edit = TextEdit::new("one two three four five six seven eight nine ten");
        s.edit.focused = true;
        let len = s.edit.text.len();
        s.edit.set_selection(0, len);
    });
    settle_frames(&mut rt, 60, "before reflow");
    rt.set_viewport((120.0, 240.0), 1.5);
    settle_frames(&mut rt, 60, "after reflow");
    assert_bounds_parity(
        &rt,
        rt.state.seen_bounds.get(),
        "field",
        true,
        "after reflow",
    );

    rt.update(|s, _| s.watch_bounds = false);
    rt.frame(1.0 / 60.0);
    assert!(!has_bounds_cache(&rt));
    assert!(seen_field_selection_bounds(&rt.core().commit.layout_seen.rects).is_none());

    // Held in-window field menu keeps field_selection_bounds visible.
    struct MenuState {
        edit: TextEdit,
        menu: Option<FieldMenuRequest>,
        bounds: Cell<Option<[f32; 4]>>,
    }
    fn menu_view(s: &MenuState, cx: &mut Cx<MenuState>) -> El {
        s.bounds.set(cx.field_selection_bounds("field"));
        let mut root = col().size(400.0, 260.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("field")
                .single_line()
                .size(200.0, 32.0)
                .on_edit(|s: &mut MenuState| &mut s.edit),
        );
        if let Some(req) = &s.menu {
            root = root.child(
                col()
                    .key("field-menu")
                    .role("menu")
                    .focus_group()
                    .absolute(req.point().x, req.point().y)
                    .modal_tx(true, |s: &mut MenuState, tx: &mut Tx| {
                        s.menu = None;
                        tx.resolve_field_menu(None);
                    })
                    .child(text("Copy").key("fm-copy").role("menuitem").focusable(true)),
            );
        }
        root
    }
    let spec = AppSpec::new(
        "field-sel-bounds-menu",
        (400.0, 260.0),
        || MenuState {
            edit: TextEdit::new("hello world menu"),
            menu: None,
            bounds: Cell::new(None),
        },
        menu_view,
    );
    let mut mrt = App::new(spec)
        .on_field_menu(|s: &mut MenuState, req: FieldMenuRequest, _| s.menu = Some(req))
        .headless_runtime((400.0, 260.0), Env::new(true, 1.0));
    mrt.core_mut().host.force_field_menu_fallback = true;
    mrt.window_focus(true);
    mrt.frame(0.0);
    mrt.update(|_, tx| tx.focus("field", false));
    mrt.frame(0.0);
    mrt.update(|s, _| s.edit.set_selection(0, 5));
    mrt.frame(0.0);
    mrt.frame(0.0);
    mrt.key(KeyEvent::from(Key::ContextMenu));
    mrt.frame(0.0);
    mrt.frame(0.0);
    assert_bounds_parity(
        &mrt,
        mrt.state.bounds.get(),
        "field",
        true,
        "held field menu",
    );
    assert!(mrt.state.bounds.get().is_some());
}

#[test]
fn user_key_with_field_selection_bounds_prefix_does_not_collide() {
    const SPOOF: &str = "\u{1}field_selection_bounds:field";
    const DOUBLE_SPOOF: &str = "\u{1}literal:\u{1}field_selection_bounds:field";
    struct State {
        edit: TextEdit,
        read_bounds: bool,
        spoof_rect: Cell<Option<[f32; 4]>>,
        spoof_memo_rect: Cell<Option<[f32; 4]>>,
        double_rect: Cell<Option<[f32; 4]>>,
        bounds: Cell<Option<[f32; 4]>>,
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.spoof_rect.set(cx.layout(SPOOF));
        let memo_probe = memo("spoof-probe", 0u32, || {
            s.spoof_memo_rect.set(cx.layout(SPOOF));
            el().size(1.0, 1.0)
        });
        s.double_rect.set(cx.layout(DOUBLE_SPOOF));
        s.bounds.set(if s.read_bounds {
            cx.field_selection_bounds("field")
        } else {
            None
        });
        col()
            .size(400.0, 200.0)
            .child(memo_probe)
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0))
                    .key("field")
                    .single_line()
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut State| &mut s.edit),
            )
            .child(el().key(SPOOF).size(77.0, 33.0))
            .child(el().key(DOUBLE_SPOOF).size(55.0, 21.0))
    }

    let mut edit = TextEdit::new("hello world");
    edit.focused = true;
    edit.set_selection(0, 5);
    let _reset = take_field_selection_bounds_queries();
    let mut rt = Runtime::with_text(
        State {
            edit,
            read_bounds: false,
            spoof_rect: Cell::new(None),
            spoof_memo_rect: Cell::new(None),
            double_rect: Cell::new(None),
            bounds: Cell::new(None),
        },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
        embedded_text(),
    );
    rt.frame(0.0);
    settle_frames(&mut rt, 60, "spoof without bounds read");
    assert_eq!(
        rt.state.spoof_rect.get().map(|r| [r[2], r[3]]),
        Some([77.0, 33.0])
    );
    assert_eq!(
        rt.state.spoof_memo_rect.get().map(|r| [r[2], r[3]]),
        Some([77.0, 33.0])
    );
    assert_eq!(
        rt.state.double_rect.get().map(|r| [r[2], r[3]]),
        Some([55.0, 21.0])
    );
    assert_eq!(take_field_selection_bounds_queries(), 0);
    assert!(!has_bounds_cache(&rt));
    assert!(seen_field_selection_bounds(&rt.core().commit.layout_seen.rects).is_none());

    // Enabling a real field_selection_bounds read keeps both rects completely independent.
    rt.update(|s, _| s.read_bounds = true);
    settle_frames(&mut rt, 60, "spoof with bounds read");
    assert!(rt.state.bounds.get().is_some());
    assert_ne!(rt.state.bounds.get(), rt.state.spoof_rect.get());
    assert_eq!(
        rt.state.spoof_rect.get().map(|r| [r[2], r[3]]),
        Some([77.0, 33.0])
    );
    assert_eq!(
        rt.state.double_rect.get().map(|r| [r[2], r[3]]),
        Some([55.0, 21.0])
    );
    assert!(seen_field_selection_bounds(&rt.core().commit.layout_seen.rects).is_some());

    // Clearing the real field_selection_bounds read must not erase the user element's rect.
    rt.update(|s, _| s.read_bounds = false);
    rt.frame(1.0 / 60.0);
    assert!(seen_field_selection_bounds(&rt.core().commit.layout_seen.rects).is_none());
    assert!(!has_bounds_cache(&rt));
    assert_eq!(
        rt.state.spoof_rect.get().map(|r| [r[2], r[3]]),
        Some([77.0, 33.0])
    );
}

#[test]
fn bounds_match_window_box_union_zero_ulp_at_1_5x_two_20px_rows() {
    let mut edit = TextEdit::new("first selected row\nsecond row".to_owned());
    edit.focused = true;
    edit.set_selection(0, edit.text.len());
    let mut rt = Runtime::with_text(
        edit,
        |ed: &TextEdit, cx: &mut Cx<TextEdit>| {
            let style = TextStyle::new(12.0, 400.0).lh(20.0 / 1.5);
            let _bounds = cx.field_selection_bounds("ed");
            el().size(320.0, 260.0).child(
                col()
                    .key("scroller")
                    .absolute(0.0, 100.0)
                    .size(320.0, 140.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(
                        text_input(ed, style)
                            .key("ed")
                            .w(300.0)
                            .on_edit(|s: &mut TextEdit| s),
                    ),
            )
        },
        (320.0, 260.0),
        Env::new(true, 1.5),
        embedded_text(),
    );
    rt.frame(0.0);
    settle_frames(&mut rt, 20, "1.5x initial");
    assert_bounds_parity(&rt, None, "ed", false, "1.5x two 20px rows oy=100");
    for dy in [0.0_f32, 0.3, 1.0, 13.7, 40.0] {
        let _ = take_field_selection_bounds_queries();
        rt.update_if(|_, tx| {
            tx.scroll_to_instant("scroller", 0.0, dy);
            false
        });
        let _ = rt.frame(1.0 / 60.0);
        assert_eq!(take_field_selection_bounds_queries(), 0);
        assert_bounds_parity(&rt, None, "ed", false, &format!("1.5x scroll dy={dy}"));
    }
}
