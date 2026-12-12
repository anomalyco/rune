//! Runtime certification tests for 16-span (`>= 32`-instance) interior clean spans and balanced
//! `SELF_LAYER` container descent in `UploadPrefixProof`.

#![forbid(unsafe_code)]

use crate::render::upload::same;
use crate::{Color, Cx, El, Env, LiveText, Runtime, TextStyle, col, el, row, text};

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn clean_block(prefix: &str, count: usize) -> El {
    let mut c = col().key(prefix).w_full().gap(1.0);
    for idx in 0..count {
        c = c.child(
            el().key(format!("{prefix}-{idx}"))
                .size(16.0, 4.0)
                .fill(rgb(0.15 + (idx % 5) as f32 * 0.05, 0.25, 0.45)),
        );
    }
    c
}

#[test]
fn self_layer_container_descends_and_certifies_interior_clean_spans() {
    struct LayerShellScene {
        mid: LiveText,
        rotated: bool,
    }

    fn view(s: &LayerShellScene, _: &mut Cx<LayerShellScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        let inner = col()
            .key("inner")
            .w_full()
            .gap(2.0)
            .child(clean_block("top", 40))
            .child(
                row().key("dirty-mid").w_full().h(18.0).child(
                    text("seed")
                        .key("dirty-mid-text")
                        .size(200.0, 18.0)
                        .font(font)
                        .color(Color::WHITE)
                        .live_text(&s.mid),
                ),
            )
            .child(clean_block("bot", 40));
        let mut shell = col()
            .key("shell")
            .size(320.0, 600.0)
            .fill(rgb(0.08, 0.09, 0.12))
            .layer_opacity(0.92);
        if s.rotated {
            shell = shell.rotate(0.25);
        }
        shell.child(inner)
    }

    // 1. Balanced in-place `SELF_LAYER` (layer_opacity 0.92) descends and certifies both
    //    40-instance clean blocks (`>= MIN_CLEAN_SPAN_INSTANCES = 32`) as interior clean spans.
    let mut rt = Runtime::new(
        LayerShellScene {
            mid: LiveText::new("v1"),
            rotated: false,
        },
        view,
        (320.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    let prev_insts = rt.instances.clone();
    rt.state.mid.set("v2");
    rt.frame(1.0 / 60.0);

    let proof = rt
        .upload_prefix_proof()
        .expect("balanced SELF_LAYER must produce an UploadPrefixProof");
    assert!(
        proof.span_count >= 2,
        "expected >= 2 interior clean spans inside SELF_LAYER, got {}",
        proof.span_count
    );
    assert!(
        proof.prefix_has_layers,
        "interior spans descended through SELF_LAYER must set prefix_has_layers"
    );
    assert!(
        proof.total_clean_instances() >= 80,
        "expected >= 80 skipped instances across top+bot blocks, got {}",
        proof.total_clean_instances()
    );
    for &sp in proof.clean_spans() {
        assert!(same(
            &rt.instances[sp.start as usize..sp.end as usize],
            &prev_insts[sp.start as usize..sp.end as usize],
        ));
    }

    // 2. Non-in-place rotated `SELF_LAYER` fails closed and certifies zero interior spans inside it.
    let mut rotated = Runtime::new(
        LayerShellScene {
            mid: LiveText::new("b1"),
            rotated: true,
        },
        view,
        (320.0, 600.0),
        Env::new(true, 1.0),
    );
    rotated.set_paint_keep_strict(true);
    rotated.frame(0.0);
    rotated.state.mid.set("b2");
    rotated.frame(1.0 / 60.0);
    let rot_proof = rotated
        .upload_prefix_proof()
        .expect("rotated proof record present");
    assert_eq!(
        rot_proof.span_count, 0,
        "non-in-place rotated SELF_LAYER must fail closed with 0 interior spans"
    );
}

#[test]
fn interior_clean_spans_support_more_than_four_32_instance_spans() {
    struct MultiSpanScene {
        markers: Vec<LiveText>,
    }

    fn view(s: &MultiSpanScene, _: &mut Cx<MultiSpanScene>) -> El {
        let font = TextStyle::new(10.0, 400.0);
        let mut root = col().key("root").size(320.0, 2400.0).gap(1.0);
        for (k, m) in s.markers.iter().enumerate() {
            root = root.child(
                row().key(format!("m-{k}")).w_full().h(12.0).child(
                    text("seed")
                        .key(format!("m-text-{k}"))
                        .size(120.0, 12.0)
                        .font(font)
                        .color(Color::WHITE)
                        .live_text(m),
                ),
            );
            if k + 1 < s.markers.len() {
                root = root.child(clean_block(&format!("blk-{k}"), 36));
            }
        }
        root
    }

    // 9 dirty markers interleaving 8 clean 36-instance blocks (trailing marker keeps suffix_len == 0
    // so all 8 blocks certify as interior clean spans).
    let markers: Vec<LiveText> = (0..9).map(|k| LiveText::new(format!("a{k}"))).collect();
    let mut rt = Runtime::new(
        MultiSpanScene { markers },
        view,
        (320.0, 2400.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    let prev = rt.instances.clone();
    for (k, m) in rt.state.markers.iter().enumerate() {
        m.set(format!("b{k}"));
    }
    rt.frame(1.0 / 60.0);

    let proof = rt.upload_prefix_proof().expect("multi-span proof");
    assert!(
        proof.span_count >= 8,
        "expected >= 8 interior spans of 36 instances each (raised from old 3-span/64-inst cap), got {}",
        proof.span_count
    );
    for &sp in proof.clean_spans() {
        assert!(same(
            &rt.instances[sp.start as usize..sp.end as usize],
            &prev[sp.start as usize..sp.end as usize],
        ));
    }
}