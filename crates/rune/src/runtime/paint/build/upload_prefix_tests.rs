//! Cross-platform runtime proof tests for balanced layered prefixes, `has_lifted` / `has_raise`
//! stop boundaries, and custom layer-mask boundaries (`UploadPrefixProof`).

#![forbid(unsafe_code)]

use crate::render::upload::{BLOCK, same};
use crate::{Color, Cx, El, Env, LiveText, Runtime, TextStyle, col, el, row, text};

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

#[test]
fn runtime_admits_balanced_layered_prefix_and_sets_prefix_has_layers() {
    struct LayeredScene {
        tail: LiveText,
    }
    fn view(s: &LayeredScene, _: &mut Cx<LayeredScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        let mut list = col().key("list").w_full().gap(2.0);
        for idx in 0..48usize {
            let mut r = row()
                .key(format!("lr-{idx}"))
                .w_full()
                .h(5.0)
                .gap(2.0)
                .fill(rgb(0.12, 0.14, 0.20))
                .child(
                    el().key(format!("la-{idx}"))
                        .size(5.0, 4.0)
                        .fill(rgb(0.8, 0.3, 0.4)),
                )
                .child(
                    el().key(format!("lb-{idx}"))
                        .size(6.0, 4.0)
                        .fill(rgb(0.3, 0.7, 0.8)),
                );
            // Every 8th row wraps multiple children in an opacity layer (`Kind::Layer..Kind::LayerEnd`).
            if idx % 8 == 2 {
                r = r.opacity(0.75);
            }
            list = list.child(r);
        }
        let tail_card = row()
            .key("tail")
            .w_full()
            .h(20.0)
            .fill(rgb(0.18, 0.15, 0.24))
            .child(
                text("seed")
                    .key("tail_text")
                    .size(220.0, 18.0)
                    .font(font)
                    .color(Color::WHITE)
                    .live_text(&s.tail),
            );
        col()
            .key("root")
            .w_full()
            .h_full()
            .fill(rgb(0.06, 0.07, 0.10))
            .child(list)
            .child(tail_card)
    }

    let dt = 1.0 / 60.0;
    for copies_mode in [false, true] {
        let mut rt = Runtime::new(
            LayeredScene {
                tail: LiveText::new("v0"),
            },
            view,
            (320.0, 360.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(copies_mode);
        rt.frame(0.0);
        let prev = rt.instances.clone();
        assert!(
            prev.iter()
                .any(|inst| inst.kind() == Some(crate::render::Kind::Layer)),
            "scene must emit at least one Kind::Layer"
        );

        rt.state.tail.set("v1 streaming after balanced layers");
        rt.frame(dt);
        let proof = rt
            .upload_prefix_proof()
            .expect("balanced layered prefix proof");
        assert!(
            proof.prefix_len >= 2 * BLOCK,
            "copies={copies_mode}: expected large layered prefix, got {}",
            proof.prefix_len
        );
        assert!(
            proof.prefix_has_layers,
            "copies={copies_mode}: proof must record prefix_has_layers = true"
        );
        assert!(same(
            &rt.instances[..proof.prefix_len],
            &prev[..proof.prefix_len]
        ));
    }
}

#[test]
fn runtime_certifies_prefix_up_to_raised_node_and_stops_cleanly() {
    #[derive(Clone, Copy)]
    enum RaisePos {
        FirstChild,
        MiddleBeforeTail,
        AfterTail,
    }
    struct RaisedScene {
        pos: RaisePos,
        tail: LiveText,
    }
    fn view(s: &RaisedScene, _: &mut Cx<RaisedScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        let mut list = col().key("list").w_full().gap(2.0);
        for idx in 0..48usize {
            list = list.child(
                row()
                    .key(format!("rr-{idx}"))
                    .w_full()
                    .h(4.0)
                    .fill(rgb(0.12, 0.14, 0.20))
                    .child(
                        el().key(format!("ra-{idx}"))
                            .size(4.0, 4.0)
                            .fill(rgb(0.7, 0.3, 0.4)),
                    )
                    .child(
                        el().key(format!("rb-{idx}"))
                            .size(6.0, 4.0)
                            .fill(rgb(0.3, 0.6, 0.8)),
                    ),
            );
        }
        let raised_badge = el()
            .key("raised_badge")
            .raise()
            .size(52.0, 16.0)
            .fill(rgb(0.95, 0.35, 0.20));
        let tail_card = row()
            .key("tail")
            .w_full()
            .h(20.0)
            .fill(rgb(0.18, 0.15, 0.24))
            .child(
                text("seed")
                    .key("tail_live")
                    .size(200.0, 18.0)
                    .font(font)
                    .color(Color::WHITE)
                    .live_text(&s.tail),
            );
        let root = col()
            .key("root")
            .w_full()
            .h_full()
            .fill(rgb(0.06, 0.07, 0.10));
        match s.pos {
            RaisePos::FirstChild => root.child(raised_badge).child(list).child(tail_card),
            RaisePos::MiddleBeforeTail => root.child(list).child(raised_badge).child(tail_card),
            RaisePos::AfterTail => root.child(list).child(tail_card).child(raised_badge),
        }
    }

    let dt = 1.0 / 60.0;
    for copies_mode in [false, true] {
        // 1. Raised node as first child of root stops at prefix_len == 0.
        let mut rt_first = Runtime::new(
            RaisedScene {
                pos: RaisePos::FirstChild,
                tail: LiveText::new("v0"),
            },
            view,
            (320.0, 360.0),
            Env::new(true, 1.0),
        );
        rt_first.set_paint_keep_strict(true);
        rt_first.set_paint_keep_copies(copies_mode);
        rt_first.frame(0.0);
        rt_first.state.tail.set("v1");
        rt_first.frame(dt);
        assert_eq!(
            rt_first
                .upload_prefix_proof()
                .expect("first-child raised proof")
                .prefix_len,
            0
        );

        // 2. Raised node in the middle (tree_order == true) certifies the entire static list before it.
        let mut rt_mid = Runtime::new(
            RaisedScene {
                pos: RaisePos::MiddleBeforeTail,
                tail: LiveText::new("v0"),
            },
            view,
            (320.0, 360.0),
            Env::new(true, 1.0),
        );
        rt_mid.set_paint_keep_strict(true);
        rt_mid.set_paint_keep_copies(copies_mode);
        rt_mid.frame(0.0);
        let prev_mid = rt_mid.instances.clone();
        rt_mid.state.tail.set("v1 streaming after middle raised");
        rt_mid.frame(dt);
        let p_mid = rt_mid.upload_prefix_proof().expect("middle raised proof");
        assert!(p_mid.prefix_len >= 2 * BLOCK, "got {}", p_mid.prefix_len);
        assert!(same(
            &rt_mid.instances[..p_mid.prefix_len],
            &prev_mid[..p_mid.prefix_len]
        ));

        // 3. Raised node after tail certifies the entire static list before dirty tail.
        let mut rt_after = Runtime::new(
            RaisedScene {
                pos: RaisePos::AfterTail,
                tail: LiveText::new("v0"),
            },
            view,
            (320.0, 360.0),
            Env::new(true, 1.0),
        );
        rt_after.set_paint_keep_strict(true);
        rt_after.set_paint_keep_copies(copies_mode);
        rt_after.frame(0.0);
        let prev_after = rt_after.instances.clone();
        rt_after.state.tail.set("v1 streaming with trailing raised");
        rt_after.frame(dt);
        let p_after = rt_after
            .upload_prefix_proof()
            .expect("trailing raised proof");
        assert!(
            p_after.prefix_len >= 2 * BLOCK,
            "got {}",
            p_after.prefix_len
        );
        assert!(same(
            &rt_after.instances[..p_after.prefix_len],
            &prev_after[..p_after.prefix_len]
        ));
    }
}

#[test]
fn runtime_stops_prefix_before_custom_layer_mask_and_admits_prior_subtrees() {
    struct MaskScene {
        tail: LiveText,
    }
    fn view(s: &MaskScene, _: &mut Cx<MaskScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        let mut list = col().key("list").w_full().gap(2.0);
        for idx in 0..48usize {
            list = list.child(
                row()
                    .key(format!("mr-{idx}"))
                    .w_full()
                    .h(4.0)
                    .fill(rgb(0.12, 0.14, 0.20))
                    .child(
                        el().key(format!("ma-{idx}"))
                            .size(4.0, 4.0)
                            .fill(rgb(0.7, 0.3, 0.4)),
                    )
                    .child(
                        el().key(format!("mb-{idx}"))
                            .size(6.0, 4.0)
                            .fill(rgb(0.3, 0.6, 0.8)),
                    ),
            );
        }
        let masked_footer = row()
            .key("masked_footer")
            .w_full()
            .h(24.0)
            .fill(rgb(0.18, 0.15, 0.24))
            .mask_fade_y(0.15, 0.15)
            .child(
                text("seed")
                    .key("masked_tail")
                    .size(200.0, 18.0)
                    .font(font)
                    .color(Color::WHITE)
                    .live_text(&s.tail),
            );
        col()
            .key("root")
            .w_full()
            .h_full()
            .fill(rgb(0.06, 0.07, 0.10))
            .child(list)
            .child(masked_footer)
    }

    let dt = 1.0 / 60.0;
    let mut rt = Runtime::new(
        MaskScene {
            tail: LiveText::new("v0"),
        },
        view,
        (320.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    let prev = rt.instances.clone();
    assert!(
        !rt.core().layer_masks().is_empty(),
        "scene must emit a layer mask"
    );
    let mask_inst = rt.core().layer_masks()[0].layer_instance as usize;

    rt.state.tail.set("v1 inside masked footer");
    rt.frame(dt);
    let proof = rt
        .upload_prefix_proof()
        .expect("prefix proof before layer mask");
    assert!(
        proof.prefix_len >= 2 * BLOCK && proof.prefix_len <= mask_inst,
        "expected prefix in [{}..={mask_inst}], got {}",
        2 * BLOCK,
        proof.prefix_len
    );
    assert!(same(
        &rt.instances[..proof.prefix_len],
        &prev[..proof.prefix_len]
    ));
}
