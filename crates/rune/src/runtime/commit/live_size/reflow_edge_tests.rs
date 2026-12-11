//! Compaction-survival and subroot-fallback regression tests for `El::live_text_reflow`.

use crate::el::{Align, Side, col, el, row, text};
use crate::{Cx, El, Env, LiveText, Runtime, Spring, TextStyle, Tx};

use super::live_text_reflow_tests::{
    BADGE, DT, INK, PILL_BG, assert_rect_eq, find_node, probe_reflow_subroot, rect_of, settle,
};

#[test]
fn exiting_live_text_and_reflow_nodes_survive_layout_store_compaction() {
    struct S {
        show: bool,
        plain: LiveText,
        reflow: LiveText,
        wrapped: LiveText,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().w_full().h_full();
        if s.show {
            let fade = crate::Transition::opacity().springs(rune_motion::SpringPair {
                enter: Spring::new(0.6, 0.0),
                exit: Spring::new(0.6, 0.0),
            });
            root = root
                .children((0..400).map(|i| el().key(format!("f{i}")).size(4.0, 1.0)))
                .child(
                    text("Idle")
                        .key("plain")
                        .font(TextStyle::new(13.0, 400.0))
                        .color(INK)
                        .live_text(&s.plain)
                        .transition(fade),
                )
                .child(
                    text("Idle")
                        .key("reflow")
                        .font(TextStyle::new(13.0, 400.0))
                        .color(INK)
                        .live_text_reflow(&s.reflow)
                        .transition(fade),
                )
                .child(
                    text("Idle")
                        .key("wrapped")
                        .w(100.0)
                        .wrap()
                        .font(TextStyle::new(13.0, 400.0))
                        .color(INK)
                        .live_text_reflow(&s.wrapped)
                        .transition(fade),
                );
        }
        root
    }

    let plain = LiveText::new("Idle");
    let reflow = LiveText::new("Idle");
    let wrapped = LiveText::new("Idle");
    let mut rt = Runtime::new(
        S { show: true, plain: plain.clone(), reflow: reflow.clone(), wrapped: wrapped.clone() },
        view,
        (400.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.check_live_only(true);
    rt.frame(0.0);
    rt.frame(DT);

    // Drop 400+ nodes in one animated commit so LayoutStore compacts while the 3 labels exit.
    rt.update(|s, tx: &mut Tx| {
        s.show = false;
        tx.animated();
    });
    rt.frame(DT);

    let present_len = rt.core().commit.memo.present_len;
    assert_eq!(present_len, 1, "only root remains mounted after removing all children");
    if rt.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt.core().commit.layout.storage_stats().slot_capacity < 400,
            "LayoutStore must compact below the retired nodes' old SlotIds"
        );
    }
    for key in ["plain", "reflow", "wrapped"] {
        let idx = rt
            .core()
            .tree
            .nodes
            .iter()
            .position(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("expected exiting node {key:?}"));
        assert!(idx >= present_len, "{key} must sit in the retired exiting tail");
        let n = &rt.core().tree.nodes[idx];
        assert!(rt.core().is_exiting(n.id));
        assert!(rt.core().commit.layout.mounted_style(n.id.0, n.taffy).is_none());
    }

    // Mutate all three exiting LiveText sources (including live_only check) without panicking.
    assert!(plain.set("Busy"));
    assert!(reflow.set("Busy longer"));
    assert!(wrapped.set_instant("Wrapped update during exit"));
    rt.frame(DT);

    rt.update(|s, tx: &mut Tx| {
        assert!(s.reflow.set_instant("Still fading"));
        tx.live_only();
    });
    rt.frame(DT);

    for (key, expected) in [
        ("plain", "Busy"),
        ("reflow", "Still fading"),
        ("wrapped", "Wrapped update during exit"),
    ] {
        let n = find_node(&rt, key);
        assert_eq!(n.text().unwrap().content, expected);
        assert!(n.text_layout().is_some(), "exiting {key} must retain a laid-out text buffer");
    }

    settle(&mut rt, 240);
    for key in ["plain", "reflow", "wrapped"] {
        assert!(
            !rt.core().tree.nodes.iter().any(|n| n.key.as_deref() == Some(key)),
            "exiting {key} must prune once its fade finishes"
        );
    }
}

#[test]
fn exiting_inline_box_live_text_survives_layout_store_compaction() {
    struct S {
        show: bool,
        status: LiveText,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().w_full().h_full();
        if s.show {
            let fade = crate::Transition::opacity().springs(rune_motion::SpringPair {
                enter: Spring::new(0.6, 0.0),
                exit: Spring::new(0.6, 0.0),
            });
            root = root
                .children((0..400).map(|i| el().key(format!("f{i}")).size(4.0, 1.0)))
                .child(
                    text("Idle ")
                        .key("inline_lbl")
                        .font(TextStyle::new(13.0, 400.0))
                        .color(INK)
                        .inline(4, crate::InlineBox::new(14.0, 14.0), el().key("chip").fill(BADGE))
                        .live_text(&s.status)
                        .transition(fade),
                );
        }
        root
    }

    let status = LiveText::new("Idle ");
    let mut rt = Runtime::new(
        S { show: true, status: status.clone() },
        view,
        (400.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(DT);

    rt.update(|s, tx: &mut Tx| {
        s.show = false;
        tx.animated();
    });
    rt.frame(DT);

    assert!(status.set("Done now"));
    rt.frame(DT);
    assert_eq!(find_node(&rt, "inline_lbl").text().unwrap().content, "Done now");

    settle(&mut rt, 240);
    assert!(!rt.core().tree.nodes.iter().any(|n| n.key.as_deref() == Some("inline_lbl")));
}

#[test]
fn external_above_boundary_and_span_y_targeting_subroot_fall_back_with_exact_geometry() {
    struct S {
        status: LiveText,
        mode: u8,
    }
    fn build(mode: u8, label: &str, live: Option<&LiveText>) -> El {
        match mode {
            // 0: external El::above anchored to badge inside fixed-size slot.
            0 => {
                let mut lbl = text(label).key("lbl").font(TextStyle::new(13.0, 400.0)).color(INK);
                if let Some(lt) = live { lbl = lbl.live_text_reflow(lt); }
                col()
                    .size(500.0, 200.0)
                    .pt(40.0)
                    .pl(20.0)
                    .child(
                        row()
                            .key("slot")
                            .size(360.0, 40.0)
                            .gap(6.0)
                            .child(row().key("pill").px(8.0).fill(PILL_BG).child(lbl))
                            .child(el().key("badge").size(24.0, 20.0).fill(BADGE)),
                    )
                    .child(el().key("dep").size(50.0, 16.0).fill(PILL_BG).above("badge", 4.0))
            }
            // 1: external El::anchored with El::anchored_in boundary inside fixed-size slot.
            // 2: external El::anchored_backdrop with El::anchored_in boundary inside fixed-size slot.
            1 | 2 => {
                let mut lbl = text(label).key("lbl").font(TextStyle::new(13.0, 400.0)).color(INK);
                if let Some(lt) = live { lbl = lbl.live_text_reflow(lt); }
                let dep = if mode == 1 {
                    el().key("dep")
                        .size(60.0, 16.0)
                        .fill(PILL_BG)
                        .anchored("ext_trig", Side::Bottom, Align::Start, 4.0)
                        .anchored_in("bound_box")
                        .anchored_margin(0.0)
                } else {
                    el().key("dep").size(40.0, 20.0).fill(PILL_BG).anchored_backdrop("ext_trig").anchored_in("bound_box")
                };
                col()
                    .size(500.0, 200.0)
                    .pt(20.0)
                    .pl(20.0)
                    .child(row().pl(10.0).child(el().key("ext_trig").size(20.0, 20.0).fill(BADGE)))
                    .child(
                        row()
                            .key("slot")
                            .size(420.0, 40.0)
                            .gap(6.0)
                            .child(row().key("pill").px(8.0).fill(PILL_BG).child(lbl))
                            .child(el().key("bound_box").size(140.0, 30.0).fill(BADGE)),
                    )
                    .child(dep)
            }
            // 3: external El::span_y_of sibling of fixed-size slot targeting descendant inside slot.
            _ => {
                let mut lbl = text(label)
                    .key("lbl")
                    .w_full()
                    .wrap()
                    .font(TextStyle::new(13.0, 400.0).lh(18.0))
                    .color(INK);
                if let Some(lt) = live { lbl = lbl.live_text_reflow(lt); }
                col()
                    .size(300.0, 240.0)
                    .child(el().key("dep").pin(Some(0.0), Some(0.0), Some(0.0), None).span_y_of("inner_body"))
                    .child(
                        col()
                            .key("slot")
                            .size(140.0, 200.0)
                            .gap(4.0)
                            .child(lbl)
                            .child(el().key("inner_body").size(80.0, 24.0).fill(BADGE)),
                    )
            }
        }
    }
    fn view(s: &S, _: &mut Cx<S>) -> El { build(s.mode, "Hi", Some(&s.status)) }
    fn ref_view(s: &(u8, String), _: &mut Cx<(u8, String)>) -> El { build(s.0, &s.1, None) }

    let next_by_mode = [
        (0u8, "Much longer live status shifting badge"),
        (1u8, "Much longer live status shifting boundary"),
        (2u8, "Much longer live status shifting backdrop"),
        (3u8, "First line wrapping onto a second line and a third line inside the fixed slot"),
    ];
    for (mode, next) in next_by_mode {
        let status = LiveText::new("Hi");
        let mut rt = Runtime::new(S { status: status.clone(), mode }, view, (500.0, 240.0), Env::new(true, 1.0));
        rt.frame(0.0);
        if mode == 2 {
            assert!(rt.core().tree.input_indices.has_backdrop_boundary);
        }
        assert_eq!(probe_reflow_subroot(&rt, "lbl"), None, "mode {mode} must abort subtree reflow with fresh indices");

        let dep0 = rect_of(&rt, "dep");
        let commits0 = rt.stats.commits;
        assert!(status.set_instant(next));
        rt.frame(DT);
        assert_eq!(rt.stats.commits, commits0);

        let dep1 = rect_of(&rt, "dep");
        let moved = (dep1[0] - dep0[0]).abs() + (dep1[1] - dep0[1]).abs();
        assert!(moved > 10.0, "mode {mode} external dependent must move: {dep0:?} -> {dep1:?}");

        let mut ref_rt = Runtime::new((mode, next.to_owned()), ref_view, (500.0, 240.0), Env::new(true, 1.0));
        ref_rt.frame(0.0);
        assert_rect_eq(dep1, rect_of(&ref_rt, "dep"), &format!("mode {mode} dep"));
        assert_rect_eq(rect_of(&rt, "lbl"), rect_of(&ref_rt, "lbl"), &format!("mode {mode} lbl"));

        // Stale InputIndices fallback must also detect the external dependency.
        rt.core_mut().nodes_replaced();
        assert_eq!(probe_reflow_subroot(&rt, "lbl"), None, "mode {mode} must abort subtree reflow with stale indices");
    }
}

#[test]
fn above_span_y_or_aspect_fit_inside_subroot_falls_back_with_exact_geometry() {
    struct S {
        status: LiveText,
        mode: u8,
    }
    fn build(mode: u8, label: &str, live: Option<&LiveText>) -> El {
        let mut lbl = text(label).key("lbl").font(TextStyle::new(13.0, 400.0).lh(18.0)).color(INK);
        if mode == 1 {
            lbl = lbl.w_full().wrap();
        }
        if let Some(lt) = live {
            lbl = lbl.live_text_reflow(lt);
        }
        let slot = match mode {
            // 0: El::above inside fixed-size slot.
            0 => row()
                .key("slot")
                .size(360.0, 60.0)
                .gap(6.0)
                .child(row().key("pill").px(8.0).fill(PILL_BG).child(lbl))
                .child(el().key("badge").size(24.0, 20.0).fill(BADGE))
                .child(el().key("dep").size(40.0, 14.0).fill(PILL_BG).above("badge", 4.0)),
            // 1: El::span_y_of inside fixed-size slot.
            1 => col()
                .key("slot")
                .size(140.0, 200.0)
                .gap(4.0)
                .child(el().key("dep").pin(Some(0.0), Some(0.0), Some(0.0), None).span_y_of("inner_body"))
                .child(lbl)
                .child(el().key("inner_body").size(80.0, 24.0).fill(BADGE)),
            // 2: El::aspect_fit inside fixed-size slot shrinks when growing pill takes room.
            _ => row()
                .key("slot")
                .size(300.0, 120.0)
                .gap(6.0)
                .child(row().key("pill").px(8.0).fill(PILL_BG).child(lbl))
                .child(col().grow(1.0).min_w(0.0).h_full().child(el().key("dep").aspect_fit(2.0).fill(BADGE))),
        };
        col().size(420.0, 240.0).pt(30.0).pl(20.0).child(slot)
    }
    fn view(s: &S, _: &mut Cx<S>) -> El { build(s.mode, "Hi", Some(&s.status)) }
    fn ref_view(s: &(u8, String), _: &mut Cx<(u8, String)>) -> El { build(s.0, &s.1, None) }

    let next_by_mode = [
        (0u8, "Long live status moving interior badge"),
        (1u8, "First line wrapping onto a second line and a third line inside the fixed slot"),
        (2u8, "Wide live status squeezing box"),
    ];
    for (mode, next) in next_by_mode {
        let status = LiveText::new("Hi");
        let mut rt = Runtime::new(S { status: status.clone(), mode }, view, (420.0, 240.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(probe_reflow_subroot(&rt, "lbl"), None, "interior mode {mode} must fall back");

        let dep0 = rect_of(&rt, "dep");
        let commits0 = rt.stats.commits;
        assert!(status.set_instant(next));
        rt.frame(DT);
        assert_eq!(rt.stats.commits, commits0);

        let dep1 = rect_of(&rt, "dep");
        let delta = (0..4).map(|i| (dep1[i] - dep0[i]).abs()).sum::<f32>();
        assert!(delta > 5.0, "interior mode {mode} dep must update: {dep0:?} -> {dep1:?}");

        let mut ref_rt = Runtime::new((mode, next.to_owned()), ref_view, (420.0, 240.0), Env::new(true, 1.0));
        ref_rt.frame(0.0);
        assert_rect_eq(dep1, rect_of(&ref_rt, "dep"), &format!("interior mode {mode} dep"));
    }
}
