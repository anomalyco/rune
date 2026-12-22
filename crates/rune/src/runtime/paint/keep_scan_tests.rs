#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)] use crate::runtime::paint::PaintSlotExt as _;
use super::super::*;
use crate::{Color, Cx, El, Env, LoopSpec, Runtime, TextMark, col, el, text};

struct State { mark: Option<String> }

/// Rows of text, one marked, each under two nested opacity scopes that fold into their one
/// primitive, beside a spinner that keeps frames coming so paint keep stays on.
fn view(s: &State, cx: &mut Cx<State>) -> El {
    if let Some(path) = &s.mark {
        cx.mark_texts([TextMark::new(path.clone(), 0..4, "row2")]);
    }
    let rows = (0..6).map(|i| {
        let folded = el().key(format!("outer-{i}")).opacity(0.5)
            .child(el().key(format!("inner-{i}")).opacity(0.8).child(el().key(format!("dot-{i}")).size(8.0, 8.0).fill(Color::WHITE)));
        col().key(format!("row-{i}")).gap(2.0).child(folded).child(text(format!("row{i} text")).key(format!("t{i}")).size(120.0, 18.0).selectable(true))
    });
    col().w_full().h_full().padding(8.0)
        .child(el().key("spinner").size(16.0, 16.0).fill(Color::WHITE).looping(LoopSpec::rotation(1.0)))
        .child(col().key("rows").gap(4.0).children(rows))
}

fn make(mark: bool) -> Runtime<State> {
    let mut rt = Runtime::new(State { mark: None }, view, (320.0, 320.0), Env::new(true, 2.0));
    rt.frame(0.0);
    if mark {
        rt.state.mark = Some(rt.core().tree.node(idx(&rt, "t2")).path.to_string());
        rt.invalidate();
        rt.frame(1.0 / 60.0);
    }
    rt
}

fn idx(rt: &Runtime<State>, key: &str) -> usize {
    rt.core().tree.find_slot(|n| n.key.as_deref() == Some(key)).unwrap()
}

fn assert_same<S: 'static>(copy: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    assert_eq!(bytemuck::cast_slice::<Instance, u8>(&copy.core().instances), bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances), "{label}: instances differ");
    assert_eq!(copy.core().marks, fresh.core().marks, "{label}: marks differ");
    assert_eq!(copy.core().hit.hits, fresh.core().hit.hits, "{label}: hits differ");
    assert_eq!(copy.core().paint.drawn, fresh.core().paint.drawn, "{label}: drawn rects differ");
}

#[test]
fn marked_and_selected_text_is_never_copied_and_copies_match_fresh() {
    let dt = 1.0 / 60.0;
    let mut rt = make(true);
    rt.set_paint_keep_strict(true);
    for _ in 0..3 { rt.frame(dt); }
    assert!(rt.core().paint.keep.or_init().on, "paint keep is on while the spinner turns");
    let recs = |rt: &Runtime<State>, key: &str| rt.core().paint.keep.or_init().recs[idx(rt, key)];
    assert!(!rt.core().mark_ranges().is_empty(), "the mark resolves");
    assert!(!recs(&rt, "t2").keep(), "marked text is never copied");
    assert!(recs(&rt, "t4").keep(), "unmarked text is copied");
    assert!(recs(&rt, "row-4").keep() && !recs(&rt, "row-2").keep(), "a marked row isn't copied whole");
    assert!(rt.core().paint.keep.or_init().unmarked > 0, "the nested scopes folded and moved later records down");

    // Select inside t4: it stops being copied with its row, while t2 stays marked.
    let d = rt.core().paint.drawn[idx(&rt, "t4")];
    let y = d[1] + d[3] / 2.0;
    rt.pointer_move(d[0] + 1.0, y);
    rt.pointer_down(d[0] + 1.0, y);
    rt.frame(dt);
    rt.pointer_move(d[0] + 40.0, y);
    rt.frame(dt);
    rt.frame(dt);
    rt.pointer_up(d[0] + 40.0, y);
    rt.frame(dt);
    rt.frame(dt);
    assert!(rt.selected_text().is_some_and(|t| !t.is_empty()), "the drag selected text in t4 at {d:?}");
    assert!(rt.core().selection_ranges().iter().any(|r| r.0 == idx(&rt, "t4")));
    assert!(rt.core().paint.keep.or_init().on);
    assert!(!recs(&rt, "t4").keep() && !recs(&rt, "row-4").keep(), "selected text is never copied");
    assert!(!recs(&rt, "t2").keep() && recs(&rt, "t5").keep());
    assert_eq!(rt.paint_keep_mismatches(), 0);

    // Release-like copies match a full paint byte for byte, frame after frame.
    let (mut copy, mut fresh) = (make(true), make(true));
    copy.core_mut().paint.keep.or_insert().force_copy = true;
    for f in 0..8 {
        copy.frame(dt);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(dt);
        assert_same(&copy, &fresh, &format!("frame {f}"));
    }
    assert!(copy.core().paint.keep.or_init().last_kept > 0, "copies happened");
}

#[test]
fn records_after_a_folded_scope_shift_only_inside_the_subtree() {
    let dt = 1.0 / 60.0;
    let mut rt = make(false);
    for _ in 0..3 { rt.frame(dt); }
    let k = rt.core().paint.keep.or_init();
    // Each row's records sit after the rows before it: one instance range per row, in order,
    // with no record reaching into the next row's after the folds moved markers out.
    let mut last = 0;
    for i in 0..6 {
        let r = k.recs[idx(&rt, &format!("row-{i}"))];
        let ri = r.inst(&k.rec_extras);
        assert!(ri[0] >= last && ri[1] >= ri[0], "row {i}: {ri:?} after {last}");
        for key in [format!("outer-{i}"), format!("inner-{i}"), format!("dot-{i}"), format!("t{i}")] {
            let c = k.recs[idx(&rt, &key)];
            let ci = c.inst(&k.rec_extras);
            assert!(ci[0] >= ri[0] && ci[1] <= ri[1], "{key}: {ci:?} outside row {ri:?}");
        }
        last = ri[1];
    }
    assert!(last as usize <= rt.core().instances.len());
}

#[test]
fn scroll_svg_icon_under_group_opacity_folded_layer_matches_fresh() {
    use crate::{Icon, ScrollSpec, icon, row};
    static LINK: Icon = Icon {
        name: "link-folded-keep-repro",
        view: 16.0,
        body: r#"<path d="M3 8h10M8 3l5 5-5 5" stroke="currentColor" stroke-width="1.5" fill="none"/>"#,
    };
    let view = |_: &(), _: &mut Cx<()>| {
        col().key("scroll").size(400.0, 260.0).scroll(ScrollSpec { stick_bottom: false }).children(
            (0..12).map(|i| {
                let action = row()
                    .size(24.0, 24.0)
                    .center()
                    .radius(4.0)
                    .hover(Color::WHITE.alpha(0.08))
                    .child(icon(&LINK, 14.0).key("icon").color(Color::WHITE))
                    .group_opacity(0.48, 1.0);
                col().key(format!("a1:{i}")).w_full().h(56.0).hover_group()
                    .child(text(format!("Message {i}")).h(24.0))
                    .child(row().h(24.0).child(action))
            }),
        )
    };
    for scale in [1.0f32, 1.25, 4.0 / 3.0, 1.5, 2.0] {
        let dt = 1.0 / 60.0;
        let mut strict = Runtime::new((), view, (400.0, 260.0), Env::new(true, scale));
        #[cfg(debug_assertions)]
        strict.set_paint_keep_strict(true);
        let mut copy = Runtime::new((), view, (400.0, 260.0), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (400.0, 260.0), Env::new(true, scale));
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.frame(0.0);
            r.frame(dt);
        }
        copy.core_mut().paint.keep.or_insert().force_copy = true;
        for (step, &(px, py, dy)) in [
            (120.0f32, 80.0f32, -48.0f32),
            (120.0, 80.0, 48.0),
            (180.0, 120.0, -48.0),
            (20.0, 120.0, -48.0),
            (20.0, 120.0, 48.0),
            (220.0, 140.0, -72.0),
        ].iter().enumerate() {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.pointer_move(px, py);
                r.wheel(px, py, dy);
            }
            for sub in 0..4 {
                strict.frame(dt);
                copy.frame(dt);
                fresh.core_mut().paint.keep.or_insert().off_once = true;
                fresh.frame(dt);
                assert_eq!(
                    bytemuck::cast_slice::<Instance, u8>(&copy.core().instances),
                    bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
                    "scale={scale} step={step} sub={sub}: instances differ",
                );
                assert_eq!(copy.core().hit.hits, fresh.core().hit.hits, "scale={scale} step={step} sub={sub}: hits differ");
            }
        }
        assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale}: strict mismatches");
    }
}

#[test]
fn folded_layer_descendants_never_copy_independently_while_owner_stays_keepable() {
    use crate::{Icon, ScrollSpec, icon, memo, row};
    static LINK: Icon = Icon {
        name: "link-folded-keep-nested",
        view: 16.0,
        body: r#"<path d="M3 8h10M8 3l5 5-5 5" stroke="currentColor" stroke-width="1.5" fill="none"/>"#,
    };
    // 1. Unshifted rebuild of an opacity wrapper around a memo-reused SVG icon: the wrapper
    // folds its layer into the icon on frame 1, so rebuilding the wrapper on frame 2 must not
    // let PaintKeep copy the already-folded icon instance (which would double-apply 0.48).
    let unshifted_view = |tick: &u32, _: &mut Cx<u32>| {
        let leaf = memo("icon", 0u32, || icon(&LINK, 14.0).color(Color::WHITE));
        let mut wrap = row().key("wrap").size(28.0, 28.0).center().opacity(0.48).child(leaf);
        if *tick % 2 == 1 {
            wrap = wrap.label("odd");
        }
        col().size(120.0, 60.0).child(wrap)
    };
    let dt = 1.0 / 60.0;
    let mut strict = Runtime::new(0u32, unshifted_view, (120.0, 60.0), Env::new(true, 1.0));
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    let mut copy = Runtime::new(0u32, unshifted_view, (120.0, 60.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new(0u32, unshifted_view, (120.0, 60.0), Env::new(true, 1.0));
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
        r.frame(dt);
    }
    let wrap_idx = strict.core().tree.find_slot(|n| n.key.as_deref() == Some("wrap")).unwrap();
    let icon_idx = strict.core().tree.find_slot(|n| n.key.as_deref() == Some("icon")).unwrap();
    assert!(strict.core().paint.keep.or_init().recs[wrap_idx].keep(), "folding owner itself remains keepable");
    assert!(!strict.core().paint.keep.or_init().recs[icon_idx].keep(), "folded descendant cannot be copied independently");
    copy.core_mut().paint.keep.or_insert().force_copy = true;
    for step in 1..=4 {
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|t, _| *t = step);
        }
        strict.frame(dt);
        copy.frame(dt);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(dt);
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(&copy.core().instances),
            bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
            "unshifted step={step}: folded icon copy must match fresh paint",
        );
    }
    assert_eq!(strict.paint_keep_mismatches(), 0);

    // 2. Nested folded opacity scopes + virtualized hover_group rows with streaming text.
    let nested_view = |tick: &u32, _: &mut Cx<u32>| {
        let t = *tick;
        col().key("scroll").size(360.0, 220.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("vrows").w_full().growth(crate::GrowthSpec::default()).virtual_rows(
                24,
                52.0,
                |_: &u32, i| format!("a1:{i}").into(),
                move |_: &u32, i| {
                    let nested = el().key("outer").opacity(0.5)
                        .child(el().key("inner").opacity(0.8)
                            .child(icon(&LINK, 14.0).key("icon").color(Color::WHITE)));
                    let action = row().size(24.0, 24.0).center().group_opacity(0.48, 1.0)
                        .child(icon(&LINK, 14.0).key("action-icon").color(Color::WHITE));
                    col().key(format!("a1:{i}")).w_full().h(52.0).hover_group()
                        .child(text(if i == 23 { format!("Streaming {t}") } else { format!("Msg {i}") }).h(22.0))
                        .child(row().h(24.0).gap(4.0).child(action).child(nested))
                },
            ),
        )
    };
    for scale in [1.0f32, 1.25, 4.0 / 3.0, 1.5] {
        let mut strict = Runtime::new(0u32, nested_view, (360.0, 220.0), Env::new(true, scale));
        #[cfg(debug_assertions)]
        strict.set_paint_keep_strict(true);
        let mut copy = Runtime::new(0u32, nested_view, (360.0, 220.0), Env::new(true, scale));
        let mut fresh = Runtime::new(0u32, nested_view, (360.0, 220.0), Env::new(true, scale));
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.frame(0.0);
            r.frame(dt);
        }
        // Verify nested folding keeps the outermost owner keepable while clearing inner and icon.
        let outer_i = strict.core().tree.find_slot(|n| n.key.as_deref() == Some("outer")).unwrap();
        let inner_i = strict.core().tree.find_slot(|n| n.key.as_deref() == Some("inner")).unwrap();
        let icon_i = strict.core().tree.find_slot(|n| n.key.as_deref() == Some("icon")).unwrap();
        assert!(strict.core().paint.keep.or_init().recs[outer_i].keep(), "outer folded owner stays keepable");
        assert!(!strict.core().paint.keep.or_init().recs[inner_i].keep(), "inner folded scope is not independently keepable");
        assert!(!strict.core().paint.keep.or_init().recs[icon_i].keep(), "leaf under nested fold is not independently keepable");
        copy.core_mut().paint.keep.or_insert().force_copy = true;
        for (step, &(px, dy)) in [(90.0f32, -40.0f32), (180.0, 40.0), (240.0, -64.0), (140.0, 32.0)].iter().enumerate() {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.update(|t, _| *t = step as u32 + 1);
                r.pointer_move(px, 110.0);
                r.wheel(px, 110.0, dy);
            }
            for sub in 0..3 {
                strict.frame(dt);
                copy.frame(dt);
                fresh.core_mut().paint.keep.or_insert().off_once = true;
                fresh.frame(dt);
                assert_eq!(
                    bytemuck::cast_slice::<Instance, u8>(&copy.core().instances),
                    bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
                    "virtual nested scale={scale} step={step} sub={sub}: instances differ",
                );
            }
        }
        assert_eq!(strict.paint_keep_mismatches(), 0, "virtual nested scale={scale}: strict mismatches");
    }
}

#[test]
fn follow_keeps_preserves_paint_keep_and_matches_fresh_paint() { let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    use crate::{GrowthSpec, ScrollSpec, row};

    fn layout_view(grow: &f32, _: &mut Cx<f32>) -> El {
        let mut sidebar = col().key("sidebar").size(140.0, 220.0).gap(4.0);
        for k in 0..10 {
            sidebar = sidebar.child(
                row()
                    .key(format!("nav-{k}"))
                    .size(120.0, 16.0)
                    .child(el().key(format!("dot-{k}")).size(8.0, 8.0).fill(Color::WHITE))
                    .child(text(format!("item {k}")).key(format!("lbl-{k}")).size(90.0, 14.0)),
            );
        }
        let mut stack = col().key("stack").w_full().growth(GrowthSpec::default())
            .child(el().key("lead").w_full().h(300.0).fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 }))
            .child(el().key("grow").w_full().h(*grow).fill(Color { r: 0.2, g: 0.3, b: 0.5, a: 1.0 }))
            .child(el().key("anchor").w_full().h(24.0).fill(Color { r: 0.4, g: 0.6, b: 0.3, a: 1.0 }));
        for k in 0..8 {
            stack = stack.child(
                el().key(format!("tail-{k}"))
                    .w_full()
                    .h(40.0)
                    .fill(Color { r: 0.15, g: 0.15, b: 0.2, a: 1.0 }),
            );
        }
        let pane = col()
            .key("pane")
            .size(260.0, 220.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col().w_full()
                    .child(el().key("hdr").w_full().h(24.0).sticky_top(0.0).fill(Color { r: 0.25, g: 0.25, b: 0.3, a: 1.0 }))
                    .child(stack),
            );
        row().key("root").size(400.0, 220.0).child(sidebar).child(pane)
    }

    let dt = 1.0 / 120.0;
    let setup = || {
        let mut rt = Runtime::new(0.0f32, layout_view, (400.0, 220.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|_, tx| {
            tx.instant();
            tx.scroll_to_y("pane", 240.0);
        });
        rt.frame(dt);
        rt.update(|grow, tx| {
            *grow = 180.0;
            tx.keep_on_screen("anchor");
        });
        rt
    };

    let mut strict = setup();
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    let mut copy = setup();
    copy.core_mut().paint.keep.or_insert().force_copy = true;
    let mut fresh = setup();

    let pane_id = strict.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some("pane")).unwrap().id;
    let mut kept_during_follow = 0usize;
    let mut max_kept_on_follow = 0usize;

    for f in 0..120 {
        let before_y = strict.core().scroll.scrolls[&pane_id].offset;
        strict.frame(dt);
        copy.frame(dt);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(dt);

        // `off_once = true` must stay fresh across any follow_keeps compensating rebuilds too.
        assert!(!fresh.core().paint.keep.or_init().on, "frame {f}: off_once must force PaintKeep off for the full frame");

        let after_y = strict.core().scroll.scrolls[&pane_id].offset;
        if (after_y - before_y).abs() > 1e-3 {
            assert!(copy.core().paint.keep.or_init().on, "frame {f}: PaintKeep must stay active across follow_keeps compensation");
            kept_during_follow += 1;
            max_kept_on_follow = max_kept_on_follow.max(copy.core().paint.keep.or_init().last_kept);
        }

        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(&copy.core().instances),
            bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
            "frame {f}: follow_keeps PaintKeep instances differ from fresh paint",
        );
        assert_eq!(copy.core().hit.hits, fresh.core().hit.hits, "frame {f}: hits differ");
        assert_eq!(copy.core().paint.drawn, fresh.core().paint.drawn, "frame {f}: drawn rects differ");
        assert_eq!(copy.core().scroll.stuck, fresh.core().scroll.stuck, "frame {f}: scroll.stuck differs");
    }

    assert!(kept_during_follow >= 10, "expected follow_keeps to compensate scroll across growth frames, got {kept_during_follow}");
    // All 10 sidebar nav rows (3 nodes each = 30) plus sidebar wrapper stay reusable via PaintKeep.
    assert!(max_kept_on_follow >= 30, "expected unchanged sidebar subtrees reused on follow_keeps frames, got {max_kept_on_follow}");
    assert_eq!(strict.paint_keep_mismatches(), 0, "zero strict PaintKeep mismatches across follow_keeps");
}

#[test]
fn set_paint_keep_copies_toggles_between_copy_and_verify_paths() { let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    use crate::{ScrollSpec, row};

    struct ToggleState {
        ticks: u32,
    }

    fn toggle_view(s: &ToggleState, _: &mut Cx<ToggleState>) -> El {
        let rows = (0..16).map(|i| {
            row().key(format!("row-{i}")).size(240.0, 28.0).gap(6.0).children([
                el().key(format!("box-{i}")).size(16.0, 16.0).radius(4.0).fill(Color::WHITE),
                text(format!("Row {i} static content")).key(format!("lbl-{i}")).size(180.0, 18.0),
            ])
        });
        col().size(260.0, 200.0).children([
            text(format!("tick {}", s.ticks)).key("counter").size(120.0, 20.0),
            col()
                .key("list")
                .size(260.0, 180.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .children(rows),
        ])
    }

    let make_rt = || Runtime::new(ToggleState { ticks: 0 }, toggle_view, (260.0, 200.0), Env::new(true, 2.0));
    let dt = 1.0 / 60.0;
    let assert_parity = |rt: &Runtime<ToggleState>, fresh: &Runtime<ToggleState>, label: &str| {
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(&rt.core().instances),
            bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
            "{label}: instances differ from fresh paint",
        );
        assert_eq!(rt.core().hit.hits, fresh.core().hit.hits, "{label}: hits differ");
        assert_eq!(rt.core().paint.drawn, fresh.core().paint.drawn, "{label}: drawn rects differ");
    };

    let mut rt = make_rt();
    let mut fresh = make_rt();
    #[cfg(debug_assertions)]
    assert!(!rt.core().paint.keep.or_init().force_copy, "copies mode must default to off in debug builds");

    // Warm frame 0 on both runtimes.
    rt.frame(0.0);
    fresh.frame(0.0);

    // 1. Default (disabled) path in debug builds: unshifted reuse runs debug verify pass.
    rt.update(|s, _| s.ticks += 1);
    rt.frame(dt);
    fresh.update(|s, _| s.ticks += 1);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(dt);
    assert!(rt.paint_keep_last_kept() >= 32, "expected static rows kept on unshifted verify frame");
    assert_eq!(rt.paint_keep_mismatches(), 0);
    #[cfg(debug_assertions)]
    {
        assert!(rt.core().paint.keep.or_init().verify.iter().any(|&o| o != NONE), "debug verify pass must populate verify table when copies is false");
        assert!(rt.core().paint.keep.or_init().verify_span.1 > rt.core().paint.keep.or_init().verify_span.0);
    }
    assert_parity(&rt, &fresh, "disabled unshifted");

    // 2. Default (disabled) path in debug builds: scroll-shifted reuse runs shifted verify pass.
    rt.update(|_, tx| tx.scroll_to_y("list", 24.0));
    rt.frame(dt);
    fresh.update(|_, tx| tx.scroll_to_y("list", 24.0));
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(dt);
    assert!(rt.paint_keep_last_kept() >= 16, "expected scrolled rows kept on shifted verify frame");
    assert_eq!(rt.paint_keep_mismatches(), 0);
    #[cfg(debug_assertions)]
    assert!(rt.core().paint.keep.or_init().verify_shift.iter().any(Option::is_some), "debug verify pass must populate verify_shift on scroll when copies is false");
    assert_parity(&rt, &fresh, "disabled shifted");

    // 3. Enabled path (`set_paint_keep_copies(true)`): copies both unshifted and scroll-shifted
    //    subtrees directly without running the debug verify pass, matching fresh paint bit-for-bit.
    rt.set_paint_keep_copies(true);
    #[cfg(debug_assertions)]
    assert!(rt.core().paint.keep.or_init().force_copy);

    rt.update(|s, _| s.ticks += 1);
    rt.frame(dt);
    fresh.update(|s, _| s.ticks += 1);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(dt);
    assert!(rt.paint_keep_last_kept() >= 32, "expected static rows copied when copies is true");
    assert_eq!(rt.paint_keep_mismatches(), 0);
    #[cfg(debug_assertions)]
    {
        assert!(rt.core().paint.keep.or_init().verify.is_empty(), "verify table must stay empty when copies is true");
        assert!(rt.core().paint.keep.or_init().verify_shift.is_empty(), "verify_shift must stay empty when copies is true");
        assert_eq!(rt.core().paint.keep.or_init().verify_span, (0, 0));
    }
    assert_parity(&rt, &fresh, "enabled unshifted");

    rt.update(|_, tx| tx.scroll_to_y("list", 48.0));
    rt.frame(dt);
    fresh.update(|_, tx| tx.scroll_to_y("list", 48.0));
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(dt);
    assert!(rt.paint_keep_last_kept() >= 16, "expected scrolled rows copied when copies is true");
    assert_eq!(rt.paint_keep_mismatches(), 0);
    #[cfg(debug_assertions)]
    {
        assert!(rt.core().paint.keep.or_init().verify.is_empty());
        assert!(rt.core().paint.keep.or_init().verify_shift.is_empty());
    }
    assert_parity(&rt, &fresh, "enabled shifted");

    // 4. `release_hidden` preserves `set_paint_keep_copies(true)` so hidden/shown cycles stay in copy mode.
    rt.core_mut().paint.keep.or_insert().release_hidden();
    #[cfg(debug_assertions)]
    assert!(rt.core().paint.keep.or_init().force_copy, "release_hidden must preserve set_paint_keep_copies");
    rt.update(|s, _| s.ticks += 1);
    rt.frame(dt);
    fresh.update(|s, _| s.ticks += 1);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(dt);
    rt.update(|s, _| s.ticks += 1);
    rt.frame(dt);
    fresh.update(|s, _| s.ticks += 1);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(dt);
    assert!(rt.paint_keep_last_kept() >= 32);
    #[cfg(debug_assertions)]
    assert!(rt.core().paint.keep.or_init().verify.is_empty());
    assert_parity(&rt, &fresh, "post release_hidden enabled");

    // 5. Toggling back off via `RuntimeCore::set_paint_keep_copies(false)` resumes debug verification.
    rt.core_mut().set_paint_keep_copies(false);
    #[cfg(debug_assertions)]
    assert!(!rt.core().paint.keep.or_init().force_copy);
    rt.update(|s, _| s.ticks += 1);
    rt.frame(dt);
    fresh.update(|s, _| s.ticks += 1);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(dt);
    assert!(rt.paint_keep_last_kept() >= 32);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    #[cfg(debug_assertions)]
    assert!(rt.core().paint.keep.or_init().verify.iter().any(|&o| o != NONE), "toggling copies back to false must resume debug verify pass");
    assert_parity(&rt, &fresh, "re-disabled unshifted");
}

#[test]
fn rebase_with_deltas_matches_rebase_and_fast_paths_zero_extra_deltas() {
    let mut prev_extras = Vec::new();
    let mut rec_empty = PaintRec {
        id: NodeId(10),
        inst_start: 12,
        subtree_len: 4,
        ..PaintRec::default()
    };
    rec_empty.store_ranges(&mut prev_extras, [[0, 0]; 7], 0, 16);
    assert_eq!(rec_empty.range_mask, 0);

    let mut rec_full = PaintRec {
        id: NodeId(11),
        inst_start: 12,
        subtree_len: 6,
        ..PaintRec::default()
    };
    rec_full.set_capture_slot(3);
    rec_full.store_ranges(
        &mut prev_extras,
        [[20, 24], [5, 7], [2, 3], [8, 9], [1, 2], [30, 34], [4, 6]],
        7,
        20,
    );
    let root_starts = rec_full.extra_starts(&prev_extras);

    for (label, bases, o, i) in [
        ("zero_extra_deltas", [100, 20, 5, 2, 8, 1, 30, 4], 2, 2),
        ("nonzero_extra_deltas", [250, 90, 12, 6, 15, 9, 44, 18], 2, 7),
    ] {
        let deltas = reclip::RebaseDeltas::new(rec_full.inst_start, root_starts, bases, o, i);
        for rec in [rec_empty, rec_full] {
            let mut ex_ref = Vec::new();
            let r_ref = rec.rebase(rec_full.inst_start, root_starts, bases, &prev_extras, &mut ex_ref, o, i, 3, 0xABCD);

            let mut ex_fast = Vec::new();
            let r_fast = rec.rebase_with_deltas(&deltas, &prev_extras, &mut ex_fast, 3, 0xABCD, false);
            assert_eq!(ex_fast, ex_ref, "{label}: extras mismatch");
            assert_eq!(r_fast.inst(&ex_fast), r_ref.inst(&ex_ref), "{label}: inst mismatch");
            assert_eq!(r_fast.glyphs(&ex_fast), r_ref.glyphs(&ex_ref), "{label}: glyphs mismatch");
            assert_eq!(r_fast.subtree_len, r_ref.subtree_len, "{label}: subtree_len mismatch");
            assert_eq!(r_fast.parent_slot, r_ref.parent_slot, "{label}: parent_slot mismatch");
            assert_eq!(r_fast.inh, r_ref.inh, "{label}: inh mismatch");
            assert_eq!(r_fast.extra_base(), r_ref.extra_base(), "{label}: extra_base mismatch");
            assert_eq!(r_fast.range_mask, r_ref.range_mask, "{label}: range_mask mismatch");
            assert_eq!(r_fast.flags, r_ref.flags, "{label}: flags mismatch");
            assert_eq!(r_fast.capture_slot(), r_ref.capture_slot(), "{label}: capture_slot mismatch");
            assert!(!r_fast.kept_copy(), "{label}: kept_copy=false must clear REC_FLAG_KEPT_COPY");

            if rec.range_mask != 0 {
                assert_eq!(r_fast.hits(&ex_fast), [bases[1] as u32, bases[1] as u32 + 4], "{label}: hits");
                assert_eq!(r_fast.wheel(&ex_fast), [bases[2] as u32, bases[2] as u32 + 2], "{label}: wheel");
                assert_eq!(r_fast.overlay(&ex_fast), [bases[3] as u32, bases[3] as u32 + 1], "{label}: overlay");
                assert_eq!(r_fast.help(&ex_fast), [bases[4] as u32, bases[4] as u32 + 1], "{label}: help");
                assert_eq!(r_fast.drop_hits(&ex_fast), [bases[5] as u32, bases[5] as u32 + 1], "{label}: drop");
                assert_eq!(r_fast.pages(&ex_fast), [bases[6] as u32, bases[6] as u32 + 4], "{label}: pages");
                assert_eq!(r_fast.images(&ex_fast), [bases[7] as u32, bases[7] as u32 + 2], "{label}: images");
                assert_eq!(r_fast.glyphs(&ex_fast), 7, "{label}: glyphs");
                assert_eq!(r_fast.capture_slot(), u8::MAX, "{label}: capture_slot");
            }

            let mut ex_kept = Vec::new();
            let r_kept = rec.rebase_with_deltas(&deltas, &prev_extras, &mut ex_kept, 3, 0xABCD, true);
            assert_eq!(ex_kept, ex_ref, "{label}: kept extras mismatch");
            assert!(r_kept.kept_copy(), "{label}: kept_copy=true must set REC_FLAG_KEPT_COPY");
            assert_eq!(r_kept.flags & !REC_FLAG_KEPT_COPY, r_ref.flags, "{label}: other flags preserved");
        }
    }
}

#[test]
fn keep_begin_same_topo_and_consolidated_keep_copy_match_fresh_paint() {
    use crate::{LiveText, ScrollSpec, row};

    struct HoverScene {
        badge: LiveText,
    }
    fn build_view(s: &HoverScene, _: &mut Cx<HoverScene>) -> El {
        let mut items = col()
            .key("items")
            .w_full()
            .child(
                el().key("sticky-hdr")
                    .w_full()
                    .h(20.0)
                    .fill(Color { r: 0.2, g: 0.25, b: 0.35, a: 1.0 })
                    .sticky_top(0.0)
                    .child(text("Section")),
            );
        for k in 0..36 {
            items = items.child(
                row()
                    .key(format!("card-{k}"))
                    .w_full()
                    .h(22.0)
                    .clip_rounded(4.0)
                    .fill(Color { r: 0.12, g: 0.14, b: 0.18, a: 1.0 })
                    .child(el().key(format!("swatch-{k}")).size(10.0, 10.0).fill(Color::WHITE))
                    .child(text(format!("Card {k}"))),
            );
        }
        col()
            .key("root")
            .size(320.0, 320.0)
            .child(
                col()
                    .key("scroller")
                    .size(320.0, 260.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(items),
            )
            .child(text("tick-0").key("badge").size(120.0, 24.0).live_text(&s.badge))
    }

    let dt = 1.0 / 60.0;
    let mut copy = Runtime::new(
        HoverScene { badge: LiveText::new("tick-0") },
        build_view,
        (320.0, 320.0),
        Env::new(true, 1.5),
    );
    let mut fresh = Runtime::new(
        HoverScene { badge: LiveText::new("tick-0") },
        build_view,
        (320.0, 320.0),
        Env::new(true, 1.5),
    );
    copy.set_paint_keep_strict(true);
    copy.set_paint_keep_copies(true);
    copy.frame(0.0);
    fresh.frame(0.0);

    // Run multiple same-topology steady-state frames so `keep_begin` hits the `same_topo && reuse_end`
    // fast-path and `keep_copy` runs the consolidated `inh_cold` + `inh_clips` + `sticky_frame` +
    // `rebase_with_deltas` copy path.
    for step in 1..=4 {
        let label = format!("tick-{step}");
        copy.state.badge.set(label.clone());
        fresh.state.badge.set(label);
        copy.frame(dt);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(dt);

        assert!(
            copy.paint_keep_last_kept() >= 90,
            "step={step}: unchanged sticky/clipped cards must copy via PaintKeep (got {})",
            copy.paint_keep_last_kept()
        );
        assert_eq!(copy.paint_keep_mismatches(), 0);
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(&copy.core().instances),
            bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
            "step={step}: instances differ"
        );
        assert_eq!(copy.core().hit.hits, fresh.core().hit.hits, "step={step}: hits differ");
        assert_eq!(
            copy.core().scroll.sticky_frame,
            fresh.core().scroll.sticky_frame,
            "step={step}: sticky_frame differs"
        );
        assert_eq!(copy.core().paint.drawn, fresh.core().paint.drawn, "step={step}: drawn differs");
    }
}
#[test]
fn scan_dynamic_excl_matches_dynamic_ok_and_sticky_ancestors_reuse_with_holds() {
    use crate::runtime::motion::reveal_phase::{FadingUnit, RevealPhase};
    use crate::runtime::motion::tracks::RetreatingShadow;
    use crate::runtime::paint::cache_layer::ScaleSettle;

    fn sticky_view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col()
            .key("vp")
            .size(220.0, 140.0)
            .scroll(crate::ScrollSpec::default())
            .child(
                el().key("hdr")
                    .w_full()
                    .h(20.0)
                    .fill(Color::WHITE)
                    .sticky_top(0.0),
            );
        for i in 0..8usize {
            list = list.child(
                el().key(format!("row-{i}"))
                    .w_full()
                    .h(24.0)
                    .fill(Color::WHITE),
            );
        }
        col()
            .w_full()
            .h_full()
            .child(
                el().key("spin")
                    .size(12.0, 12.0)
                    .fill(Color::WHITE)
                    .looping(LoopSpec::rotation(1.0)),
            )
            .child(list)
    }

    let mut copy = Runtime::new((), sticky_view, (240.0, 200.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new((), sticky_view, (240.0, 200.0), Env::new(true, 1.0));
    copy.set_paint_keep_strict(true);
    copy.set_paint_keep_copies(true);
    copy.frame(0.0);
    fresh.frame(0.0);
    copy.frame(1.0 / 60.0);
    fresh.frame(1.0 / 60.0);

    let find = |rt: &Runtime<()>, key: &str| {
        rt.core()
            .tree
            .find_slot(|n| n.key.as_deref() == Some(key))
            .unwrap()
    };
    let (r0, r1, r2, r3, r4, r5, vp) = (
        find(&copy, "row-0"),
        find(&copy, "row-1"),
        find(&copy, "row-2"),
        find(&copy, "row-3"),
        find(&copy, "row-4"),
        find(&copy, "row-5"),
        find(&copy, "vp"),
    );

    // 1. Direct exhaustive parity between O(K) `prepare_scan_ctx` + `own_and_dynamic` and
    //    ground-truth `dynamic_ok` across all 5 sparse exclusion sources simultaneously.
    for rt in [&mut copy, &mut fresh] {
        let id0 = rt.core().tree.node(r0).id;
        let id1 = rt.core().tree.node(r1).id;
        let id2 = rt.core().tree.node(r2).id;
        let p3 = rt.core().tree.node(r3).path.to_string();
        let p4 = rt.core().tree.node(r4).path.clone();
        let pvp = rt.core().tree.node(vp).path.clone();

        rt.core_mut().motion.set_reveal_for_test(
            id0,
            RevealPhase::Fading {
                shown: 4,
                prefix_hash: 0,
                words: vec![FadingUnit::new(0, 0.0, 1.0)],
            },
        );
        rt.core_mut()
            .paint
            .static_scales.or_insert()
            .insert(id1, ScaleSettle::Still(1.0));
        rt.core_mut().motion.retreating_shadows.insert(
            id2,
            vec![RetreatingShadow {
                slot: 0,
                alpha_cast: false,
                shadow: crate::el::Shadow {
                    x: 0.0,
                    y: 2.0,
                    blur: 4.0,
                    spread: 0.0,
                    color: Color::BLACK,
                    inset: false,
                },
            }],
        );
        rt.core_mut().motion.insert_fold_header(id2, p3);
        rt.core_mut().scroll.requests.step(
            crate::runtime::scroll::requests::Event::Arrive(
                crate::runtime::scroll::requests::Request::Capture(
                    crate::runtime::scroll::sticky::Keep {
                        path: p4.clone(),
                        viewport: pvp,
                        was: 20.0,
                        virtual_row: None,
                        hold: Some(crate::runtime::scroll::sticky::Hold {
                            path: p4,
                            inset: 0.0,
                            just_finished_give: false,
                            just_finished_shut_frames: 0,
                        }),
                        fallbacks: Vec::new(),
                        explicit: false,
                    },
                ),
            ),
        );
    }

    for f in &mut copy.core_mut().paint.keep.or_insert().scan_flags {
        *f &= SCAN_FITS;
    }
    let ctx = super::prepare_scan_ctx(copy.core_mut());
    for &excluded in &[r1, r2, r3, r4] {
        assert_ne!(
            copy.core().paint.keep.or_init().scan_flags[excluded] & SCAN_DYNAMIC_EXCL,
            0,
            "node {excluded} must be pre-marked with SCAN_DYNAMIC_EXCL"
        );
    }
    assert!(
        !super::own_and_dynamic(copy.core(), &ctx, r0).1,
        "fading reveal node r0 must be excluded by own_and_dynamic"
    );
    assert_eq!(
        copy.core().paint.keep.or_init().scan_flags[r5] & SCAN_DYNAMIC_EXCL,
        0,
        "unaffected sibling row-5 must stay clear of SCAN_DYNAMIC_EXCL"
    );
    let n = copy.core().tree.live_len();
    for i in 0..n {
        let (_, fast_fit) = super::own_and_dynamic(copy.core(), &ctx, i);
        let flags = copy.core().paint.keep.or_init().scan_flags[i];
        let oracle_fit = (flags & SCAN_FITS) != 0 && super::dynamic_ok(copy.core(), i, flags);
        assert_eq!(
            fast_fit, oracle_fit,
            "node {i}: SCAN_DYNAMIC_EXCL fast path must match dynamic_ok exactly"
        );
    }

    // 2. End-to-end strict PaintKeep frame parity with fading reveal + static_scale + sticky hold.
    copy.frame(1.0 / 60.0);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 60.0);
    assert_eq!(copy.paint_keep_mismatches(), 0);
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&copy.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances)
    );

    // 3. `StickyFrameTable::prepare_reusing_ancestors_keyed` reuses ancestors across identical
    //    `(nodes_gen, holds_sig)` keys and invalidates cleanly when `holds_sig` changes.
    let mut tbl = inh::StickyFrameTable::new();
    assert!(tbl.prepare_reusing_ancestors_keyed(8, Some((10, 42))));
    tbl.mark_ancestor(2);
    assert!(!tbl.prepare_reusing_ancestors_keyed(8, Some((10, 42))));
    assert!(tbl.is_ancestor(2));
    assert!(tbl.prepare_reusing_ancestors_keyed(8, Some((10, 99))));
    assert!(!tbl.is_ancestor(2));
}

#[test]
fn same_topo_structural_detection_and_end_reuse_across_commits() {
    #[derive(Clone)]
    struct TopoState {
        tick: u64,
        mode: u8,
    }

    fn view(s: &TopoState, _: &mut Cx<TopoState>) -> El {
        let leaf = |k: &str, label: String| {
            el().key(k)
                .size(80.0, 20.0)
                .fill(Color { r: 0.2, g: 0.3, b: 0.5, a: 1.0 })
                .child(text(label))
        };
        let mut group_a = col().key("group-a").w_full();
        let mut group_b = col().key("group-b").w_full();
        match s.mode {
            // Baseline / unchanged topology across commits (`tick` updates text only).
            0 => {
                group_a = group_a
                    .child(leaf("n1", format!("A1-{}", s.tick)))
                    .child(leaf("n2", "A2".into()));
                group_b = group_b
                    .child(leaf("n3", "B1".into()))
                    .child(leaf("n4", "B2".into()));
            }
            // Reordered siblings (same node count, different order).
            1 => {
                group_a = group_a
                    .child(leaf("n2", "A2".into()))
                    .child(leaf("n1", format!("A1-{}", s.tick)));
                group_b = group_b
                    .child(leaf("n4", "B2".into()))
                    .child(leaf("n3", "B1".into()));
            }
            // Reparented node (`n2` moves from `group-a` to `group-b`, same node count).
            2 => {
                group_a = group_a.child(leaf("n1", format!("A1-{}", s.tick)));
                group_b = group_b
                    .child(leaf("n2", "A2".into()))
                    .child(leaf("n3", "B1".into()))
                    .child(leaf("n4", "B2".into()));
            }
            // Inserted node (`n` grows).
            3 => {
                group_a = group_a
                    .child(leaf("n1", format!("A1-{}", s.tick)))
                    .child(leaf("n2", "A2".into()))
                    .child(leaf("n5", "A3".into()));
                group_b = group_b
                    .child(leaf("n3", "B1".into()))
                    .child(leaf("n4", "B2".into()));
            }
            // Deleted node (`n` shrinks).
            _ => {
                group_a = group_a.child(leaf("n1", format!("A1-{}", s.tick)));
                group_b = group_b.child(leaf("n3", "B1".into()));
            }
        }
        col().key("root").size(240.0, 240.0).child(group_a).child(group_b)
    }

    let oracle_ends = |tree: &types::TreeState| -> Vec<u32> {
        let n = tree.live_len();
        let mut end = vec![n as u32; n];
        let mut open: Vec<usize> = Vec::new();
        for (i, node) in tree.iter_slot_nodes() {
            let parent = node.parent();
            while let Some(&r) = open.last()
                && parent.is_none_or(|p| r > p)
            {
                end[r] = i as u32;
                open.pop();
            }
            open.push(i);
        }
        end
    };

    let dt = 1.0 / 60.0;
    let make = || Runtime::new(TopoState { tick: 0, mode: 0 }, view, (240.0, 240.0), Env::new(true, 1.0));
    let (mut copy, mut fresh) = (make(), make());
    copy.set_paint_keep_strict(true);
    copy.set_paint_keep_copies(true);
    copy.frame(0.0);
    fresh.frame(0.0);

    // Commit sequence:
    // - 2 same-topo commits (mode 0) -> structural `same_topo == true` and `k.end` reuse
    // - reorder siblings (mode 1) -> `same_topo == false`, full stack rebuild
    // - off_once + reparent (mode 2) then same-topo commit (mode 2) -> stale `k.end` must NOT reuse
    // - insert (mode 3) and delete (mode 4) -> `same_topo == false`, exact ends
    let steps: &[(u8, bool, bool, &str)] = &[
        (0, false, true, "commit-same-topo-1"),
        (0, false, true, "commit-same-topo-2"),
        (1, false, false, "reorder-siblings"),
        (2, true, false, "off-once-reparent"),
        (2, false, true, "post-off-once-same-topo"),
        (2, false, true, "reparent-steady-same-topo"),
        (3, false, false, "insert-node"),
        (4, false, false, "delete-nodes"),
    ];
    for &(mode, force_off, expect_same_topo, label) in steps {
        for rt in [&mut copy, &mut fresh] {
            rt.update(|s, tx| {
                s.tick += 1;
                s.mode = mode;
                tx.instant();
            });
        }
        if force_off {
            copy.core_mut().paint.keep.or_insert().off_once = true;
        }
        copy.frame(dt);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(dt);

        if !force_off {
            let k = copy.core().paint.keep.or_init();
            assert!(k.on, "{label}: PaintKeep must be active");
            assert_eq!(k.last_same_topo, expect_same_topo, "{label}: last_same_topo mismatch");
            assert_eq!(k.subtree_len, oracle_ends(&copy.core().tree).into_iter().enumerate().map(|(i, e)| e - i as u32).collect::<Vec<_>>(), "{label}: k.subtree_len diverged from stack oracle");
            assert_eq!(k.end_nodes_gen, Some(copy.core().tree.nodes_gen()), "{label}: end_nodes_gen not synced");
        }
        assert_eq!(copy.paint_keep_mismatches(), 0, "{label}: strict mismatch");
        assert_same(&copy, &fresh, label);
    }
}
